use std::collections::{HashMap, HashSet};

use futures::TryStreamExt;
use mongodb::bson::doc;

use crate::errors::{AppError, AppResult};
use crate::models::node::{COLLECTION_NAME as NODES, Node, NodeStatus};
use crate::models::node_service_binding::{
    COLLECTION_NAME as NODE_SERVICE_BINDINGS, NodeServiceBinding,
};
use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
use crate::services::node_ws_manager::NodeWsManager;

/// Result of a routing decision.
pub struct NodeRoute {
    pub node_id: String,
    /// Ordered list of fallback node IDs (for failover)
    pub fallback_node_ids: Vec<String>,
}

pub(crate) fn is_node_dispatchable(node: &Node, ws_manager: &NodeWsManager) -> bool {
    node.is_active
        && node.status == NodeStatus::Online
        && crate::services::node_owner_service::is_connected_somewhere(
            node,
            ws_manager.is_connected(&node.id),
            chrono::Utc::now(),
        )
}

/// Validate that a specific node_id is dispatchable on some backend replica.
///
/// Dispatchability means the node is active, marked Online in MongoDB, and has an
/// unexpired owner lease. The local map fallback supports a rolling upgrade from
/// replicas that predate owner records.
///
/// This is the single source of truth for "can we actually send a proxy request to
/// this node right now?" and must stay aligned with the pre-send check in
/// `NodeWsManager::send_proxy_request`.
pub async fn is_node_id_dispatchable(
    db: &mongodb::Database,
    node_id: &str,
    ws_manager: &NodeWsManager,
) -> AppResult<bool> {
    let node: Option<Node> = db
        .collection::<Node>(NODES)
        .find_one(doc! {
            "_id": node_id,
            "is_active": true,
            "status": NodeStatus::Online.as_str(),
        })
        .await?;

    Ok(node
        .as_ref()
        .is_some_and(|n| is_node_dispatchable(n, ws_manager)))
}

pub(super) fn collect_ordered_node_ids(
    primary_node_id: Option<String>,
    bindings: Vec<NodeServiceBinding>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut node_ids = Vec::new();

    if let Some(primary_node_id) = primary_node_id
        && seen.insert(primary_node_id.clone())
    {
        node_ids.push(primary_node_id);
    }

    for binding in bindings {
        if seen.insert(binding.node_id.clone()) {
            node_ids.push(binding.node_id);
        }
    }

    node_ids
}

pub fn build_node_route(node_ids: Vec<String>) -> Option<NodeRoute> {
    let mut node_ids = node_ids.into_iter();
    let node_id = node_ids.next()?;

    Some(NodeRoute {
        node_id,
        fallback_node_ids: node_ids.collect(),
    })
}

async fn load_dispatchable_bindings(
    db: &mongodb::Database,
    owner_user_id: &str,
    service_id: Option<&str>,
    ws_manager: &NodeWsManager,
) -> AppResult<Vec<NodeServiceBinding>> {
    dispatchable_bindings(db, owner_user_id, service_id, ws_manager, &mut None).await
}

async fn dispatchable_bindings(
    db: &mongodb::Database,
    owner_user_id: &str,
    service_id: Option<&str>,
    ws_manager: &NodeWsManager,
    first_configured: &mut Option<String>,
) -> AppResult<Vec<NodeServiceBinding>> {
    let mut filter = doc! {
        "user_id": owner_user_id,
        "is_active": true,
    };
    if let Some(service_id) = service_id {
        filter.insert("service_id", service_id);
    }

    let bindings: Vec<NodeServiceBinding> = db
        .collection::<NodeServiceBinding>(NODE_SERVICE_BINDINGS)
        .find(filter)
        .sort(doc! { "priority": 1 })
        .await?
        .try_collect()
        .await?;

    if bindings.is_empty() {
        return Ok(vec![]);
    }

    if first_configured.is_none() {
        *first_configured = bindings.first().map(|b| b.node_id.clone());
    }

    let node_id_array: bson::Array = bindings
        .iter()
        .map(|b| bson::Bson::String(b.node_id.clone()))
        .collect();

    let nodes: Vec<Node> = db
        .collection::<Node>(NODES)
        .find(doc! {
            "_id": { "$in": node_id_array },
            "is_active": true,
            "status": NodeStatus::Online.as_str(),
        })
        .await?
        .try_collect()
        .await?;

    let online_nodes: HashMap<&str, &Node> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();

    let mut dispatchable_bindings = Vec::new();
    for binding in bindings {
        if let Some(node) = online_nodes.get(binding.node_id.as_str())
            && is_node_dispatchable(node, ws_manager)
        {
            dispatchable_bindings.push(binding);
        }
    }

    Ok(dispatchable_bindings)
}

/// Check if a user has a node binding for this service.
/// Returns Some(NodeRoute) if the user has an active binding to an active online node.
/// Returns None to fall through to standard proxy.
///
/// This is node failover for one already chosen logical service, not
/// service-pool balancing. It cannot select among multiple `UserService`
/// endpoint/credential members behind one slug; that belongs in
/// `proxy_service::resolve_proxy_target_from_user_service()`.
///
/// Selection logic:
/// 1. Check UserService.node_id (streamlined services path) for the catalog service
/// 2. Find active NodeServiceBindings ordered by priority for fallback
/// 3. Batch-fetch all referenced nodes in a single query
/// 4. Filter to nodes that are both DB-online AND WS-connected
/// 5. Return the first dispatchable node as primary, rest as fallbacks
/// 6. Return None if no dispatchable node found
pub async fn resolve_node_route(
    db: &mongodb::Database,
    user_id: &str,
    service_id: &str,
    ws_manager: &NodeWsManager,
) -> AppResult<Option<NodeRoute>> {
    let owner_user_id = effective_service_owner_id(db, user_id, service_id).await?;
    Ok(resolve_node_route_for_owner(
        db,
        &owner_user_id,
        service_id,
        ws_manager,
        RouteSource::Catalog,
    )
    .await?
    .available())
}

enum RouteSource<'a> {
    Catalog,
    SshCatalog,
    Probe,
    // Native SSH must use the exact admitted connection, even for shared catalog IDs.
    Connection(&'a UserService),
}

enum Resolution {
    Available(NodeRoute),
    Offline(String),
    Unbound,
}

impl Resolution {
    fn available(self) -> Option<NodeRoute> {
        match self {
            Self::Available(route) => Some(route),
            Self::Offline(_) | Self::Unbound => None,
        }
    }
}

/// Only an unbound SSH tunnel may use direct TCP. Exec and terminals require a node.
pub(crate) async fn resolve_ssh_route(
    db: &mongodb::Database,
    actor: &str,
    service_id: &str,
    ws_manager: &NodeWsManager,
    connection: Option<&UserService>,
    allowed_nodes: Option<&[String]>,
) -> AppResult<Option<NodeRoute>> {
    let (user, catalog, source) = match connection {
        Some(row) => (
            row.user_id.as_str(),
            row.catalog_service_id.as_deref().unwrap_or(&row.id),
            RouteSource::Connection(row),
        ),
        None => (actor, service_id, RouteSource::SshCatalog),
    };
    let owner = super::proxy_service::ssh_service_owner(db, user, catalog)
        .await?
        .unwrap_or_else(|| user.to_owned());
    match resolve_node_route_for_owner(db, &owner, catalog, ws_manager, source).await? {
        Resolution::Available(route) => Ok(Some(route)),
        Resolution::Unbound => Ok(None),
        Resolution::Offline(id) => {
            let name = if allowed_nodes.is_none_or(|ids| ids.contains(&id)) {
                super::node_service::listed_node_name(db, actor, &id).await?
            } else {
                None
            };
            Err(ssh_node_offline(name.as_deref()))
        }
    }
}

fn ssh_node_offline(name: Option<&str>) -> AppError {
    // The public message also travels as a WebSocket close reason (123 UTF-8 bytes).
    let mut node = "the node".to_owned();
    if let Some(name) = name.map(str::trim).filter(|name| !name.is_empty()) {
        let mut escaped: String = name.escape_debug().take(73).collect();
        if escaped.len() > 72 {
            escaped.truncate(escaped.floor_char_boundary(69));
            escaped.push('…');
        }
        node = format!("node \"{escaped}\"");
    }
    AppError::NodeOffline(format!("Start {node} and try again."))
}

pub(crate) fn unbound_ssh_exec() -> AppError {
    AppError::BadRequest(
        "No node agent is bound to this SSH service. \
         Deploy a NyxID node agent and bind it to this service to execute commands."
            .into(),
    )
}

async fn resolve_node_route_for_owner(
    db: &mongodb::Database,
    owner_user_id: &str,
    service_id: &str,
    ws_manager: &NodeWsManager,
    source: RouteSource<'_>,
) -> AppResult<Resolution> {
    let mut can_wait = matches!(source, RouteSource::Catalog | RouteSource::SshCatalog);
    loop {
        let mut configured = match source {
            RouteSource::Connection(row) => row.node_id.clone().filter(|id| !id.is_empty()),
            _ => configured_user_service_node(db, owner_user_id, service_id).await?,
        };
        let primary = match configured.as_deref() {
            Some(_) if matches!(source, RouteSource::Connection(_)) => configured.clone(),
            Some(id) if is_node_id_dispatchable(db, id, ws_manager).await? => configured.clone(),
            _ => None,
        };
        let bindings = dispatchable_bindings(
            db,
            owner_user_id,
            Some(service_id),
            ws_manager,
            &mut configured,
        )
        .await?;
        // Native SSH keeps its pinned primary ahead of the live fallbacks and
        // rechecks at send time. Detect the offline pin when it is the sole route.
        if matches!(source, RouteSource::Connection(_))
            && bindings.is_empty()
            && let Some(id) = primary.as_deref()
            && !is_node_id_dispatchable(db, id, ws_manager).await?
        {
            return Ok(Resolution::Offline(id.to_owned()));
        }
        if let Some(route) = build_node_route(collect_ordered_node_ids(primary, bindings)) {
            return Ok(Resolution::Available(route));
        }
        let Some(id) = configured else {
            return Ok(Resolution::Unbound);
        };
        if !can_wait {
            return Ok(Resolution::Offline(id));
        }
        let recovered = if matches!(source, RouteSource::SshCatalog) {
            super::node_dispatch::NodeHandover::try_wait_recent_release(db, ws_manager, &id).await?
        } else {
            super::node_dispatch::NodeHandover::wait_recent_release(db, ws_manager, &id).await
        };
        if !recovered {
            return Ok(Resolution::Offline(id));
        }
        // Re-read the service and bindings after the wait before selecting a destination.
        can_wait = false;
    }
}

async fn effective_service_owner_id(
    db: &mongodb::Database,
    actor_user_id: &str,
    service_id: &str,
) -> AppResult<String> {
    let effective_owner = crate::services::proxy_service::find_effective_service_owner(
        db,
        actor_user_id,
        None,
        Some(service_id),
    )
    .await?;

    Ok(effective_owner.unwrap_or_else(|| actor_user_id.to_string()))
}

/// The configured primary is independent of its current connectivity.
async fn configured_user_service_node(
    db: &mongodb::Database,
    owner_user_id: &str,
    service_id: &str,
) -> AppResult<Option<String>> {
    let user_service: Option<UserService> =
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .find_one(doc! {
                "user_id": owner_user_id,
                "catalog_service_id": service_id,
                "is_active": true,
            })
            .await?;

    Ok(user_service
        .and_then(|s| s.node_id)
        .filter(|id| !id.is_empty()))
}

/// Check if a user has any currently routable node bindings for a specific service.
/// Checks UserService.node_id first, then falls back to NodeServiceBindings.
pub async fn has_routable_node_bindings(
    db: &mongodb::Database,
    user_id: &str,
    service_id: &str,
    ws_manager: &NodeWsManager,
) -> AppResult<bool> {
    let owner_user_id = effective_service_owner_id(db, user_id, service_id).await?;
    Ok(resolve_node_route_for_owner(
        db,
        &owner_user_id,
        service_id,
        ws_manager,
        RouteSource::Probe,
    )
    .await?
    .available()
    .is_some())
}

/// Check whether the user's `UserService` for this catalog service explicitly
/// pins routing to a node, regardless of whether that node is currently online.
///
/// Used by the proxy to enforce the "Route via Node" contract: when a service
/// is explicitly bound to a node, requests must not silently fall back to direct
/// routing if the node is unavailable. See ChronoAIProject/NyxID#328.
pub async fn user_service_has_explicit_node(
    db: &mongodb::Database,
    user_id: &str,
    service_id: &str,
) -> AppResult<bool> {
    let owner_user_id = effective_service_owner_id(db, user_id, service_id).await?;
    let user_service: Option<UserService> =
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .find_one(doc! {
                "user_id": owner_user_id,
                "catalog_service_id": service_id,
                "is_active": true,
            })
            .await?;

    Ok(user_service
        .and_then(|s| s.node_id)
        .filter(|nid| !nid.is_empty())
        .is_some())
}

pub async fn list_dispatchable_binding_node_ids(
    db: &mongodb::Database,
    user_id: &str,
    service_id: &str,
    ws_manager: &NodeWsManager,
) -> AppResult<Vec<String>> {
    let owner_user_id = effective_service_owner_id(db, user_id, service_id).await?;
    Ok(collect_ordered_node_ids(
        None,
        load_dispatchable_bindings(db, &owner_user_id, Some(service_id), ws_manager).await?,
    ))
}

/// Configured (not connectivity-filtered) binding node IDs for a catalog
/// service, in priority order. Used by the execution-authority digest so a
/// node connectivity blip cannot false-drift a pending approval.
pub async fn list_configured_binding_node_ids(
    db: &mongodb::Database,
    user_id: &str,
    service_id: &str,
) -> AppResult<Vec<String>> {
    let owner_user_id = effective_service_owner_id(db, user_id, service_id).await?;
    configured_nodes_for_owner(db, &owner_user_id, service_id).await
}

pub(super) async fn configured_nodes_for_owner(
    db: &mongodb::Database,
    owner_user_id: &str,
    service_id: &str,
) -> AppResult<Vec<String>> {
    Ok(collect_ordered_node_ids(
        None,
        load_configured_bindings(db, owner_user_id, Some(service_id)).await?,
    ))
}

async fn load_configured_bindings(
    db: &mongodb::Database,
    owner_user_id: &str,
    service_id: Option<&str>,
) -> AppResult<Vec<NodeServiceBinding>> {
    let mut filter = doc! {
        "user_id": owner_user_id,
        "is_active": true,
    };
    if let Some(service_id) = service_id {
        filter.insert("service_id", service_id);
    }
    Ok(db
        .collection::<NodeServiceBinding>(NODE_SERVICE_BINDINGS)
        .find(filter)
        .sort(doc! { "priority": 1 })
        .await?
        .try_collect()
        .await?)
}

async fn load_dispatchable_user_service_catalog_ids(
    db: &mongodb::Database,
    user_id: &str,
    ws_manager: &NodeWsManager,
) -> AppResult<Vec<String>> {
    load_dispatchable_user_service_catalog_ids_filtered(db, user_id, ws_manager, |_| true).await
}

/// Scope-aware variant: a `UserService` catalog entry only counts as a
/// dispatchable route when its `node_id` passes `node_filter`. Used by the
/// scoped MCP discovery path so a scoped API key doesn't see platform
/// tools whose only user-service route is pinned to an out-of-scope
/// node (twenty-third-round Codex P2). `execute_tool` rejects the call
/// anyway once it sees the primary `node_id` is out of scope, so
/// discovery and execution must agree or scoped agents get broken tool
/// listings.
async fn load_dispatchable_user_service_catalog_ids_filtered<F>(
    db: &mongodb::Database,
    user_id: &str,
    ws_manager: &NodeWsManager,
    node_filter: F,
) -> AppResult<Vec<String>>
where
    F: Fn(&str) -> bool,
{
    let services: Vec<UserService> =
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .find(doc! {
                "user_id": user_id,
                "catalog_service_id": { "$type": "string" },
                "node_id": { "$type": "string", "$ne": "" },
                "is_active": true,
            })
            .await?
            .try_collect()
            .await?;

    if services.is_empty() {
        return Ok(vec![]);
    }

    let node_id_array: bson::Array = services
        .iter()
        .filter_map(|service| service.node_id.as_ref())
        .map(|node_id| bson::Bson::String(node_id.clone()))
        .collect();

    let nodes: Vec<Node> = db
        .collection::<Node>(NODES)
        .find(doc! {
            "_id": { "$in": node_id_array },
            "is_active": true,
            "status": NodeStatus::Online.as_str(),
        })
        .await?
        .try_collect()
        .await?;

    let online_nodes: HashMap<&str, &Node> = nodes.iter().map(|n| (n.id.as_str(), n)).collect();
    let mut service_ids = Vec::new();

    for service in services {
        let Some(node_id) = service.node_id.as_deref() else {
            continue;
        };
        let Some(catalog_service_id) = service.catalog_service_id.as_deref() else {
            continue;
        };

        if !node_filter(node_id) {
            continue;
        }

        if let Some(node) = online_nodes.get(node_id)
            && is_node_dispatchable(node, ws_manager)
        {
            service_ids.push(catalog_service_id.to_string());
        }
    }

    Ok(service_ids)
}

/// Return all service IDs for which the user currently has at least one dispatchable node route.
pub async fn list_routable_service_ids(
    db: &mongodb::Database,
    user_id: &str,
    ws_manager: &NodeWsManager,
) -> AppResult<Vec<String>> {
    let mut service_ids: Vec<String> = load_dispatchable_bindings(db, user_id, None, ws_manager)
        .await?
        .into_iter()
        .map(|binding| binding.service_id)
        .collect();
    service_ids.extend(load_dispatchable_user_service_catalog_ids(db, user_id, ws_manager).await?);
    service_ids.sort();
    service_ids.dedup();
    Ok(service_ids)
}

/// Scope-aware variant: a `NodeServiceBinding` only counts as a dispatchable
/// route when its `node_id` passes `node_filter`. The catalog `UserService`
/// contribution is kept because it reflects the user's own `node_id`
/// choice (the caller applies its own scope check separately).
///
/// Used by MCP discovery so scoped API keys don't see tools whose only
/// dispatchable bindings are on nodes they can't reach (eighteenth-round
/// Codex P2).
pub async fn list_routable_service_ids_filtered<F>(
    db: &mongodb::Database,
    user_id: &str,
    ws_manager: &NodeWsManager,
    node_filter: F,
) -> AppResult<Vec<String>>
where
    F: Fn(&str) -> bool,
{
    let mut service_ids: Vec<String> = load_dispatchable_bindings(db, user_id, None, ws_manager)
        .await?
        .into_iter()
        .filter(|binding| node_filter(&binding.node_id))
        .map(|binding| binding.service_id)
        .collect();
    // Pass the same scope filter into the user-service catalog path so
    // an out-of-scope `UserService.node_id` doesn't make a platform
    // tool look executable (twenty-third-round Codex P2). The caller's
    // `execute_tool` would later 403 on the primary node scope check.
    service_ids.extend(
        load_dispatchable_user_service_catalog_ids_filtered(db, user_id, ws_manager, &node_filter)
            .await?,
    );
    service_ids.sort();
    service_ids.dedup();
    Ok(service_ids)
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::{
        build_node_route, collect_ordered_node_ids, has_routable_node_bindings,
        list_dispatchable_binding_node_ids, resolve_node_route, user_service_has_explicit_node,
    };
    use crate::models::node::{COLLECTION_NAME as NODES, Node, NodeMetrics, NodeStatus};
    use crate::models::node_service_binding::{
        COLLECTION_NAME as NODE_SERVICE_BINDINGS, NodeServiceBinding,
    };
    use crate::models::org_membership::{COLLECTION_NAME as ORG_MEMBERSHIPS, OrgRole};
    use crate::models::user::{COLLECTION_NAME as USERS, UserType};
    use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
    use crate::services::node_ws_manager::NodeWsManager;
    use crate::test_utils::{connect_test_database, test_membership, test_user, test_user_service};

    fn binding(node_id: &str) -> NodeServiceBinding {
        NodeServiceBinding {
            id: uuid::Uuid::new_v4().to_string(),
            node_id: node_id.to_string(),
            user_id: "user-1".to_string(),
            service_id: "svc-1".to_string(),
            is_active: true,
            priority: 0,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn node(node_id: &str, owner_id: &str) -> Node {
        Node {
            machine: None,
            machine_confirm: Default::default(),
            allow_single_user_saved_logins: false,
            id: node_id.to_string(),
            user_id: owner_id.to_string(),
            name: format!("test-node-{node_id}"),
            status: NodeStatus::Online,
            auth_token_hash: "auth-token-hash".to_string(),
            signing_secret_encrypted: None,
            signing_secret_context_version: None,
            signing_secret_hash: "signing-secret-hash".to_string(),
            last_heartbeat_at: None,
            connected_at: Some(Utc::now()),
            metadata: None,
            metrics: NodeMetrics::default(),
            connection_owner: None,
            is_active: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    fn connected_ws_manager(node_id: &str) -> NodeWsManager {
        let manager = NodeWsManager::new(30, 100);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        manager.register_connection(node_id, tx);
        manager
    }

    #[test]
    fn expired_owner_fences_a_stale_local_socket() {
        let node_id = "node-fenced";
        let manager = connected_ws_manager(node_id);
        let mut node = node(node_id, "owner-1");
        let expired_at = Utc::now() - chrono::Duration::seconds(1);
        node.connection_owner = Some(crate::models::node::NodeConnectionOwner {
            retirement_hash_v1: None,
            handover_pending: false,
            http_signature_v2: false,
            proxy_upload_v1: false,
            http_cancellation: false,
            instance_name: "other-backend".to_string(),
            generation_id: "generation-b".to_string(),
            connection_id: "connection-b".to_string(),
            internal_base_url: "http://10.0.0.2:3002".to_string(),
            claimed_at: expired_at - chrono::Duration::seconds(30),
            renewed_at: expired_at - chrono::Duration::seconds(30),
            expires_at: expired_at,
            credential_ack_correlation: false,
            credential_target_update_v1: false,
            remote_credential_crypto_v1: false,
            machine_execution_approval_v1: false,
            proxy_max_body_size: None,
            capabilities_resolved: false,
        });

        assert!(!super::is_node_dispatchable(&node, &manager));
    }

    async fn insert_actor_org_membership(
        db: &mongodb::Database,
        actor_id: &str,
        org_id: &str,
        role: OrgRole,
    ) {
        db.collection(USERS)
            .insert_one(test_user(actor_id, UserType::Person))
            .await
            .unwrap();
        db.collection(USERS)
            .insert_one(test_user(org_id, UserType::Org))
            .await
            .unwrap();
        db.collection(ORG_MEMBERSHIPS)
            .insert_one(test_membership(org_id, actor_id, role, None))
            .await
            .unwrap();
    }

    async fn insert_user_service(
        db: &mongodb::Database,
        service_id: &str,
        owner_id: &str,
        slug: &str,
        catalog_service_id: &str,
        node_id: Option<&str>,
    ) {
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        db.collection(USER_SERVICES)
            .insert_one(test_user_service(
                service_id,
                owner_id,
                slug,
                &endpoint_id,
                Some(catalog_service_id),
                node_id,
            ))
            .await
            .unwrap();
    }

    async fn insert_node(db: &mongodb::Database, node_id: &str, owner_id: &str) {
        db.collection(NODES)
            .insert_one(node(node_id, owner_id))
            .await
            .unwrap();
    }

    /// Insert a node marked `Offline` in MongoDB. Routing filters on
    /// `status: "online"`, so this node is dropped from candidate selection
    /// even if a WS connection happens to be registered for it.
    async fn insert_offline_node(db: &mongodb::Database, node_id: &str, owner_id: &str) {
        let mut n = node(node_id, owner_id);
        n.status = NodeStatus::Offline;
        db.collection(NODES).insert_one(n).await.unwrap();
    }

    async fn insert_node_binding_with_priority(
        db: &mongodb::Database,
        node_id: &str,
        owner_id: &str,
        catalog_service_id: &str,
        priority: i32,
    ) {
        db.collection(NODE_SERVICE_BINDINGS)
            .insert_one(NodeServiceBinding {
                id: uuid::Uuid::new_v4().to_string(),
                node_id: node_id.to_string(),
                user_id: owner_id.to_string(),
                service_id: catalog_service_id.to_string(),
                is_active: true,
                priority,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();
    }

    async fn insert_node_binding(
        db: &mongodb::Database,
        node_id: &str,
        owner_id: &str,
        catalog_service_id: &str,
    ) {
        db.collection(NODE_SERVICE_BINDINGS)
            .insert_one(NodeServiceBinding {
                id: uuid::Uuid::new_v4().to_string(),
                node_id: node_id.to_string(),
                user_id: owner_id.to_string(),
                service_id: catalog_service_id.to_string(),
                is_active: true,
                priority: 0,
                created_at: Utc::now(),
                updated_at: Utc::now(),
            })
            .await
            .unwrap();
    }

    #[test]
    fn collect_ordered_node_ids_keeps_primary_first_and_dedups() {
        let node_ids = collect_ordered_node_ids(
            Some("node-primary".to_string()),
            vec![
                binding("node-primary"),
                binding("node-fallback"),
                binding("node-fallback"),
                binding("node-third"),
            ],
        );

        assert_eq!(
            node_ids,
            vec![
                "node-primary".to_string(),
                "node-fallback".to_string(),
                "node-third".to_string()
            ]
        );
    }

    #[test]
    fn build_node_route_returns_primary_and_fallbacks() {
        let route = build_node_route(vec![
            "node-primary".to_string(),
            "node-fallback".to_string(),
            "node-third".to_string(),
        ])
        .expect("route should exist");

        assert_eq!(route.node_id, "node-primary");
        assert_eq!(
            route.fallback_node_ids,
            vec!["node-fallback".to_string(), "node-third".to_string()]
        );
    }

    #[test]
    fn build_node_route_returns_none_for_empty_candidates() {
        assert!(build_node_route(vec![]).is_none());
    }

    #[test]
    fn ssh_offline_name_is_safe_in_terminal_and_websocket_close_reason() {
        let label = format!("desk\n\u{1b}\"{}", "猫".repeat(100));
        let message = super::ssh_node_offline(Some(&label)).public_message();
        assert!(message.len() <= 123);
        assert!(!message.contains(char::is_control));
        assert!(message.contains("desk") && message.ends_with("and try again."));
    }

    #[tokio::test]
    async fn ssh_route_respects_node_visibility_separately_from_org_service_access() {
        let db = connect_test_database("ssh_org_node_visibility")
            .await
            .unwrap();
        let actor = uuid::Uuid::new_v4().to_string();
        let org = uuid::Uuid::new_v4().to_string();
        let admin = uuid::Uuid::new_v4().to_string();
        insert_actor_org_membership(&db, &actor, &org, OrgRole::Member).await;
        insert_user_service(&db, "shared", &org, "shared", "catalog", None).await;
        // An org admin may bind a shared service to their personal node.
        insert_offline_node(&db, "private", &admin).await;
        insert_node_binding(&db, "private", &org, "catalog").await;
        let manager = NodeWsManager::new(30, 100);
        let resolve = || super::resolve_ssh_route(&db, &actor, "catalog", &manager, None, None);
        let message = resolve().await.err().unwrap().public_message();
        assert_eq!(message, "Node offline: Start the node and try again.");

        db.collection::<mongodb::bson::Document>(NODES)
            .update_one(
                mongodb::bson::doc! {"_id":"private"},
                mongodb::bson::doc! {"$set":{"user_id":&org}},
            )
            .await
            .unwrap();
        let error = resolve().await.err().unwrap();
        assert_eq!(error.error_code(), 8001);
        assert!(error.public_message().contains("test-node-private"));
        let restricted =
            super::resolve_ssh_route(&db, &actor, "catalog", &manager, None, Some(&[]))
                .await
                .err()
                .unwrap();
        assert_eq!(restricted.public_message(), message);
    }

    #[tokio::test]
    async fn ssh_route_handover_read_failure_stays_a_server_error() {
        let db = connect_test_database("ssh_handover_read_failure")
            .await
            .unwrap();
        let actor = uuid::Uuid::new_v4().to_string();
        insert_user_service(&db, "ssh", &actor, "ssh", "catalog", Some("recent")).await;
        // This malformed offline row is read only by the recent handover check.
        db.collection::<mongodb::bson::Document>(NODES)
            .insert_one(
                mongodb::bson::doc! {"_id":"recent", "is_active":true, "status":"offline",
                "handover_released_at": mongodb::bson::DateTime::now()},
            )
            .await
            .unwrap();
        let manager = NodeWsManager::new(30, 100);
        let error = super::resolve_ssh_route(&db, &actor, "catalog", &manager, None, None)
            .await
            .err()
            .unwrap();
        assert_eq!(error.error_code(), 1007);
        assert!(
            resolve_node_route(&db, &actor, "catalog", &manager)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn ssh_route_uses_connected_fallback_and_preserves_exact_connection_order() {
        let db = connect_test_database("ssh_fallback").await.unwrap();
        let actor = uuid::Uuid::new_v4().to_string();
        let row = test_user_service(
            "selected",
            &actor,
            "row",
            "endpoint",
            Some("catalog"),
            Some("pinned"),
        );
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&row)
            .await
            .unwrap();
        insert_offline_node(&db, "pinned", &actor).await;
        insert_node(&db, "fallback", &actor).await;
        insert_node_binding(&db, "fallback", &actor, "catalog").await;
        let manager = connected_ws_manager("fallback");
        let route = super::resolve_ssh_route(&db, &actor, "catalog", &manager, None, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(route.node_id, "fallback");
        assert!(route.fallback_node_ids.is_empty());
        let exact = super::resolve_ssh_route(&db, &actor, "catalog", &manager, Some(&row), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(exact.node_id, "pinned");
        assert_eq!(exact.fallback_node_ids, ["fallback"]);
    }

    #[tokio::test]
    async fn resolve_node_route_walks_to_org_owner_for_admin_membership() {
        let Some(db) = connect_test_database("node_route_org_admin").await else {
            eprintln!("skipping node routing integration test: no local MongoDB available");
            return;
        };
        let actor_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = "catalog-ssh-admin";
        let node_id = "node-org-admin";
        insert_actor_org_membership(&db, &actor_id, &org_id, OrgRole::Admin).await;
        insert_user_service(
            &db,
            &service_id,
            &org_id,
            "routeros",
            catalog_service_id,
            Some(node_id),
        )
        .await;
        insert_node(&db, node_id, &org_id).await;
        let ws_manager = connected_ws_manager(node_id);

        let route = resolve_node_route(&db, &actor_id, catalog_service_id, &ws_manager)
            .await
            .unwrap()
            .expect("admin should route through org-owned node");

        assert_eq!(route.node_id, node_id);
        assert!(route.fallback_node_ids.is_empty());
    }

    #[tokio::test]
    async fn resolve_node_route_walks_to_org_owner_for_member_membership() {
        let Some(db) = connect_test_database("node_route_org_member").await else {
            eprintln!("skipping node routing integration test: no local MongoDB available");
            return;
        };
        let actor_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = "catalog-ssh-member";
        let node_id = "node-org-member";
        insert_actor_org_membership(&db, &actor_id, &org_id, OrgRole::Member).await;
        insert_user_service(
            &db,
            &service_id,
            &org_id,
            "routeros",
            catalog_service_id,
            Some(node_id),
        )
        .await;
        insert_node(&db, node_id, &org_id).await;
        let ws_manager = connected_ws_manager(node_id);

        let route = resolve_node_route(&db, &actor_id, catalog_service_id, &ws_manager)
            .await
            .unwrap()
            .expect("member should route through org-owned node");

        assert_eq!(route.node_id, node_id);
    }

    #[tokio::test]
    async fn resolve_node_route_returns_none_for_viewer_membership() {
        let Some(db) = connect_test_database("node_route_org_viewer").await else {
            eprintln!("skipping node routing integration test: no local MongoDB available");
            return;
        };
        let actor_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = "catalog-ssh-viewer";
        let node_id = "node-org-viewer";
        insert_actor_org_membership(&db, &actor_id, &org_id, OrgRole::Viewer).await;
        insert_user_service(
            &db,
            &service_id,
            &org_id,
            "routeros",
            catalog_service_id,
            Some(node_id),
        )
        .await;
        insert_node(&db, node_id, &org_id).await;
        let ws_manager = connected_ws_manager(node_id);

        let route = resolve_node_route(&db, &actor_id, catalog_service_id, &ws_manager)
            .await
            .unwrap();

        assert!(route.is_none());
    }

    #[tokio::test]
    async fn resolve_node_route_prefers_personal_service_over_org_service() {
        let Some(db) = connect_test_database("node_route_personal_first").await else {
            eprintln!("skipping node routing integration test: no local MongoDB available");
            return;
        };
        let actor_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let personal_service_id = uuid::Uuid::new_v4().to_string();
        let org_service_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = "catalog-ssh-precedence";
        let personal_node_id = "node-personal";
        let org_node_id = "node-org-precedence";
        insert_actor_org_membership(&db, &actor_id, &org_id, OrgRole::Admin).await;
        insert_user_service(
            &db,
            &personal_service_id,
            &actor_id,
            "routeros",
            catalog_service_id,
            Some(personal_node_id),
        )
        .await;
        insert_user_service(
            &db,
            &org_service_id,
            &org_id,
            "routeros",
            catalog_service_id,
            Some(org_node_id),
        )
        .await;
        insert_node(&db, personal_node_id, &actor_id).await;
        insert_node(&db, org_node_id, &org_id).await;
        let ws_manager = connected_ws_manager(personal_node_id);
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        ws_manager.register_connection(org_node_id, tx);

        let route = resolve_node_route(&db, &actor_id, catalog_service_id, &ws_manager)
            .await
            .unwrap()
            .expect("personal service should route");

        assert_eq!(route.node_id, personal_node_id);
    }

    #[tokio::test]
    async fn routable_and_explicit_node_checks_walk_org_owner() {
        let Some(db) = connect_test_database("node_route_has_explicit_org").await else {
            eprintln!("skipping node routing integration test: no local MongoDB available");
            return;
        };
        let actor_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = "catalog-ssh-has-explicit";
        let node_id = "node-org-explicit";
        insert_actor_org_membership(&db, &actor_id, &org_id, OrgRole::Member).await;
        insert_user_service(
            &db,
            &service_id,
            &org_id,
            "routeros",
            catalog_service_id,
            Some(node_id),
        )
        .await;
        insert_node(&db, node_id, &org_id).await;
        let ws_manager = connected_ws_manager(node_id);

        assert!(
            has_routable_node_bindings(&db, &actor_id, catalog_service_id, &ws_manager)
                .await
                .unwrap()
        );
        assert!(
            user_service_has_explicit_node(&db, &actor_id, catalog_service_id)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn routable_and_explicit_node_checks_return_false_for_viewer() {
        let Some(db) = connect_test_database("node_route_has_explicit_viewer").await else {
            eprintln!("skipping node routing integration test: no local MongoDB available");
            return;
        };
        let actor_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = "catalog-ssh-has-explicit-viewer";
        let node_id = "node-org-explicit-viewer";
        insert_actor_org_membership(&db, &actor_id, &org_id, OrgRole::Viewer).await;
        insert_user_service(
            &db,
            &service_id,
            &org_id,
            "routeros",
            catalog_service_id,
            Some(node_id),
        )
        .await;
        insert_node(&db, node_id, &org_id).await;
        let ws_manager = connected_ws_manager(node_id);

        assert!(
            !has_routable_node_bindings(&db, &actor_id, catalog_service_id, &ws_manager)
                .await
                .unwrap()
        );
        assert!(
            !user_service_has_explicit_node(&db, &actor_id, catalog_service_id)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn list_dispatchable_binding_node_ids_walks_org_owner() {
        let Some(db) = connect_test_database("node_route_list_bindings_org").await else {
            eprintln!("skipping node routing integration test: no local MongoDB available");
            return;
        };
        let actor_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = "catalog-ssh-bindings";
        let node_id = "node-org-binding";
        insert_actor_org_membership(&db, &actor_id, &org_id, OrgRole::Member).await;
        insert_user_service(
            &db,
            &service_id,
            &org_id,
            "routeros",
            catalog_service_id,
            None,
        )
        .await;
        insert_node(&db, node_id, &org_id).await;
        insert_node_binding(&db, node_id, &org_id, catalog_service_id).await;
        let ws_manager = connected_ws_manager(node_id);

        let node_ids =
            list_dispatchable_binding_node_ids(&db, &actor_id, catalog_service_id, &ws_manager)
                .await
                .unwrap();

        assert_eq!(node_ids, vec![node_id.to_string()]);
    }

    /// Node-OFFLINE failover (issue #788): when the highest-priority node
    /// binding points at a node that is offline in MongoDB, routing must skip
    /// it and promote the next online node, with any remaining online node
    /// landing in `fallback_node_ids`. This proves the proxy's primary->
    /// fallback failover path, not just the happy-path ordering.
    #[tokio::test]
    async fn resolve_node_route_fails_over_from_offline_node_to_online_fallback() {
        let Some(db) = connect_test_database("node_route_offline_failover").await else {
            eprintln!("skipping node routing integration test: no local MongoDB available");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = "catalog-failover";
        let offline_node = "node-offline-primary";
        let online_primary = "node-online-1";
        let online_fallback = "node-online-2";

        // The user seeds a personal user service (no explicit UserService.node_id)
        // so routing comes entirely from priority-ordered bindings.
        db.collection(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        insert_user_service(
            &db,
            &service_id,
            &user_id,
            "failoveros",
            catalog_service_id,
            None,
        )
        .await;

        // Priority 0 (highest) is OFFLINE -> must be skipped.
        insert_offline_node(&db, offline_node, &user_id).await;
        insert_node_binding_with_priority(&db, offline_node, &user_id, catalog_service_id, 0).await;
        // Priority 1 and 2 are online + WS-connected.
        insert_node(&db, online_primary, &user_id).await;
        insert_node_binding_with_priority(&db, online_primary, &user_id, catalog_service_id, 1)
            .await;
        insert_node(&db, online_fallback, &user_id).await;
        insert_node_binding_with_priority(&db, online_fallback, &user_id, catalog_service_id, 2)
            .await;

        // WS connections exist for all three nodes (including the offline one),
        // so the only thing dropping the offline node is its DB status.
        let ws_manager = NodeWsManager::new(30, 100);
        for nid in [offline_node, online_primary, online_fallback] {
            let (tx, _rx) = tokio::sync::mpsc::channel(8);
            ws_manager.register_connection(nid, tx);
        }

        let route = resolve_node_route(&db, &user_id, catalog_service_id, &ws_manager)
            .await
            .unwrap()
            .expect("an online fallback node should be routable");

        assert_eq!(
            route.node_id, online_primary,
            "offline highest-priority node must be skipped in favor of the next online node"
        );
        assert_eq!(
            route.fallback_node_ids,
            vec![online_fallback.to_string()],
            "remaining online node must be available as a failover fallback"
        );
        assert!(
            !route.fallback_node_ids.contains(&offline_node.to_string()),
            "offline node must never appear in the routable set"
        );
    }

    #[tokio::test]
    async fn resolve_node_route_keeps_connected_node_with_high_historical_error_rate() {
        let Some(db) = connect_test_database("node_route_high_errors_connected").await else {
            eprintln!("skipping node routing integration test: no local MongoDB available");
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = "catalog-high-errors";
        let node_id = "node-high-error-connected";

        db.collection(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        insert_user_service(
            &db,
            &service_id,
            &user_id,
            "higherrors",
            catalog_service_id,
            Some(node_id),
        )
        .await;

        let mut high_error_node = node(node_id, &user_id);
        high_error_node.metrics = NodeMetrics {
            total_requests: 11,
            success_count: 0,
            error_count: 11,
            avg_latency_ms: 0.0,
            last_error: Some("previous routing failure".to_string()),
            last_error_at: Some(Utc::now()),
            last_success_at: None,
        };
        db.collection(NODES)
            .insert_one(high_error_node)
            .await
            .unwrap();
        let ws_manager = connected_ws_manager(node_id);

        let route = resolve_node_route(&db, &user_id, catalog_service_id, &ws_manager)
            .await
            .unwrap()
            .expect("connected online node should remain dispatchable");

        assert_eq!(route.node_id, node_id);
        assert!(route.fallback_node_ids.is_empty());
    }
}

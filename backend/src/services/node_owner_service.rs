use chrono::{DateTime, Duration, Utc};
use mongodb::bson::{self, doc};
use mongodb::options::{FindOneAndUpdateOptions, ReturnDocument};
use serde::{Deserialize, Serialize};

use crate::errors::AppResult;
use crate::models::node::{COLLECTION_NAME as NODES, Node, NodeConnectionOwner, NodeStatus};
use crate::services::node_ws_manager::NodeCapabilitiesFlags;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplicaIdentity {
    pub instance_name: String,
    pub generation_id: String,
    pub internal_base_url: String,
}

impl ReplicaIdentity {
    pub fn new(instance_name: String, internal_base_url: String) -> Self {
        Self {
            instance_name,
            generation_id: uuid::Uuid::new_v4().to_string(),
            internal_base_url,
        }
    }

    pub fn coordination_holder(&self) -> crate::models::coordination::CoordinationHolder {
        crate::models::coordination::CoordinationHolder {
            instance_id: self.instance_name.clone(),
            generation_id: self.generation_id.clone(),
        }
    }

    #[cfg(test)]
    fn with_generation(
        instance_name: impl Into<String>,
        generation_id: impl Into<String>,
        internal_base_url: impl Into<String>,
    ) -> Self {
        Self {
            instance_name: instance_name.into(),
            generation_id: generation_id.into(),
            internal_base_url: internal_base_url.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeOwnerFence {
    pub node_id: String,
    pub instance_name: String,
    pub generation_id: String,
    pub connection_id: String,
}

#[derive(Clone, Debug)]
pub struct InvalidatedNodeOwner {
    pub fence: NodeOwnerFence,
    pub internal_base_url: String,
}

impl NodeOwnerFence {
    pub fn from_owner(node_id: impl Into<String>, owner: &NodeConnectionOwner) -> Self {
        Self {
            node_id: node_id.into(),
            instance_name: owner.instance_name.clone(),
            generation_id: owner.generation_id.clone(),
            connection_id: owner.connection_id.clone(),
        }
    }

    pub(crate) fn filter(&self) -> bson::Document {
        doc! {
            "_id": &self.node_id,
            "connection_owner.instance_name": &self.instance_name,
            "connection_owner.generation_id": &self.generation_id,
            "connection_owner.connection_id": &self.connection_id,
        }
    }
}

pub async fn matches_live_fence(
    db: &mongodb::Database,
    fence: &NodeOwnerFence,
    now: DateTime<Utc>,
) -> AppResult<bool> {
    let mut filter = fence.filter();
    filter.insert("is_active", true);
    filter.insert(
        "connection_owner.expires_at",
        doc! { "$gt": bson::DateTime::from_chrono(now) },
    );
    Ok(db
        .collection::<Node>(NODES)
        .count_documents(filter)
        .limit(1)
        .await?
        == 1)
}

pub async fn invalidate_current_with_audit(
    db: &mongodb::Database,
    node_id: &str,
    audit_intent: Option<crate::models::security_effect_intent::SecurityEffectIntent>,
) -> AppResult<Option<InvalidatedNodeOwner>> {
    let Some(intent) = audit_intent else {
        let now = bson::DateTime::from_chrono(Utc::now());
        let options = FindOneAndUpdateOptions::builder()
            .return_document(ReturnDocument::Before)
            .build();
        let previous = db
            .collection::<Node>(NODES)
            .find_one_and_update(
                doc! {
                    "_id": node_id,
                    "connection_owner": { "$ne": null },
                },
                doc! {
                    "$unset": { "connection_owner": "" },
                    "$set": {
                        "status": NodeStatus::Offline.as_str(),
                        "updated_at": now,
                    },
                },
            )
            .with_options(options)
            .await?;
        return Ok(previous
            .and_then(|node| node.connection_owner)
            .map(|owner| InvalidatedNodeOwner {
                fence: NodeOwnerFence::from_owner(node_id, &owner),
                internal_base_url: owner.internal_base_url,
            }));
    };

    let db = db.clone();
    let node_id = node_id.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .write_concern(mongodb::options::WriteConcern::majority())
        .and_run2(async move |session| {
            let operation: AppResult<Option<InvalidatedNodeOwner>> = async {
                let now = bson::DateTime::from_chrono(Utc::now());
                let previous = db
                    .collection::<Node>(NODES)
                    .find_one_and_update(
                        doc! {
                            "_id": &node_id,
                            "connection_owner": { "$ne": null },
                        },
                        doc! {
                            "$unset": { "connection_owner": "" },
                            "$set": {
                                "status": NodeStatus::Offline.as_str(),
                                "updated_at": now,
                            },
                        },
                    )
                    .return_document(ReturnDocument::Before)
                    .session(&mut *session)
                    .await?;
                let invalidated = previous
                    .and_then(|node| node.connection_owner)
                    .map(|owner| InvalidatedNodeOwner {
                        fence: NodeOwnerFence::from_owner(&node_id, &owner),
                        internal_base_url: owner.internal_base_url,
                    });
                if invalidated.is_some() {
                    super::security_effect_service::enqueue_in_session(
                        &db,
                        session,
                        std::slice::from_ref(&intent),
                    )
                    .await?;
                }
                Ok(invalidated)
            }
            .await;
            super::api_key_mutation_service::transaction_result(operation)
        })
        .await
        .map_err(super::api_key_mutation_service::map_transaction_error)
}

pub fn live_owner(node: &Node, now: DateTime<Utc>) -> Option<&NodeConnectionOwner> {
    if !node.is_active {
        return None;
    }
    node.connection_owner
        .as_ref()
        .filter(|owner| owner.is_live_at(now))
}

/// Whether a node has a live socket on any replica.
///
/// Once an owner record exists it is authoritative, including when expired.
/// The local-map fallback is only for sockets accepted by a pre-owner-record
/// replica during a rolling upgrade.
pub fn is_connected_somewhere(node: &Node, local_connected: bool, now: DateTime<Utc>) -> bool {
    if !node.is_active {
        return false;
    }
    match node.connection_owner.as_ref() {
        Some(owner) => owner.is_live_at(now),
        None => local_connected,
    }
}

/// A prepared handshake fences earlier, unresolved offers before the agent
/// discards their secrets. Preparing an offer never changes the live owner.
pub(crate) struct RetirementOffer {
    pub predecessor: Option<NodeOwnerFence>,
    pub predecessor_hash: Option<String>,
    pub connection_id: String,
    pub auth_token_hash: String,
}

impl RetirementOffer {
    fn predecessor_filter(&self) -> Option<bson::Document> {
        let mut filter = self.predecessor.as_ref()?.filter();
        filter.insert(
            "connection_owner.retirement_hash_v1",
            self.predecessor_hash.as_ref()?,
        );
        Some(filter)
    }
}

fn claim_filter(
    node_id: &str,
    identity: &ReplicaIdentity,
    predecessor: Option<bson::Document>,
) -> bson::Document {
    if let Some(mut exact) = predecessor {
        exact.insert("is_active", true);
        return exact;
    }
    let eligible = vec![
        doc! { "connection_owner": null },
        doc! { "connection_owner.expires_at": { "$lte": bson::DateTime::from_chrono(Utc::now()) } },
        doc! {
            "connection_owner.instance_name": &identity.instance_name,
            "connection_owner.generation_id": &identity.generation_id,
        },
    ];
    doc! { "_id": node_id, "is_active": true, "$or": eligible }
}

pub(crate) async fn prepare_offer(
    db: &mongodb::Database,
    node_id: &str,
    identity: &ReplicaIdentity,
    offer: &RetirementOffer,
) -> AppResult<bool> {
    let mut filter = claim_filter(node_id, identity, offer.predecessor_filter());
    filter.insert("auth_token_hash", &offer.auth_token_hash);
    Ok(db
        .collection::<Node>(NODES)
        .update_one(
            filter,
            doc! {
                "$set": { "retirement_offer_v1": &offer.connection_id },
            },
        )
        .await?
        .matched_count
        == 1)
}

pub async fn claim(
    db: &mongodb::Database,
    node_id: &str,
    identity: &ReplicaIdentity,
    connection_id: &str,
    lease_ttl: std::time::Duration,
) -> AppResult<Option<NodeConnectionOwner>> {
    claim_confirmed(db, node_id, identity, connection_id, lease_ttl, None, None).await
}

pub(crate) async fn claim_confirmed(
    db: &mongodb::Database,
    node_id: &str,
    identity: &ReplicaIdentity,
    connection_id: &str,
    lease_ttl: std::time::Duration,
    offer: Option<&RetirementOffer>,
    retirement_hash: Option<String>,
) -> AppResult<Option<NodeConnectionOwner>> {
    let predecessor = retirement_hash
        .as_ref()
        .and_then(|_| offer?.predecessor_filter());
    let mut filter = claim_filter(node_id, identity, predecessor);
    if let Some(offer) = offer {
        filter.insert("retirement_offer_v1", &offer.connection_id);
        filter.insert("auth_token_hash", &offer.auth_token_hash);
    }
    let now = Utc::now();
    let expires_at =
        now + Duration::from_std(lease_ttl).unwrap_or_else(|_| Duration::seconds(i64::MAX / 4));
    let owner = NodeConnectionOwner {
        retirement_hash_v1: retirement_hash,
        handover_pending: false,
        http_signature_v2: false,
        proxy_upload_v1: false,
        http_cancellation: false,
        instance_name: identity.instance_name.clone(),
        generation_id: identity.generation_id.clone(),
        connection_id: connection_id.to_string(),
        internal_base_url: identity.internal_base_url.clone(),
        claimed_at: now,
        renewed_at: now,
        expires_at,
        credential_ack_correlation: false,
        credential_target_update_v1: false,
        remote_credential_crypto_v1: false,
        machine_execution_approval_v1: false,
        proxy_max_body_size: None,
        capabilities_resolved: false,
    };
    let owner_doc = bson::to_document(&owner).map_err(|error| {
        crate::errors::AppError::Internal(format!(
            "Failed to serialize node connection owner: {error}"
        ))
    })?;
    let now_bson = bson::DateTime::from_chrono(now);
    let options = FindOneAndUpdateOptions::builder()
        .return_document(ReturnDocument::After)
        .build();

    let claimed = db
        .collection::<Node>(NODES)
        .find_one_and_update(
            filter,
            doc! {
                "$unset": { "retirement_offer_v1": "", "handover_released_at": "" },
                "$set": {
                    "connection_owner": owner_doc,
                    "status": NodeStatus::Online.as_str(),
                    "connected_at": &now_bson,
                    "last_heartbeat_at": &now_bson,
                    "updated_at": &now_bson,
                },
            },
        )
        .with_options(options)
        .await?;

    Ok(claimed.and_then(|node| node.connection_owner))
}

pub async fn renew(
    db: &mongodb::Database,
    fence: &NodeOwnerFence,
    lease_ttl: std::time::Duration,
    observed_node_heartbeat: bool,
) -> AppResult<bool> {
    let now = Utc::now();
    let expires_at =
        now + Duration::from_std(lease_ttl).unwrap_or_else(|_| Duration::seconds(i64::MAX / 4));
    let now_bson = bson::DateTime::from_chrono(now);
    let expires_bson = bson::DateTime::from_chrono(expires_at);
    let mut set = doc! {
        "connection_owner.renewed_at": &now_bson,
        "connection_owner.expires_at": expires_bson,
        "updated_at": &now_bson,
    };
    if observed_node_heartbeat {
        set.insert("last_heartbeat_at", now_bson);
    }

    let mut filter = fence.filter();
    filter.insert("is_active", true);
    let result = db
        .collection::<Node>(NODES)
        .update_one(filter, doc! { "$set": set })
        .await?;
    Ok(result.matched_count == 1)
}

pub async fn record_capabilities(
    db: &mongodb::Database,
    fence: &NodeOwnerFence,
    capabilities: NodeCapabilitiesFlags,
    resolved: bool,
    machine: Option<&nyxid_machine::MachineProfile>,
) -> AppResult<bool> {
    let now = bson::DateTime::from_chrono(Utc::now());
    let result = db
        .collection::<Node>(NODES)
        .update_one(
            fence.filter(),
            doc! {
                "$set": {
                    "machine": bson::to_bson(&machine).map_err(|_| crate::errors::AppError::Internal("Machine profile encoding failed".into()))?,
                    "connection_owner.http_signature_v2": capabilities.http_signature_v2,
                    "connection_owner.proxy_upload_v1": capabilities.proxy_upload_v1,
                    "connection_owner.http_cancellation": capabilities.http_cancellation,
                    "connection_owner.credential_ack_correlation": capabilities.credential_ack_correlation,
                    "connection_owner.credential_target_update_v1": capabilities.credential_target_update_v1,
                    "connection_owner.remote_credential_crypto_v1": capabilities.remote_credential_crypto_v1,
                    "connection_owner.machine_execution_approval_v1": capabilities.machine_execution_approval_v1,
                    "connection_owner.proxy_max_body_size": capabilities.proxy_max_body_size.map(|value| value as i64),
                    "connection_owner.capabilities_resolved": resolved,
                    "updated_at": now,
                },
            },
        )
        .await?;
    if result.matched_count == 1 && machine.is_some_and(|m| m.enabled()) {
        super::machine_update_service::seed_policy(db, &fence.node_id).await?;
    }
    Ok(result.matched_count == 1)
}

pub async fn release(db: &mongodb::Database, fence: &NodeOwnerFence) -> AppResult<bool> {
    let now = bson::DateTime::from_chrono(Utc::now());
    let result = db
        .collection::<Node>(NODES)
        .update_one(
            fence.filter(),
            doc! {
                "$unset": { "connection_owner": "" },
                "$set": {
                    "handover_released_at": now,
                    "status": NodeStatus::Offline.as_str(),
                    "updated_at": now,
                },
            },
        )
        .await?;
    super::shutdown::process().record_release("node_owners", result.matched_count);
    Ok(result.matched_count == 1)
}

pub async fn clear_expired(db: &mongodb::Database, now: DateTime<Utc>) -> AppResult<u64> {
    let now_bson = bson::DateTime::from_chrono(now);
    let result = db
        .collection::<Node>(NODES)
        .update_many(
            doc! { "connection_owner.expires_at": { "$lte": &now_bson } },
            doc! {
                "$unset": { "connection_owner": "" },
                "$set": {
                    "status": NodeStatus::Offline.as_str(),
                    "updated_at": &now_bson,
                },
            },
        )
        .await?;
    Ok(result.modified_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::node::{NodeMetadata, NodeMetrics};

    fn node(id: &str) -> Node {
        let now = Utc::now();
        Node {
            machine: None,
            machine_confirm: Default::default(),
            allow_single_user_saved_logins: false,
            id: id.to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            name: "owner-test".to_string(),
            status: NodeStatus::Offline,
            auth_token_hash: "hash".to_string(),
            signing_secret_encrypted: None,
            signing_secret_context_version: None,
            signing_secret_hash: "signing-hash".to_string(),
            last_heartbeat_at: None,
            connected_at: None,
            metadata: None::<NodeMetadata>,
            metrics: NodeMetrics::default(),
            connection_owner: None,
            is_active: true,
            created_at: now,
            updated_at: now,
        }
    }

    #[tokio::test]
    async fn racing_retirement_offers_displace_one_fence_and_terminate_its_tunnel() {
        use crate::services::node_ws_manager::{NodeSshTunnelRequest, NodeWsManager};
        let db = crate::test_utils::connect_test_database("retired_owner_race")
            .await
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        db.collection::<Node>(NODES)
            .insert_one(node(&id))
            .await
            .unwrap();
        let identity = |name: &str| ReplicaIdentity::new(name.into(), "http://127.0.0.1:1".into());
        let a = identity("a");
        let b = identity("b");
        let c = identity("c");
        let ttl = std::time::Duration::from_secs(90);
        let hash = crate::crypto::token::hash_token("test-predecessor-secret");
        let owner = claim_confirmed(&db, &id, &a, "original", ttl, None, Some(hash.clone()))
            .await
            .unwrap()
            .unwrap();
        let fence = NodeOwnerFence::from_owner(&id, &owner);
        let manager = std::sync::Arc::new(NodeWsManager::new(1, 10));
        let (sender, mut agent) = tokio::sync::mpsc::channel(16);
        let (_, mut close) = manager.register_connection_with_id(&id, "original".into(), sender);
        let open = manager.open_ssh_tunnel_prepared(
            &id,
            NodeSshTunnelRequest {
                session_id: "session".into(),
                service_id: "service".into(),
                host: "host.invalid".into(),
                port: 22,
            },
            None,
            Some("original"),
            crate::services::billing::route_inventory::internal_node_dispatch_permit(),
        );
        let acknowledge = async {
            assert!(agent.recv().await.is_some());
            assert!(manager.deliver_ssh_tunnel_opened(&id, "session"));
        };
        let (tunnel, ()) = tokio::join!(open, acknowledge);
        let mut tunnel = tunnel.unwrap();
        drop(agent);
        let offer = |connection_id: &str| RetirementOffer {
            predecessor: Some(fence.clone()),
            predecessor_hash: Some(hash.clone()),
            connection_id: connection_id.into(),
            auth_token_hash: "hash".into(),
        };
        let ob = offer("b");
        let oc = offer("c");
        let (pb, pc) = tokio::join!(
            prepare_offer(&db, &id, &b, &ob),
            prepare_offer(&db, &id, &c, &oc)
        );
        assert!(pb.unwrap() && pc.unwrap());
        let claim_offer = async |replica: &ReplicaIdentity, offered: &RetirementOffer| {
            claim_confirmed(
                &db,
                &id,
                replica,
                &offered.connection_id,
                ttl,
                Some(offered),
                Some(crate::crypto::token::hash_token(&offered.connection_id)),
            )
            .await
            .unwrap()
        };
        let (wb, wc) = tokio::join!(claim_offer(&b, &ob), claim_offer(&c, &oc));
        assert_eq!(usize::from(wb.is_some()) + usize::from(wc.is_some()), 1);
        assert!(!prepare_offer(&db, &id, &b, &ob).await.unwrap());
        assert!(!matches_live_fence(&db, &fence, Utc::now()).await.unwrap());
        assert!(!release(&db, &fence).await.unwrap());
        crate::handlers::node_ws::node_ws_manager_owner_lease_sweep(
            &db,
            &manager,
            &a,
            ttl.as_secs(),
        )
        .await;
        close.changed().await.unwrap();
        assert!(!manager.has_connection(&id, "original"));
        assert!(tunnel.recv().await.is_none());
        assert!(
            manager
                .send_ssh_tunnel_data(&id, "session", b"test")
                .is_err()
        );
        let (fresh, mut receiver) = tokio::sync::mpsc::channel(4);
        manager.register_connection_with_id(&id, "later-connection".into(), fresh);
        assert!(manager.close_ssh_tunnel(&id, "session").is_err());
        assert!(manager.close_web_terminal(&id, "session").is_err());
        assert!(
            manager
                .send_web_terminal_resize(&id, "session", 80, 24)
                .is_err()
        );
        assert!(
            manager
                .send_ws_proxy_close(&id, "session", None, None)
                .is_err()
        );
        assert!(receiver.try_recv().is_err());
    }

    #[tokio::test]
    async fn stale_owner_can_be_reclaimed_and_old_fence_cannot_release_replacement() {
        let Some(db) = crate::test_utils::connect_test_database("node_owner_fence").await else {
            return;
        };
        let node_id = uuid::Uuid::new_v4().to_string();
        db.collection::<Node>(NODES)
            .insert_one(node(&node_id))
            .await
            .unwrap();
        let identity_a =
            ReplicaIdentity::with_generation("backend-0", "generation-a", "http://10.0.0.1:3002");
        let identity_b =
            ReplicaIdentity::with_generation("backend-1", "generation-b", "http://10.0.0.2:3002");

        let owner_a = claim(
            &db,
            &node_id,
            &identity_a,
            "connection-a",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            claim(
                &db,
                &node_id,
                &identity_b,
                "connection-b",
                std::time::Duration::from_secs(30),
            )
            .await
            .unwrap()
            .is_none()
        );

        db.collection::<Node>(NODES)
            .update_one(
                doc! { "_id": &node_id },
                doc! { "$set": { "connection_owner.expires_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(1)) } },
            )
            .await
            .unwrap();
        let owner_b = claim(
            &db,
            &node_id,
            &identity_b,
            "connection-b",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(
            !release(&db, &NodeOwnerFence::from_owner(&node_id, &owner_a))
                .await
                .unwrap()
        );
        let stored = db
            .collection::<Node>(NODES)
            .find_one(doc! { "_id": &node_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            stored.connection_owner.unwrap().connection_id,
            owner_b.connection_id
        );
    }

    #[tokio::test]
    async fn reconnect_in_same_generation_fences_old_connection() {
        let Some(db) = crate::test_utils::connect_test_database("node_owner_reconnect").await
        else {
            return;
        };
        let node_id = uuid::Uuid::new_v4().to_string();
        db.collection::<Node>(NODES)
            .insert_one(node(&node_id))
            .await
            .unwrap();
        let identity =
            ReplicaIdentity::with_generation("backend-0", "generation-a", "http://10.0.0.1:3002");
        let first = claim(
            &db,
            &node_id,
            &identity,
            "connection-a",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
        let second = claim(
            &db,
            &node_id,
            &identity,
            "connection-b",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();

        let negotiated = NodeCapabilitiesFlags {
            machine_execution_approval_v1: true,
            ..Default::default()
        };
        assert!(
            !record_capabilities(
                &db,
                &NodeOwnerFence::from_owner(&node_id, &first),
                negotiated,
                true,
                None
            )
            .await
            .unwrap()
        );
        assert!(
            record_capabilities(
                &db,
                &NodeOwnerFence::from_owner(&node_id, &second),
                negotiated,
                true,
                None
            )
            .await
            .unwrap()
        );
        let current = db
            .collection::<Node>(NODES)
            .find_one(doc! {"_id": &node_id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            current
                .connection_owner
                .unwrap()
                .machine_execution_approval_v1
        );

        assert!(
            !renew(
                &db,
                &NodeOwnerFence::from_owner(&node_id, &first),
                std::time::Duration::from_secs(30),
                false,
            )
            .await
            .unwrap()
        );
        assert!(
            renew(
                &db,
                &NodeOwnerFence::from_owner(&node_id, &second),
                std::time::Duration::from_secs(30),
                false,
            )
            .await
            .unwrap()
        );
    }

    #[tokio::test]
    async fn inactive_node_cannot_renew_connection_owner() {
        let Some(db) = crate::test_utils::connect_test_database("node_owner_inactive").await else {
            return;
        };
        let node_id = uuid::Uuid::new_v4().to_string();
        db.collection::<Node>(NODES)
            .insert_one(node(&node_id))
            .await
            .unwrap();
        let identity =
            ReplicaIdentity::with_generation("backend-0", "generation-a", "http://10.0.0.1:3002");
        let owner = claim(
            &db,
            &node_id,
            &identity,
            "connection-a",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
        db.collection::<Node>(NODES)
            .update_one(
                doc! { "_id": &node_id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();

        assert!(
            !renew(
                &db,
                &NodeOwnerFence::from_owner(&node_id, &owner),
                std::time::Duration::from_secs(30),
                true,
            )
            .await
            .unwrap()
        );
    }
}

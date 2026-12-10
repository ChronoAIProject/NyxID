use super::*;
use crate::services::{
    node_owner_service::{self, NodeOwnerFence},
    node_ws_manager::{NodeCapabilitiesFlags, NodeCapabilitiesMsg},
};

pub(crate) async fn peer(
    f: &Fixture,
    node: &Node,
    response: Value,
) -> (
    tokio::task::JoinHandle<()>,
    tokio::sync::mpsc::Receiver<nyxid_machine::Request>,
) {
    let (fence, task, requests) = peer_before_status(f, node, response).await;
    publish_profile(&f.state, node, &fence).await;
    (task, requests)
}

pub(crate) async fn publish_profile(state: &crate::AppState, node: &Node, fence: &NodeOwnerFence) {
    let caps: NodeCapabilitiesMsg =
        serde_json::from_value(json!({"machine":node.machine})).unwrap();
    state.node_ws_manager.record_capabilities(&node.id, &caps);
    assert!(
        node_owner_service::record_capabilities(
            &state.db,
            fence,
            NodeCapabilitiesFlags::default(),
            true,
            node.machine.as_ref(),
        )
        .await
        .unwrap()
    );
}

pub(crate) async fn claim_peer(
    state: &crate::AppState,
    node: &Node,
    sender: tokio::sync::mpsc::Sender<crate::services::node_ws_manager::NodeOutboundMessage>,
) -> NodeOwnerFence {
    let connection_id =
        crate::test_utils::register_test_node_connection(state, &node.id, sender).await;
    NodeOwnerFence {
        node_id: node.id.clone(),
        instance_name: state.replica_identity.instance_name.clone(),
        generation_id: state.replica_identity.generation_id.clone(),
        connection_id,
    }
}

pub(crate) async fn register_ready_peer(
    state: &crate::AppState,
    node: &Node,
    sender: tokio::sync::mpsc::Sender<crate::services::node_ws_manager::NodeOutboundMessage>,
) {
    let fence = claim_peer(state, node, sender).await;
    publish_profile(state, node, &fence).await;
}

pub(crate) async fn peer_before_status(
    f: &Fixture,
    node: &Node,
    response: Value,
) -> (
    NodeOwnerFence,
    tokio::task::JoinHandle<()>,
    tokio::sync::mpsc::Receiver<nyxid_machine::Request>,
) {
    use crate::services::node_ws_manager::NodeOutboundMessage;
    let (sender, mut receiver) = tokio::sync::mpsc::channel(32);
    let manager = f.state.node_ws_manager.clone();
    let fence = claim_peer(&f.state, node, sender).await;
    let key =
        node_service::get_node_signing_secret(&f.state.db, &f.state.encryption_keys, &node.id)
            .await
            .unwrap();
    let id = node.id.clone();
    let (seen, requests) = tokio::sync::mpsc::channel(32);
    let task = tokio::spawn(async move {
        let mut replay = nyxid_machine::signing::ReplayGuard::default();
        while let Some(message) = receiver.recv().await {
            let NodeOutboundMessage::Text(text) = message else {
                continue;
            };
            let request: nyxid_machine::Request = serde_json::from_str(&text).unwrap();
            replay
                .verify(&request, &id, &key, chrono::Utc::now().timestamp())
                .unwrap();
            manager.deliver_machine_result(
                &id,
                nyxid_machine::Response {
                    request_id: request.request_id.clone(),
                    result: response.clone(),
                },
            );
            let _ = seen.try_send(request);
        }
    });
    (fence, task, requests)
}

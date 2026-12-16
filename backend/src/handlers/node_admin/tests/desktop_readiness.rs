use super::{get_node, insert_node, insert_users, test_node};
use crate::models::user::UserType;
use crate::services::node_owner_service::{self, NodeOwnerFence};
use crate::services::node_ws_manager::NodeCapabilitiesFlags;
use crate::test_utils::{
    connect_test_database, register_test_node_connection, test_app_state, test_auth_user, test_user,
};
use axum::Json;
use axum::extract::{Path, State};
use nyxid_machine::MachineProfile;
use tokio::sync::mpsc;
use uuid::Uuid;

#[tokio::test]
async fn owner_get_waits_for_replacement_connection_desktop_readiness() {
    let db = connect_test_database("node_desktop_reclaim")
        .await
        .expect("local MongoDB required for desktop readiness test");
    let owner_id = Uuid::new_v4().to_string();
    let node = test_node(&owner_id, "desktop-node");
    insert_users(&db, vec![test_user(&owner_id, UserType::Person)]).await;
    insert_node(&db, &node).await;
    let state = test_app_state(db);
    let owner_status = || {
        get_node(
            State(state.clone()),
            test_auth_user(&owner_id),
            Path(node.id.clone()),
        )
    };

    let (tx, _old_rx) = mpsc::channel(1);
    let fence = NodeOwnerFence {
        node_id: node.id.clone(),
        instance_name: state.replica_identity.instance_name.clone(),
        generation_id: state.replica_identity.generation_id.clone(),
        connection_id: register_test_node_connection(&state, &node.id, tx).await,
    };
    let previous_profile = MachineProfile {
        runtime_id: "previous-runtime".into(),
        computer: true,
        computer_ready: true,
        ..Default::default()
    };
    assert!(
        node_owner_service::record_capabilities(
            &state.db,
            &fence,
            NodeCapabilitiesFlags::default(),
            true,
            Some(&previous_profile),
        )
        .await
        .expect("record previous owner's profile")
    );
    let Json(before) = owner_status().await.expect("read previous owner status");
    assert!(before.is_connected && before.capabilities_resolved);
    assert_eq!(before.machine.as_ref(), Some(&previous_profile));

    assert!(
        node_owner_service::release(&state.db, &fence)
            .await
            .expect("release previous owner")
    );
    assert!(
        state
            .node_ws_manager
            .unregister_connection_if(&node.id, &fence.connection_id)
    );
    let (tx, _replacement_rx) = mpsc::channel(1);
    let replacement_id = register_test_node_connection(&state, &node.id, tx).await;
    assert_ne!(replacement_id, fence.connection_id);

    // Read after claim and before the replacement sends its first status update.
    let Json(after) = owner_status().await.expect("read replacement owner status");
    assert!(after.is_connected);
    assert!(!after.capabilities_resolved);
    let desktop_ready = after.machine.as_ref().is_some_and(|p| p.computer_ready);
    assert!(
        !desktop_ready,
        "owner GET reports desktop ready for an unresolved replacement connection (profile runtime: {:?})",
        after
            .machine
            .as_ref()
            .map(|profile| profile.runtime_id.as_str())
    );
}

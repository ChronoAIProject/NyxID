use super::*;
use crate::services::machine_desktop_admission::{
    self as admission, DesktopAdmission, DesktopSelection, ReadyDesktop,
};
use nyxid_machine::{MachineProfile, Operation, Request, desktop::Display};

async fn resolve(
    fixture: &ReplicaFixture,
    profile: MachineProfile,
) -> (ReadyDesktop, crate::models::node::NodeConnectionOwner) {
    let capabilities = serde_json::from_value(serde_json::json!({"machine":profile})).unwrap();
    fixture
        .owner_manager
        .record_capabilities(&fixture.node_id, &capabilities);
    let node = crate::services::node_service::get_node_by_id(&fixture.db, &fixture.node_id)
        .await
        .unwrap()
        .unwrap();
    let fence = node_owner_service::NodeOwnerFence::from_owner(
        &node.id,
        node.connection_owner.as_ref().unwrap(),
    );
    let selection = DesktopSelection {
        display: Display::Secure,
        separated: false,
    };
    assert!(matches!(
        admission::classify(Some(&node), selection, None),
        DesktopAdmission::Starting(_)
    ));
    assert!(
        node_owner_service::record_capabilities(
            &fixture.db,
            &fence,
            Default::default(),
            true,
            Some(&profile),
        )
        .await
        .unwrap()
    );
    let DesktopAdmission::Ready(ready) =
        admission::read(&fixture.db, &fixture.node_id, selection, Some(&fence))
            .await
            .unwrap()
    else {
        panic!("resolved owner must be ready");
    };
    (ready, node.connection_owner.unwrap())
}

fn computer_profile() -> MachineProfile {
    MachineProfile {
        version: nyxid_machine::PROTOCOL_VERSION,
        computer: true,
        ..Default::default()
    }
}

fn browser_profile() -> MachineProfile {
    MachineProfile {
        version: nyxid_machine::PROTOCOL_VERSION,
        files: true,
        browser: Some(true),
        ..Default::default()
    }
}

#[tokio::test]
async fn machine_desktop_cross_replica_binary_relay_is_session_scoped() {
    assert_cross_replica_binary_relay(computer_profile()).await;
}

#[tokio::test]
async fn machine_desktop_cross_replica_browser_only_binary_relay_is_session_scoped() {
    assert_cross_replica_binary_relay(browser_profile()).await;
}

#[tokio::test]
async fn machine_desktop_local_browser_only_stream_uses_admitted_connection() {
    use nyxid_machine::binary::{Frame, Kind};

    let fixture = two_replica_fixture("machine_desktop_local_browser")
        .await
        .unwrap();
    let (ready, _) = resolve(&fixture, browser_profile()).await;
    let frame = Frame {
        kind: Kind::Desktop,
        end: false,
        id: uuid::Uuid::new_v4(),
        sequence: 1,
        bytes: &[1, 2, 3],
    };
    let mut stream = fixture
        .owner_manager
        .desktop_stream(
            &fixture.node_id,
            &frame.id.to_string(),
            Some(&ready.fence().connection_id),
        )
        .expect("the current browser-only connection must admit a stream");
    let encoded = frame.encode().unwrap();
    fixture
        .owner_manager
        .deliver_desktop_frame(&fixture.node_id, &frame, &encoded);
    let received = tokio::time::timeout(Duration::from_secs(3), stream.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received.as_ref(), &encoded);
    fixture.db.drop().await.unwrap();
}

async fn assert_cross_replica_binary_relay(profile: MachineProfile) {
    use nyxid_machine::binary::{Frame, Kind};
    let mut fixture = two_replica_fixture("machine_desktop_replicas")
        .await
        .unwrap();
    let (ready, _) = resolve(&fixture, profile).await;
    let session = uuid::Uuid::new_v4();
    let mut stream = fixture
        .caller_dispatch
        .open_machine_desktop_on(&ready, &session.to_string())
        .await
        .unwrap();
    let image = vec![93; 128 * 1024];
    let unrelated = Frame {
        kind: Kind::Desktop,
        end: false,
        id: uuid::Uuid::new_v4(),
        sequence: 1,
        bytes: &image,
    };
    fixture.owner_manager.deliver_desktop_frame(
        &fixture.node_id,
        &unrelated,
        &unrelated.encode().unwrap(),
    );
    let frame = Frame {
        id: session,
        ..unrelated
    };
    let encoded = frame.encode().unwrap();
    fixture
        .owner_manager
        .deliver_desktop_frame(&fixture.node_id, &frame, &encoded);
    let received = tokio::time::timeout(Duration::from_secs(3), stream.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received.as_ref(), &encoded);
    assert!(stream.try_recv().is_err());
    let input = Frame {
        kind: Kind::Input,
        end: false,
        id: session,
        sequence: 2,
        bytes: b"signed-human-input",
    }
    .encode()
    .unwrap();
    stream
        .send_input(&fixture.caller_dispatch, input.clone())
        .unwrap();
    let NodeOutboundMessage::Binary(received) =
        tokio::time::timeout(Duration::from_secs(3), fixture.outbound.recv())
            .await
            .unwrap()
            .unwrap()
    else {
        panic!("desktop input must stay binary");
    };
    assert_eq!(received, input);
    drop(stream);
    fixture.db.drop().await.unwrap();
}

#[tokio::test]
async fn machine_desktop_cross_replica_open_and_input_stay_on_the_admitted_connection() {
    let fixture = two_replica_fixture("machine_desktop_replica_replace")
        .await
        .unwrap();
    let (ready, old_owner) = resolve(&fixture, computer_profile()).await;
    let session = uuid::Uuid::new_v4().to_string();
    let mut stream = fixture
        .caller_dispatch
        .open_machine_desktop_on(&ready, &session)
        .await
        .unwrap();

    assert!(
        node_owner_service::release(&fixture.db, ready.fence())
            .await
            .unwrap()
    );
    assert!(
        fixture
            .owner_manager
            .unregister_connection_if(&fixture.node_id, &old_owner.connection_id,)
    );
    let replacement =
        ReplicaIdentity::new("replacement-replica".into(), old_owner.internal_base_url);
    let connection = uuid::Uuid::new_v4().to_string();
    let (tx, mut replacement_inbox) = mpsc::channel(8);
    fixture
        .caller_dispatch
        .local_manager()
        .register_connection_with_id(&fixture.node_id, connection.clone(), tx);
    let owner = node_owner_service::claim(
        &fixture.db,
        &fixture.node_id,
        &replacement,
        &connection,
        Duration::from_secs(30),
    )
    .await
    .unwrap()
    .unwrap();
    let fence = node_owner_service::NodeOwnerFence::from_owner(&fixture.node_id, &owner);
    let profile = MachineProfile {
        computer: true,
        ..Default::default()
    };
    assert!(
        node_owner_service::record_capabilities(
            &fixture.db,
            &fence,
            Default::default(),
            true,
            Some(&profile),
        )
        .await
        .unwrap()
    );

    let request = Request {
        version: 1,
        authority: None,
        external_authority: None,
        request_id: uuid::Uuid::new_v4().to_string(),
        node_id: fixture.node_id.clone(),
        operation: Operation::DesktopOpen,
        parameters: serde_json::json!({"session_id":session}),
        timestamp: chrono::Utc::now().timestamp(),
        nonce: String::new(),
        signature: String::new(),
    };
    assert!(
        fixture
            .caller_dispatch
            .open_machine_desktop_on(&ready, &session)
            .await
            .is_err()
    );
    assert!(
        fixture
            .caller_dispatch
            .desktop_command_on(&ready, request)
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_secs(3), stream.recv())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        stream
            .send_input(&fixture.caller_dispatch, vec![1, 2, 3])
            .is_err()
    );
    assert!(replacement_inbox.try_recv().is_err());
    fixture.db.drop().await.unwrap();
}

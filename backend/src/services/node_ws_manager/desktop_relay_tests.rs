use super::{NodeCapabilitiesMsg, NodeWsManager};
use crate::services::machine_desktop_relay::{DesktopReceiver, DesktopRelayEnd};
use nyxid_machine::{
    MachineProfile, PROTOCOL_VERSION,
    binary::{Frame, Kind},
};
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;

const FIRST_REFUSAL: &[u8] = br#"{"tool":"","event":"input_error","input_tool":"type_text","reason":"redactor_full","input_paused":true,"text_not_inserted":true}"#;
const LATER_REFUSAL: &[u8] = br#"{"tool":"","event":"input_error","input_tool":"press_key","reason":"redactor_full","input_paused":true}"#;
const WAIT: Duration = Duration::from_secs(5);

fn desktop_viewer() -> (NodeWsManager, Uuid, DesktopReceiver) {
    let manager = NodeWsManager::new(5, 100);
    let (node_tx, _node_rx) = mpsc::channel(1);
    manager.register_connection_with_id("node", "socket".into(), node_tx);
    manager.record_capabilities(
        "node",
        &NodeCapabilitiesMsg {
            machine: Some(MachineProfile {
                version: PROTOCOL_VERSION,
                computer: true,
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let desktop_id = Uuid::new_v4();
    let viewer = manager
        .desktop_stream("node", &desktop_id.to_string(), Some("socket"))
        .unwrap();
    (manager, desktop_id, viewer)
}

fn deliver(manager: &NodeWsManager, desktop_id: Uuid, sequence: u64, kind: Kind, payload: &[u8]) {
    let frame = Frame {
        kind,
        end: false,
        id: desktop_id,
        sequence,
        bytes: payload,
    };
    let wire = frame.encode().unwrap();
    manager.deliver_desktop_frame("node", &frame, &wire);
}

async fn activity_through(viewer: &mut DesktopReceiver, last: u64) -> (Vec<u64>, bool) {
    tokio::time::timeout(WAIT, async {
        let mut received = Vec::new();
        let mut first_refusal_intact = false;
        while let Ok(wire) = viewer.recv().await {
            let frame = Frame::decode(&wire).unwrap();
            if frame.kind == Kind::DesktopActivity {
                received.push(frame.sequence);
                first_refusal_intact |= frame.bytes == FIRST_REFUSAL;
                if frame.sequence == last {
                    return (received, first_refusal_intact);
                }
            }
        }
        panic!("desktop viewer stream closed before the last activity frame");
    })
    .await
    .expect("desktop viewer did not receive the last activity frame")
}

#[tokio::test(flavor = "current_thread")]
async fn desktop_activity_survives_broadcast_lag() {
    let (manager, desktop_id, mut viewer) = desktop_viewer();
    // Publish before yielding so the broadcast subscriber lags independently
    // of socket timing or task scheduling.
    for (sequence, kind, payload) in [
        (1, Kind::Desktop, &[][..]),
        (2, Kind::DesktopActivity, FIRST_REFUSAL),
        (3, Kind::Desktop, &[][..]),
        (4, Kind::DesktopActivity, LATER_REFUSAL),
        (5, Kind::Desktop, &[][..]),
        (6, Kind::DesktopActivity, LATER_REFUSAL),
        (7, Kind::DesktopActivity, LATER_REFUSAL),
    ] {
        deliver(&manager, desktop_id, sequence, kind, payload);
    }

    let (received, first_refusal_intact) = activity_through(&mut viewer, 7).await;
    assert!(
        received == [2, 4, 6, 7] && first_refusal_intact,
        "desktop broadcast lost or reordered activity (expected 4 frames, received {}, first refusal intact: {})",
        received.len(),
        first_refusal_intact,
    );
}

#[tokio::test(flavor = "current_thread")]
async fn desktop_activity_survives_full_local_forward_queue() {
    let (manager, desktop_id, mut viewer) = desktop_viewer();
    deliver(&manager, desktop_id, 1, Kind::Desktop, &[]);
    deliver(&manager, desktop_id, 2, Kind::Desktop, &[]);
    deliver(
        &manager,
        desktop_id,
        3,
        Kind::DesktopActivity,
        FIRST_REFUSAL,
    );
    deliver(
        &manager,
        desktop_id,
        4,
        Kind::DesktopActivity,
        LATER_REFUSAL,
    );

    let (received, first_refusal_intact) = activity_through(&mut viewer, 4).await;
    assert!(
        received == [3, 4] && first_refusal_intact,
        "desktop local forward queue dropped activity (expected 2 frames, received {}, first refusal intact: {})",
        received.len(),
        first_refusal_intact,
    );
}

#[tokio::test]
async fn desktop_activity_overflow_is_terminal_and_scoped_to_the_slow_viewer() {
    let (manager, id, mut slow) = desktop_viewer();
    let mut fast = manager
        .desktop_stream("node", &id.to_string(), Some("socket"))
        .unwrap();
    for sequence in 1..=33 {
        deliver(&manager, id, sequence, Kind::DesktopActivity, FIRST_REFUSAL);
        let data = tokio::time::timeout(WAIT, fast.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(Frame::decode(&data).unwrap().sequence, sequence);
    }
    assert_eq!(slow.terminal().ended(), Some(DesktopRelayEnd::Overflow));
    assert_eq!(slow.recv().await.unwrap_err(), DesktopRelayEnd::Overflow);
    drop(slow);
    drop(fast);
    assert!(
        manager
            .connections
            .get("node")
            .unwrap()
            .desktop_streams
            .is_empty()
    );
}

#[tokio::test]
async fn replaced_node_reader_cannot_publish_to_the_new_desktop() {
    let (manager, id, mut old) = desktop_viewer();
    let (sender, _receiver) = mpsc::channel(1);
    manager.register_connection_with_id("node", "replacement".into(), sender);
    manager.record_capabilities(
        "node",
        &NodeCapabilitiesMsg {
            machine: Some(MachineProfile {
                version: PROTOCOL_VERSION,
                computer: true,
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    assert_eq!(
        old.recv().await.unwrap_err(),
        DesktopRelayEnd::UpstreamClosed
    );
    let mut viewer = manager
        .desktop_stream("node", &id.to_string(), Some("replacement"))
        .unwrap();
    let data = Frame {
        kind: Kind::DesktopActivity,
        end: false,
        id,
        sequence: 1,
        bytes: FIRST_REFUSAL,
    }
    .encode()
    .unwrap();
    assert!(manager.deliver_desktop_packet("node", "socket", &data));
    assert!(viewer.try_recv().is_err());
    assert!(manager.deliver_desktop_packet("node", "replacement", &data));
    assert!(*viewer.recv().await.unwrap() == data);
}

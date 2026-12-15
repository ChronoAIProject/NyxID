use super::super::{DuplexServerFrame, NODES, NodeOwnerFence};
use super::owner;
use crate::services::{
    machine_desktop_admission::{self as admission, DesktopAdmission, DesktopSelection},
    machine_desktop_relay::DesktopRelayEnd,
};
use crate::test_utils::{connect_test_database, test_app_state, test_app_state_no_db};
use futures::{SinkExt, StreamExt};
use mongodb::bson::{self, doc};
use nyxid_machine::binary::{Frame, Kind};
use nyxid_machine::{MachineProfile, PROTOCOL_VERSION, desktop::Display};
use std::time::Duration;
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tokio_tungstenite::{accept_async, tungstenite::Message};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(5);
const REFUSAL: &[u8] = br#"{"tool":"","event":"input_error","input_tool":"type_text","reason":"redactor_full","input_paused":true,"text_not_inserted":true}"#;

enum ReplicaOutput {
    Frame(Vec<u8>),
    Barrier(oneshot::Sender<()>),
    Overflow,
}

async fn replica(
    close_before_open: bool,
) -> (url::Url, mpsc::Sender<ReplicaOutput>, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = url::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let (tx, mut rx) = mpsc::channel::<ReplicaOutput>(8);
    let task = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        assert!(socket.next().await.unwrap().unwrap().is_text());
        if close_before_open {
            socket
                .send(Message::Text(overflow_message()))
                .await
                .unwrap();
            return;
        }
        let opened = DuplexServerFrame::Opened {
            selected_protocol: None,
        };
        socket
            .send(Message::Text(
                serde_json::to_string(&opened).unwrap().into(),
            ))
            .await
            .unwrap();
        while let Some(output) = rx.recv().await {
            match output {
                ReplicaOutput::Frame(data) => {
                    socket.send(Message::Binary(data.into())).await.unwrap()
                }
                ReplicaOutput::Barrier(ack) => {
                    socket
                        .send(Message::Ping([19].as_slice().into()))
                        .await
                        .unwrap();
                    let pong = socket.next().await.unwrap().unwrap();
                    assert!(matches!(pong, Message::Pong(bytes) if bytes.as_ref() == [19]));
                    ack.send(()).unwrap();
                }
                ReplicaOutput::Overflow => {
                    socket
                        .send(Message::Text(overflow_message()))
                        .await
                        .unwrap();
                    return;
                }
            }
        }
    });
    (base, tx, task)
}

fn overflow_message() -> tokio_tungstenite::tungstenite::Utf8Bytes {
    serde_json::to_string(&DuplexServerFrame::Closed {
        code: Some(1008),
        reason: Some("desktop_relay_overflow".into()),
        error: None,
    })
    .unwrap()
    .into()
}

fn frame(desktop_id: Uuid, sequence: u64, kind: Kind) -> Vec<u8> {
    Frame {
        kind,
        end: false,
        id: desktop_id,
        sequence,
        bytes: if kind == Kind::DesktopActivity {
            REFUSAL
        } else {
            &[]
        },
    }
    .encode()
    .unwrap()
}

fn record_activity(data: &[u8], activity: &mut Vec<u64>) {
    let frame = Frame::decode(data).unwrap();
    if frame.kind == Kind::DesktopActivity {
        assert!(
            frame.bytes == REFUSAL,
            "refusal metadata changed in transit"
        );
        activity.push(frame.sequence);
    }
}

#[tokio::test]
async fn desktop_activity_survives_full_remote_ingress() {
    let (base, feed, replica_task) = replica(false).await;
    let state = test_app_state_no_db().await;
    let desktop_id = Uuid::new_v4();
    let fence = NodeOwnerFence::from_owner("node", &owner("remote", "generation-remote"));
    let mut stream = state
        .node_dispatch
        .open_remote_desktop(base, "node", fence, desktop_id)
        .await
        .unwrap();

    for (sequence, kind) in [
        (1, Kind::Desktop),
        (2, Kind::Desktop),
        (3, Kind::DesktopActivity),
        (4, Kind::Desktop),
        (5, Kind::DesktopActivity),
        (6, Kind::DesktopActivity),
        (7, Kind::DesktopActivity),
    ] {
        feed.send(ReplicaOutput::Frame(frame(desktop_id, sequence, kind)))
            .await
            .unwrap();
    }
    // The Pong follows the entire burst on the receiving replica. Hold the
    // viewer until that barrier without closing the upstream WebSocket.
    barrier(&feed).await;
    let mut activity = Vec::new();
    for _ in 0..5 {
        let data = tokio::time::timeout(WAIT, stream.recv())
            .await
            .unwrap()
            .unwrap();
        record_activity(&data, &mut activity);
    }
    drop(feed);
    replica_task.await.unwrap();
    assert!(
        activity == [3, 5, 6, 7],
        "desktop remote ingress dropped activity (expected 4 frames, received {})",
        activity.len(),
    );
}

#[tokio::test]
async fn desktop_activity_survives_full_remote_adapter() {
    let db = connect_test_database("desktop_remote_adapter")
        .await
        .unwrap();
    let (base, feed, replica_task) = replica(false).await;
    let mut remote_owner = owner("remote", "generation-remote");
    remote_owner.internal_base_url = base.to_string();
    let node_id = Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    db.collection::<bson::Document>(NODES)
        .insert_one(doc! {
            "_id": &node_id,
            "user_id": "owner",
            "name": "desktop relay fixture",
            "status": "online",
            "auth_token_hash": "",
            "connection_owner": bson::to_document(&remote_owner).unwrap(),
            "machine": bson::to_document(&MachineProfile {
                version: PROTOCOL_VERSION,
                computer: true,
                computer_ready: true,
                ..Default::default()
            }).unwrap(),
            "is_active": true,
            "created_at": now,
            "updated_at": now,
        })
        .await
        .unwrap();
    let state = test_app_state(db.clone());
    let desktop_id = Uuid::new_v4();
    let DesktopAdmission::Ready(ready) = admission::read(
        &db,
        &node_id,
        DesktopSelection {
            display: Display::Secure,
            separated: false,
        },
        None,
    )
    .await
    .unwrap() else {
        panic!("remote desktop fixture must be ready");
    };
    let mut viewer = state
        .node_dispatch
        .open_machine_desktop_on(&ready, &desktop_id.to_string())
        .await
        .unwrap();

    for sequence in 1..=2 {
        feed.send(ReplicaOutput::Frame(frame(
            desktop_id,
            sequence,
            Kind::Desktop,
        )))
        .await
        .unwrap();
    }
    barrier(&feed).await;
    feed.send(ReplicaOutput::Frame(frame(
        desktop_id,
        3,
        Kind::DesktopActivity,
    )))
    .await
    .unwrap();
    barrier(&feed).await;

    let mut activity = Vec::new();
    for _ in 0..2 {
        let data = tokio::time::timeout(WAIT, viewer.recv())
            .await
            .unwrap()
            .unwrap();
        record_activity(&data, &mut activity);
    }
    drop(feed);
    replica_task.await.unwrap();
    db.drop().await.unwrap();

    assert!(
        activity == [3],
        "desktop remote adapter dropped activity (expected 1 frame, received {})",
        activity.len(),
    );
}

async fn barrier(feed: &mpsc::Sender<ReplicaOutput>) {
    let (ack, done) = oneshot::channel();
    feed.send(ReplicaOutput::Barrier(ack)).await.unwrap();
    tokio::time::timeout(WAIT, done).await.unwrap().unwrap();
}

#[tokio::test]
async fn desktop_activity_propagates_owner_overflow() {
    let (base, feed, replica_task) = replica(false).await;
    let state = test_app_state_no_db().await;
    let desktop_id = Uuid::new_v4();
    let fence = NodeOwnerFence::from_owner("node", &owner("remote", "generation-remote"));
    let mut stream = state
        .node_dispatch
        .open_remote_desktop(base, "node", fence, desktop_id)
        .await
        .unwrap();
    feed.send(ReplicaOutput::Frame(frame(
        desktop_id,
        1,
        Kind::DesktopActivity,
    )))
    .await
    .unwrap();
    barrier(&feed).await;
    feed.send(ReplicaOutput::Overflow).await.unwrap();
    let end = tokio::time::timeout(WAIT, stream.terminal().wait())
        .await
        .unwrap();
    assert_eq!(end, DesktopRelayEnd::Overflow);
    assert_eq!(stream.recv().await.unwrap_err(), DesktopRelayEnd::Overflow);
    assert!(stream.send_input(&state.node_dispatch, Vec::new()).is_err());
    replica_task.await.unwrap();
}

#[tokio::test]
async fn desktop_activity_propagates_overflow_before_remote_opened() {
    let (base, _feed, replica_task) = replica(true).await;
    let state = test_app_state_no_db().await;
    let desktop_id = Uuid::new_v4();
    let fence = NodeOwnerFence::from_owner("node", &owner("remote", "generation-remote"));
    let mut stream = state
        .node_dispatch
        .open_remote_desktop(base, "node", fence, desktop_id)
        .await
        .unwrap();
    assert_eq!(stream.terminal().ended(), Some(DesktopRelayEnd::Overflow));
    assert_eq!(stream.recv().await.unwrap_err(), DesktopRelayEnd::Overflow);
    replica_task.await.unwrap();
}

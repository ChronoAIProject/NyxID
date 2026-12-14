use super::{DesktopDelivery, NodeWsMessage, supervise_connection};
use crate::node::machine::Runtime;
use futures::{SinkExt, StreamExt};
use nyxid_machine::{
    Operation, Request,
    binary::{Frame, Kind},
};
use std::{pin::pin, time::Duration};
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_tungstenite::{
    accept_async, connect_async,
    tungstenite::{Error, Message, error::ProtocolError},
};
use uuid::Uuid;

const TEST_BUDGET: Duration = Duration::from_secs(5);

enum Disconnect {
    ActivityOverflow,
    RefusalTimeout,
    WriterExit,
}

fn desktop_input() -> Vec<u8> {
    let id = Uuid::new_v4();
    let request = Request {
        version: 1,
        authority: None,
        external_authority: None,
        request_id: Uuid::new_v4().to_string(),
        node_id: "test-node".into(),
        operation: Operation::DesktopInput,
        parameters: serde_json::json!({"session_id": id, "display": "secure"}),
        timestamp: 0,
        nonce: String::new(),
        signature: String::new(),
    };
    Frame {
        kind: Kind::Input,
        end: false,
        id,
        sequence: 1,
        bytes: &serde_json::to_vec(&request).unwrap(),
    }
    .encode()
    .unwrap()
}

async fn supervise_while_handling_desktop_input(disconnect: Disconnect) {
    let root = tempfile::tempdir().unwrap();
    let runtime = Runtime::new(&Default::default(), "test-node", root.path()).unwrap();
    let input_guard = runtime.hold_desktop_input_for_test().await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let url = format!("ws://{address}");
    let (socket, mut peer) = timeout(TEST_BUDGET, async {
        let (client, server) = tokio::join!(connect_async(url), async {
            let (stream, _) = listener.accept().await.unwrap();
            accept_async(stream).await.unwrap()
        });
        (client.unwrap().0, server)
    })
    .await
    .unwrap();
    let (sink, mut stream) = socket.split();
    const WRITER_CAPACITY: usize = 256;
    let (sender, mut receiver) = mpsc::channel(WRITER_CAPACITY);
    for _ in 0..WRITER_CAPACITY {
        sender.try_send(NodeWsMessage::Binary(vec![1])).unwrap();
    }
    let (delivery, interrupted) = DesktopDelivery::new(sender);
    let interruption = interrupted.clone();
    let (finish_writer, writer_finished) = oneshot::channel();
    let (handler_started, in_handler) = oneshot::channel();
    let reader_runtime = runtime.clone();

    let connection = tokio::spawn(supervise_connection(
        interrupted,
        async move {
            let _ = writer_finished.await;
            drop(sink);
        },
        async move {
            let Message::Binary(bytes) = stream.next().await.unwrap().unwrap() else {
                panic!("expected binary desktop input");
            };
            let mut handler = pin!(reader_runtime.binary(&bytes));
            // The real input handler must be waiting for the held desktop lock.
            assert!(futures::poll!(&mut handler).is_pending());
            handler_started.send(()).unwrap();
            handler.await;
        },
    ));
    peer.send(Message::Binary(desktop_input().into()))
        .await
        .unwrap();
    timeout(TEST_BUDGET, in_handler).await.unwrap().unwrap();

    match disconnect {
        Disconnect::ActivityOverflow => {
            delivery.try_activity(vec![2]);
            assert!(!*interruption.borrow());
            assert!(!connection.is_finished());
            assert_eq!(receiver.len(), WRITER_CAPACITY);
            for _ in 0..WRITER_CAPACITY {
                assert!(
                    matches!(receiver.try_recv(), Ok(NodeWsMessage::Binary(bytes)) if bytes == [1])
                );
            }
            drop(input_guard);
            // The reader can complete normally after the lock is released.
            assert!(
                timeout(TEST_BUDGET, connection)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_some()
            );
            return;
        }
        Disconnect::RefusalTimeout => delivery.send_refusal(vec![2]).await,
        Disconnect::WriterExit => finish_writer.send(()).unwrap(),
    }

    let closed = timeout(TEST_BUDGET, peer.next())
        .await
        .expect("peer stayed open while the desktop input handler waited");
    assert!(matches!(
        closed,
        None | Some(Ok(Message::Close(_)))
            | Some(Err(Error::ConnectionClosed
                | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake)))
    ));
    assert!(
        timeout(TEST_BUDGET, connection)
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    assert_eq!(receiver.len(), WRITER_CAPACITY);
    drop(input_guard);
}

#[tokio::test]
async fn activity_overflow_drops_notice_without_interrupting_node_socket() {
    supervise_while_handling_desktop_input(Disconnect::ActivityOverflow).await;
}

#[tokio::test]
async fn refusal_timeout_closes_socket_with_pending_desktop_input() {
    supervise_while_handling_desktop_input(Disconnect::RefusalTimeout).await;
}

#[tokio::test]
async fn writer_exit_closes_socket_with_pending_desktop_input() {
    supervise_while_handling_desktop_input(Disconnect::WriterExit).await;
}

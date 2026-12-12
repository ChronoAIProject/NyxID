use crate::node::ws_client::NodeWsMessage;
use std::{ops::Deref, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    task::JoinSet,
};

const REFUSAL_BUDGET: Duration = Duration::from_millis(200);

#[derive(Clone)]
pub struct DesktopDelivery {
    sender: mpsc::Sender<NodeWsMessage>,
    interrupted: watch::Sender<bool>,
}

impl DesktopDelivery {
    pub(super) fn new(sender: mpsc::Sender<NodeWsMessage>) -> (Self, watch::Receiver<bool>) {
        let (interrupted, receiver) = watch::channel(false);
        (
            Self {
                sender,
                interrupted,
            },
            receiver,
        )
    }

    pub(crate) fn try_activity(&self, frame: Vec<u8>) {
        if self.sender.try_send(NodeWsMessage::Binary(frame)).is_err() {
            self.interrupt();
        }
    }

    pub(crate) async fn send_refusal(&self, frame: Vec<u8>) {
        if !tokio::time::timeout(
            REFUSAL_BUDGET,
            self.sender.send(NodeWsMessage::Binary(frame)),
        )
        .await
        .is_ok_and(|result| result.is_ok())
        {
            self.interrupt();
        }
    }

    fn interrupt(&self) {
        if !self.interrupted.send_replace(true) {
            tracing::warn!("Desktop activity could not be sent. Reconnecting the node WebSocket.");
        }
    }
}

impl From<mpsc::Sender<NodeWsMessage>> for DesktopDelivery {
    fn from(sender: mpsc::Sender<NodeWsMessage>) -> Self {
        Self::new(sender).0
    }
}

impl Deref for DesktopDelivery {
    type Target = mpsc::Sender<NodeWsMessage>;

    fn deref(&self) -> &Self::Target {
        &self.sender
    }
}

async fn until_interrupted(
    mut interrupted: watch::Receiver<bool>,
    writer: impl Future<Output = ()>,
) {
    tokio::select! {
        biased;
        _ = interrupted.wait_for(|interrupted| *interrupted) => {}
        () = writer => {}
    }
}

pub(super) async fn supervise_connection<T>(
    mut interrupted: watch::Receiver<bool>,
    writer: impl Future<Output = ()> + Send + 'static,
    reader: impl Future<Output = T>,
) -> Option<T> {
    let mut writers = JoinSet::new();
    writers.spawn(until_interrupted(interrupted.clone(), writer));
    let result = tokio::select! {
        biased;
        _ = interrupted.wait_for(|interrupted| *interrupted) => None,
        joined = writers.join_next() => {
            if joined.is_some_and(|result| result.is_err()) {
                tracing::warn!("Node WebSocket writer task failed");
            }
            None
        }
        result = reader => Some(result),
    };
    // The reader future owns its half. Join the cancelled writer so the
    // transport is gone before the caller waits for machine or proxy cleanup.
    writers.shutdown().await;
    result
}

#[cfg(test)]
#[path = "desktop_delivery/connection_tests.rs"]
mod connection_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::pending;

    #[tokio::test]
    async fn activity_overflow_interrupts_a_stalled_writer() {
        for refusal in [false, true] {
            let (sender, mut receiver) = mpsc::channel(1);
            sender.try_send(NodeWsMessage::Binary(vec![1])).unwrap();
            let (desktop, interrupted) = DesktopDelivery::new(sender);

            let writer = tokio::spawn(until_interrupted(interrupted, pending()));
            if refusal {
                desktop.send_refusal(vec![2]).await;
            } else {
                desktop.try_activity(vec![2]);
            }

            tokio::time::timeout(Duration::from_secs(1), writer)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(receiver.len(), 1);
            assert!(
                matches!(receiver.try_recv(), Ok(NodeWsMessage::Binary(bytes)) if bytes == [1])
            );
        }
    }

    #[tokio::test]
    async fn accepted_activity_keeps_the_writer_live_and_ordered() {
        let (sender, mut receiver) = mpsc::channel(2);
        let (desktop, interrupted) = DesktopDelivery::new(sender);
        desktop.try_activity(vec![1]);
        desktop.send_refusal(vec![2]).await;
        assert!(!*interrupted.borrow());
        for expected in [1, 2] {
            assert!(
                matches!(receiver.try_recv(), Ok(NodeWsMessage::Binary(bytes)) if bytes == [expected])
            );
        }
    }
}

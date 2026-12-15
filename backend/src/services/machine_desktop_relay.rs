use dashmap::DashMap;
use nyxid_machine::binary::{self, Frame, Kind};
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

pub(crate) const WRITE_BUDGET: Duration = Duration::from_secs(3);
pub(crate) const OVERFLOW_CODE: &str = "desktop_relay_overflow";
pub(crate) const OVERFLOW_MESSAGE: &str =
    "Desktop notices were interrupted. Review the remote state before reconnecting.";
const ACTIVITY_CAPACITY: usize = 32;
const ACTIVITY_BATCH: usize = 8;
type Bytes = Arc<Vec<u8>>;

/// A cancelled or failed WebSocket write may leave a partially buffered
/// message. Drop the socket in that case rather than flushing it with a close.
#[derive(Default)]
pub(crate) struct DesktopWriter {
    incomplete: bool,
}

impl DesktopWriter {
    pub(crate) fn can_close(&self) -> bool {
        !self.incomplete
    }

    pub(crate) async fn send<T, E>(
        &mut self,
        write: impl Future<Output = Result<T, E>>,
    ) -> Result<T, DesktopRelayEnd> {
        self.incomplete = true;
        match tokio::time::timeout(WRITE_BUDGET, write).await {
            Ok(Ok(value)) => {
                self.incomplete = false;
                Ok(value)
            }
            Ok(Err(_)) => Err(DesktopRelayEnd::UpstreamClosed),
            Err(_) => {
                tracing::debug!(
                    reason = DesktopRelayEnd::WriteTimeout.code(),
                    "Desktop write timed out"
                );
                Err(DesktopRelayEnd::WriteTimeout)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopRelayEnd {
    Overflow,
    InvalidFrame,
    WriteTimeout,
    UpstreamClosed,
}

impl DesktopRelayEnd {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Overflow => OVERFLOW_CODE,
            Self::InvalidFrame => "desktop_relay_invalid_frame",
            Self::WriteTimeout => "desktop_relay_write_timeout",
            Self::UpstreamClosed => "desktop_relay_closed",
        }
    }

    pub(super) fn from_wire(code: Option<&str>) -> Self {
        match code {
            Some(OVERFLOW_CODE) => Self::Overflow,
            Some("desktop_relay_invalid_frame") => Self::InvalidFrame,
            Some("desktop_relay_write_timeout") => Self::WriteTimeout,
            _ => Self::UpstreamClosed,
        }
    }
}

#[derive(Clone)]
pub(crate) struct DesktopTerminal(watch::Receiver<Option<DesktopRelayEnd>>);

impl DesktopTerminal {
    pub(crate) fn ended(&self) -> Option<DesktopRelayEnd> {
        (*self.0.borrow()).or_else(|| {
            self.0
                .has_changed()
                .is_err()
                .then_some(DesktopRelayEnd::UpstreamClosed)
        })
    }

    pub(crate) async fn wait(mut self) -> DesktopRelayEnd {
        self.0
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|reason| *reason)
            .unwrap_or(DesktopRelayEnd::UpstreamClosed)
    }
}

#[derive(Default)]
pub(super) struct DesktopRelays(Arc<DashMap<Uuid, Arc<DesktopRelayHub>>>);

impl DesktopRelays {
    pub(super) fn subscribe_session(
        &self,
        session: &str,
    ) -> crate::errors::AppResult<DesktopReceiver> {
        let id =
            Uuid::parse_str(session).map_err(|_| crate::errors::AppError::MachineNotAllowed)?;
        Ok(self.subscribe(id))
    }

    fn subscribe(&self, id: Uuid) -> DesktopReceiver {
        let hub = self.0.entry(id).or_insert_with(|| DesktopRelayHub::new(id));
        let mut receiver = hub.subscribe();
        receiver.registry = Some(Arc::downgrade(&self.0));
        receiver
    }

    pub(super) fn publish(&self, id: Uuid, data: &[u8]) {
        let Some(hub) = self.0.get(&id) else { return };
        hub.publish(data);
    }

    pub(super) fn clear(&self) {
        for hub in self.0.iter() {
            hub.end(DesktopRelayEnd::UpstreamClosed);
        }
        self.0.clear();
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

struct Subscriber {
    activity: mpsc::Sender<Bytes>,
    terminal: watch::Sender<Option<DesktopRelayEnd>>,
}

type Registry = DashMap<Uuid, Arc<DesktopRelayHub>>;

pub(super) struct DesktopRelayHub {
    id: Uuid,
    image: watch::Sender<Option<(u64, Bytes)>>,
    state: Mutex<HubState>,
}

#[derive(Default)]
struct HubState {
    subscribers: HashMap<Uuid, Subscriber>,
    ended: Option<DesktopRelayEnd>,
}

impl DesktopRelayHub {
    pub(super) fn new(id: Uuid) -> Arc<Self> {
        Arc::new(Self {
            id,
            image: watch::channel(None).0,
            state: Mutex::default(),
        })
    }

    pub(super) fn subscribe(self: &Arc<Self>) -> DesktopReceiver {
        let at = Uuid::new_v4();
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        let (activity_tx, activity) = mpsc::channel(ACTIVITY_CAPACITY);
        let (terminal_tx, terminal) = watch::channel(state.ended);
        if state.ended.is_none() {
            state.subscribers.insert(
                at,
                Subscriber {
                    activity: activity_tx,
                    terminal: terminal_tx,
                },
            );
        }
        DesktopReceiver {
            at,
            id: self.id,
            hub: Arc::downgrade(self),
            registry: None,
            image: self.image.subscribe(),
            activity,
            terminal: DesktopTerminal(terminal),
            dropped: CancellationToken::new(),
            activity_run: 0,
        }
    }

    pub(super) fn end(&self, reason: DesktopRelayEnd) {
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if state.ended.is_none() {
            state.ended = Some(reason);
            for (_, sub) in state.subscribers.drain() {
                sub.terminal.send_replace(Some(reason));
            }
            self.image.send_replace(None);
        }
    }

    pub(super) fn publish(&self, data: &[u8]) {
        let Ok(frame) = Frame::decode(data) else {
            return self.end(DesktopRelayEnd::InvalidFrame);
        };
        if frame.id != self.id || frame.end || data[5] != 0 {
            return self.end(DesktopRelayEnd::InvalidFrame);
        }
        let mut state = self.state.lock().unwrap_or_else(|err| err.into_inner());
        if state.subscribers.is_empty() {
            return;
        }
        match frame.kind {
            Kind::Desktop => {
                self.image.send_if_modified(|image| {
                    if image
                        .as_ref()
                        .is_some_and(|(sequence, _)| *sequence >= frame.sequence)
                    {
                        return false;
                    }
                    *image = Some((frame.sequence, Arc::new(data.to_vec())));
                    true
                });
            }
            Kind::DesktopActivity => {
                let bytes = Arc::new(data.to_vec());
                state
                    .subscribers
                    .retain(|_, sub| match sub.activity.try_send(bytes.clone()) {
                        Ok(()) => true,
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            tracing::warn!(
                                queue_depth = ACTIVITY_CAPACITY,
                                reason = OVERFLOW_CODE,
                                "Desktop relay terminated"
                            );
                            sub.terminal.send_replace(Some(DesktopRelayEnd::Overflow));
                            false
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => false,
                    });
            }
            _ => {
                drop(state);
                self.end(DesktopRelayEnd::InvalidFrame);
            }
        }
    }

    fn unsubscribe(&self, at: Uuid) {
        self.state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .subscribers
            .remove(&at);
    }

    fn is_empty(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .subscribers
            .is_empty()
    }
}

pub(crate) struct DesktopReceiver {
    at: Uuid,
    id: Uuid,
    hub: Weak<DesktopRelayHub>,
    registry: Option<Weak<Registry>>,
    image: watch::Receiver<Option<(u64, Bytes)>>,
    activity: mpsc::Receiver<Bytes>,
    terminal: DesktopTerminal,
    dropped: CancellationToken,
    activity_run: usize,
}

impl DesktopReceiver {
    pub(crate) fn terminal(&self) -> DesktopTerminal {
        self.terminal.clone()
    }

    pub(super) fn dropped(&self) -> CancellationToken {
        self.dropped.clone()
    }

    fn pending_image(&mut self) -> Option<Bytes> {
        if self.image.has_changed().unwrap_or_default() {
            let image = self
                .image
                .borrow_and_update()
                .as_ref()
                .map(|(_, bytes)| bytes.clone());
            if image.is_some() {
                self.activity_run = 0;
            }
            image
        } else {
            None
        }
    }

    pub(crate) async fn recv(&mut self) -> Result<Bytes, DesktopRelayEnd> {
        loop {
            if let Some(end) = self.terminal.ended() {
                return Err(end);
            }
            if self.activity_run >= ACTIVITY_BATCH
                && let Some(bytes) = self.pending_image()
            {
                return self.deliver(bytes);
            }
            tokio::select! {
                biased;
                end = self.terminal.clone().wait() => return Err(end),
                frame = self.activity.recv() => {
                    let bytes = frame.ok_or_else(|| self.terminal.ended().unwrap_or(DesktopRelayEnd::UpstreamClosed))?;
                    self.activity_run = (self.activity_run + 1).min(ACTIVITY_BATCH);
                    return self.deliver(bytes);
                }
                result = self.image.changed() => {
                    result.map_err(|_| self.terminal.ended().unwrap_or(DesktopRelayEnd::UpstreamClosed))?;
                    // changed() marks the image seen, so read the slot directly.
                    let image = self.image.borrow_and_update().as_ref().map(|(_, bytes)| bytes.clone());
                    if let Some(bytes) = image {
                        self.activity_run = 0;
                        return self.deliver(bytes);
                    }
                }
            }
        }
    }

    fn deliver(&self, bytes: Bytes) -> Result<Bytes, DesktopRelayEnd> {
        self.terminal.ended().map_or(Ok(bytes), Err)
    }

    #[cfg(test)]
    pub(crate) fn try_recv(&mut self) -> Result<Bytes, mpsc::error::TryRecvError> {
        if self.terminal.ended().is_some() {
            return Err(mpsc::error::TryRecvError::Disconnected);
        }
        match self.activity.try_recv() {
            Err(mpsc::error::TryRecvError::Empty) => {
                self.pending_image().ok_or(mpsc::error::TryRecvError::Empty)
            }
            frame => frame,
        }
    }
}

impl Drop for DesktopReceiver {
    fn drop(&mut self) {
        self.dropped.cancel();
        if let Some(hub) = self.hub.upgrade() {
            hub.unsubscribe(self.at);
            if let Some(registry) = self.registry.as_ref().and_then(Weak::upgrade) {
                registry.remove_if(&self.id, |_, candidate| {
                    Arc::ptr_eq(&hub, candidate) && candidate.is_empty()
                });
            }
        }
    }
}

/// Identify the desktop before decoding so an oversized packet can terminate
/// its own stream without affecting other viewers or the node socket.
pub(super) fn desktop_packet_id(data: &[u8]) -> Option<Uuid> {
    if binary::is_machine(data)
        && data.get(4).is_some_and(|kind| {
            *kind == Kind::Desktop as u8 || *kind == Kind::DesktopActivity as u8
        })
    {
        Uuid::from_slice(data.get(6..22)?).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests;

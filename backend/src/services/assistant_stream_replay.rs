use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, LazyLock, Mutex},
};

use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, broadcast, watch};

const MAX_EVENTS: usize = 512;
const MAX_BYTES: usize = 512 * 1024;
const MAX_REPLICA_BYTES: usize = 32 * 1024 * 1024;
const WINDOW_RESERVATION: u32 = 1024;
const MAX_SUBSCRIPTIONS_PER_OWNER: usize = 8;

#[derive(Clone, Hash, PartialEq, Eq)]
pub(crate) struct Key {
    pub owner: String,
    pub conversation: String,
    pub turn: String,
}

pub(crate) struct Frame {
    pub cursor: u64,
    pub name: String,
    pub data: String,
    bytes: OwnedSemaphorePermit,
}

#[derive(Default)]
struct Window {
    events: VecDeque<Arc<Frame>>,
    bytes: usize,
    through: u64,
}

impl Window {
    fn push(&mut self, cursor: u64, name: String, data: String, budget: &Arc<Semaphore>) -> bool {
        if cursor != self.through + 1 {
            self.events.clear();
            self.bytes = 0;
        }
        self.through = cursor;
        let size = std::mem::size_of::<Frame>() + name.capacity() + data.capacity();
        if size > MAX_BYTES {
            *self = Self {
                through: cursor,
                ..Self::default()
            };
            return false;
        }
        while self.events.len() == MAX_EVENTS || self.bytes + size > MAX_BYTES {
            let old = self.events.pop_front().expect("window has bytes to evict");
            self.bytes -= old.bytes.num_permits();
        }
        let Ok(bytes) = budget.clone().try_acquire_many_owned(size as u32) else {
            *self = Self {
                through: cursor,
                ..Self::default()
            };
            return false;
        };
        self.bytes += size;
        self.events.push_back(Arc::new(Frame {
            cursor,
            name,
            data,
            bytes,
        }));
        true
    }

    fn next_after(&self, cursor: u64) -> Option<Option<Arc<Frame>>> {
        let count = self.through.checked_sub(cursor)?;
        let offset = self
            .events
            .len()
            .checked_sub(usize::try_from(count).ok()?)?;
        Some(self.events.get(offset).cloned())
    }
}

type Readers = HashMap<Key, watch::Receiver<Window>>;
pub(crate) static REPLAY: LazyLock<Arc<Replay>> =
    LazyLock::new(|| Arc::new(Replay::new(MAX_REPLICA_BYTES)));

pub(crate) struct Replay {
    readers: Mutex<Readers>,
    owners: Mutex<HashMap<String, usize>>,
    budget: Arc<Semaphore>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SubscribeError {
    Unavailable,
    OwnerLimit,
}

struct TrackedWindow {
    replay: Arc<Replay>,
    key: Key,
    _reservation: OwnedSemaphorePermit,
}

impl Drop for TrackedWindow {
    fn drop(&mut self) {
        self.replay.readers.lock().unwrap().remove(&self.key);
    }
}

struct OwnerSubscription {
    replay: Arc<Replay>,
    owner: String,
}

impl Drop for OwnerSubscription {
    fn drop(&mut self) {
        let mut owners = self.replay.owners.lock().unwrap();
        let count = owners
            .get_mut(&self.owner)
            .expect("subscription holds a slot");
        *count -= 1;
        if *count == 0 {
            owners.remove(&self.owner);
        }
    }
}

impl Replay {
    fn new(max_bytes: usize) -> Self {
        Self {
            readers: Mutex::default(),
            owners: Mutex::default(),
            budget: Arc::new(Semaphore::new(max_bytes)),
        }
    }

    pub(crate) fn retain_stream(
        self: &Arc<Self>,
        key: Key,
        mut source: broadcast::Receiver<Value>,
    ) {
        let Ok(reservation) = self
            .budget
            .clone()
            .try_acquire_many_owned(WINDOW_RESERVATION)
        else {
            return;
        };
        let (publisher, reader) = watch::channel(Window::default());
        {
            let mut readers = self.readers.lock().unwrap();
            let std::collections::hash_map::Entry::Vacant(entry) = readers.entry(key.clone())
            else {
                return;
            };
            entry.insert(reader);
        }
        let tracked = TrackedWindow {
            replay: self.clone(),
            key,
            _reservation: reservation,
        };
        tokio::spawn(async move {
            let budget = &tracked.replay.budget;
            loop {
                let event = match source.recv().await {
                    Ok(event) => event,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                let (Some(cursor), Some(name)) =
                    (event["cursor"].as_u64(), event["event"].as_str())
                else {
                    break;
                };
                let mut retained = false;
                publisher.send_modify(|window| {
                    retained = window.push(cursor, name.to_owned(), event.to_string(), budget);
                });
                if !retained || name == "turn.completed" {
                    break;
                }
            }
            drop(tracked);
        });
    }

    fn acquire(self: &Arc<Self>, owner: &str) -> Result<OwnerSubscription, SubscribeError> {
        let mut owners = self.owners.lock().unwrap();
        let count = owners.entry(owner.to_owned()).or_default();
        if *count >= MAX_SUBSCRIPTIONS_PER_OWNER {
            return Err(SubscribeError::OwnerLimit);
        }
        *count += 1;
        Ok(OwnerSubscription {
            replay: self.clone(),
            owner: owner.to_owned(),
        })
    }

    pub(crate) fn subscribe(
        self: &Arc<Self>,
        key: &Key,
        mut cursor: u64,
    ) -> Result<impl futures::Stream<Item = Arc<Frame>> + use<>, SubscribeError> {
        let slot = self.acquire(&key.owner)?;
        let mut reader = self
            .readers
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or(SubscribeError::Unavailable)?;
        reader
            .borrow()
            .next_after(cursor)
            .ok_or(SubscribeError::Unavailable)?;
        Ok(async_stream::stream! {
            let _slot = slot;
            loop {
                let next = reader.borrow_and_update().next_after(cursor);
                match next {
                    Some(Some(event)) => {
                        cursor = event.cursor;
                        let terminal = event.name == "turn.completed";
                        yield event;
                        if terminal {
                            break;
                        }
                    }
                    Some(None) if reader.changed().await.is_ok() => {}
                    _ => break,
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use serde_json::json;

    fn key(owner: &str) -> Key {
        Key {
            owner: owner.into(),
            conversation: "thread".into(),
            turn: "turn".into(),
        }
    }

    #[tokio::test]
    async fn replays_then_delivers_events_produced_during_catch_up() {
        let replay = Arc::new(Replay::new(MAX_REPLICA_BYTES));
        let key = key("owner");
        let (tx, rx) = broadcast::channel(256);
        replay.retain_stream(key.clone(), rx);
        for cursor in 1..=120 {
            tx.send(json!({"event":"block.delta","cursor":cursor}))
                .unwrap();
        }
        tokio::task::yield_now().await;
        let stream = replay.subscribe(&key, 100).unwrap();
        futures::pin_mut!(stream);
        assert_eq!(stream.next().await.unwrap().cursor, 101);
        tx.send(json!({"event":"block.delta","cursor":121}))
            .unwrap();
        tx.send(json!({"event":"turn.completed","cursor":122}))
            .unwrap();
        for cursor in 102..=122 {
            assert_eq!(stream.next().await.unwrap().cursor, cursor);
        }
        assert!(stream.next().await.is_none());
        assert!(matches!(
            replay.subscribe(&key, 122),
            Err(SubscribeError::Unavailable)
        ));
        assert!(replay.owners.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn owner_cap_releases_slots_on_drop_and_unavailable_replay() {
        let replay = Arc::new(Replay::new(MAX_REPLICA_BYTES));
        let (_tx, rx) = broadcast::channel(1);
        let (_other_tx, other_rx) = broadcast::channel(1);
        replay.retain_stream(key("owner"), rx);
        replay.retain_stream(key("other"), other_rx);
        let mut subscriptions: Vec<_> = (0..MAX_SUBSCRIPTIONS_PER_OWNER)
            .map(|_| replay.subscribe(&key("owner"), 0).unwrap())
            .collect();
        assert!(matches!(
            replay.subscribe(&key("owner"), 0),
            Err(SubscribeError::OwnerLimit)
        ));
        assert!(replay.subscribe(&key("other"), 0).is_ok());
        subscriptions.pop();
        assert!(matches!(
            replay.subscribe(&key("owner"), 1),
            Err(SubscribeError::Unavailable)
        ));
        subscriptions.push(replay.subscribe(&key("owner"), 0).unwrap());
        drop(subscriptions);
        assert!(replay.owners.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn replica_budget_is_shared_and_releases_on_exhaustion_and_close() {
        let event = json!({"event": "block.delta", "cursor": 1, "text": "x".repeat(400)});
        let frame_bytes =
            std::mem::size_of::<Frame>() + "block.delta".len() + event.to_string().capacity();
        let budget = 2 * WINDOW_RESERVATION as usize + frame_bytes;
        let replay = Arc::new(Replay::new(budget));
        let (tx, rx) = broadcast::channel(2);
        let (other_tx, other_rx) = broadcast::channel(2);
        let (_overflow_tx, overflow_rx) = broadcast::channel(2);
        replay.retain_stream(key("owner"), rx);
        replay.retain_stream(key("other"), other_rx);
        replay.retain_stream(key("overflow"), overflow_rx);
        assert!(matches!(
            replay.subscribe(&key("overflow"), 0),
            Err(SubscribeError::Unavailable)
        ));

        tx.send(event.clone()).unwrap();
        tokio::task::yield_now().await;
        assert!(replay.subscribe(&key("owner"), 0).is_ok());
        assert_eq!(replay.budget.available_permits(), 0);
        let mut subscriber = Box::pin(replay.subscribe(&key("other"), 0).unwrap());
        other_tx.send(event).unwrap();
        assert!(subscriber.next().await.is_none());
        assert!(matches!(
            replay.subscribe(&key("other"), 0),
            Err(SubscribeError::Unavailable)
        ));
        assert!(replay.owners.lock().unwrap().is_empty());
        drop(tx);
        tokio::task::yield_now().await;
        assert_eq!(replay.budget.available_permits(), budget);
    }

    #[test]
    fn refuses_expired_future_and_discontinuous_offsets() {
        let mut window = Window::default();
        let budget = Arc::new(Semaphore::new(MAX_REPLICA_BYTES));
        let frame = |window: &mut Window, cursor, size| {
            window.push(cursor, "block.delta".into(), "x".repeat(size), &budget)
        };
        for cursor in 1..=513 {
            assert!(frame(&mut window, cursor, 1));
        }
        assert!(window.next_after(0).is_none());
        assert_eq!(window.next_after(1).flatten().unwrap().cursor, 2);
        assert!(window.next_after(514).is_none());
        assert!(!frame(&mut window, 514, MAX_BYTES + 1));
        assert!(frame(&mut window, 520, 1));
        assert!(window.next_after(514).is_none());
        assert_eq!(window.next_after(519).flatten().unwrap().cursor, 520);
    }
}

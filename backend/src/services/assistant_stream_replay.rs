use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, LazyLock, Mutex},
};

use serde_json::Value;
use tokio::sync::{broadcast, watch};

const MAX_EVENTS: usize = 512;
const MAX_BYTES: usize = 512 * 1024;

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
}

#[derive(Default)]
struct Window {
    events: VecDeque<Arc<Frame>>,
    bytes: usize,
    through: u64,
}

impl Window {
    fn push(&mut self, frame: Frame) {
        if frame.cursor != self.through + 1 {
            self.events.clear();
            self.bytes = 0;
        }
        self.through = frame.cursor;
        self.bytes += frame.data.len();
        self.events.push_back(Arc::new(frame));
        while self.events.len() > MAX_EVENTS || self.bytes > MAX_BYTES {
            if let Some(old) = self.events.pop_front() {
                self.bytes -= old.data.len();
            }
        }
    }

    fn after(&self, cursor: u64) -> Option<Vec<Arc<Frame>>> {
        let count = self.through.checked_sub(cursor)?;
        let offset = self
            .events
            .len()
            .checked_sub(usize::try_from(count).ok()?)?;
        Some(self.events.range(offset..).cloned().collect())
    }
}

type Readers = HashMap<Key, watch::Receiver<Window>>;
static READERS: LazyLock<Mutex<Readers>> = LazyLock::new(Mutex::default);

pub(crate) fn track(key: Key, mut source: broadcast::Receiver<Value>) {
    let (publisher, reader) = watch::channel(Window::default());
    READERS.lock().unwrap().insert(key.clone(), reader);
    tokio::spawn(async move {
        loop {
            let event = match source.recv().await {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            };
            let (Some(cursor), Some(name)) = (event["cursor"].as_u64(), event["event"].as_str())
            else {
                break;
            };
            let frame = Frame {
                cursor,
                name: name.to_owned(),
                data: event.to_string(),
            };
            publisher.send_modify(|window| window.push(frame));
            if name == "turn.completed" {
                break;
            }
        }
        READERS.lock().unwrap().remove(&key);
    });
}

pub(crate) fn subscribe(
    key: &Key,
    mut cursor: u64,
) -> Option<impl futures::Stream<Item = Arc<Frame>> + use<>> {
    let mut reader = READERS.lock().unwrap().get(key)?.clone();
    let mut batch = reader.borrow_and_update().after(cursor)?;
    Some(async_stream::stream! {
        loop {
            for event in batch {
                cursor = event.cursor;
                yield event;
            }
            if reader.changed().await.is_err() {
                break;
            }
            let Some(next) = reader.borrow_and_update().after(cursor) else {
                break;
            };
            batch = next;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use serde_json::json;

    #[tokio::test]
    async fn replays_then_delivers_events_produced_during_catch_up() {
        let key = Key {
            owner: "owner".into(),
            conversation: "thread".into(),
            turn: "turn".into(),
        };
        let (tx, rx) = broadcast::channel(256);
        track(key.clone(), rx);
        for cursor in 1..=120 {
            tx.send(json!({"event":"block.delta","cursor":cursor}))
                .unwrap();
        }
        tokio::task::yield_now().await;
        let stream = subscribe(&key, 100).unwrap();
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
        assert!(subscribe(&key, 122).is_none());
    }

    #[test]
    fn refuses_expired_future_and_discontinuous_offsets() {
        let mut window = Window::default();
        let frame = |cursor, size| Frame {
            cursor,
            name: "block.delta".into(),
            data: "x".repeat(size),
        };
        for cursor in 1..=513 {
            window.push(frame(cursor, 1));
        }
        assert!(window.after(0).is_none());
        assert_eq!(window.after(1).unwrap().len(), 512);
        assert!(window.after(514).is_none());
        window.push(frame(514, MAX_BYTES + 1));
        assert!(window.after(513).is_none());
        window.push(frame(520, 1));
        assert!(window.after(514).is_none());
        assert_eq!(window.after(519).unwrap().len(), 1);
    }
}

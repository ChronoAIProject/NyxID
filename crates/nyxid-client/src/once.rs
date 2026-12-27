use std::{
    collections::HashMap,
    future::Future,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

/// Remembers which identity tokens were used, so that a copied one cannot be used again.
///
/// With more than one replica, all of them must share the store. In Valkey or Redis it is one command:
///
/// ```text
/// SET <prefix>:<id> 1 NX EXAT <until>
/// ```
///
/// In MongoDB, insert a document whose `_id` is the id, with a TTL index on `until`. A duplicate key
/// means that it was used before.
pub trait SeenOnce: Sync {
    /// Returns true the first time that it is asked for this id, and false every time after, at least
    /// until `until`, in seconds since 1970. It must decide that in one step. `id` is 64 characters
    /// from 0 to f.
    fn claim(
        &self,
        id: &str,
        until: i64,
    ) -> impl Future<Output = Result<bool, StoreUnavailable>> + Send;
}

/// The store did not answer, so nobody knows whether the token was used. The request gets
/// [`Error::Store`](crate::Error::Store).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the store of used identity tokens does not answer")]
pub struct StoreUnavailable;

/// For a server with one replica. Another replica knows nothing of it, and a restart forgets it.
#[derive(Debug, Default)]
pub struct InMemory(Mutex<HashMap<String, i64>>);

/// More than a minute's worth of any load that one process takes.
const MOST: usize = 200_000;

impl SeenOnce for InMemory {
    async fn claim(&self, id: &str, until: i64) -> Result<bool, StoreUnavailable> {
        let mut seen = self.0.lock().map_err(|_| StoreUnavailable)?;
        if seen.len() >= MOST {
            let now = now();
            seen.retain(|_, until| *until > now);
            if seen.len() >= MOST {
                return Err(StoreUnavailable);
            }
        }
        Ok(seen.insert(id.to_owned(), until).is_none())
    }
}

pub(crate) fn now() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
}

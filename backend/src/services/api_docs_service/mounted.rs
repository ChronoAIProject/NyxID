//! MCP-only retry suppression. Documentation reads and manual discovery can
//! still retry immediately. Keep failures separate from the document cache so
//! a burst of bad mounts cannot evict successful specs.
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex};
use tokio::time::Instant;

use super::{AppError, AppResult, FetchedSpec, MAX_SPEC_CACHE_ENTRIES, SPEC_CACHE_TTL};

// A waiter re-enters the ordinary hardened fetch path after a successful
// refresh. The document cache owns all positive data and its expiration.
type Gate = Arc<tokio::sync::Mutex<Option<Instant>>>;
static FETCHES: LazyLock<Mutex<HashMap<String, Gate>>> = LazyLock::new(Mutex::default);

fn gate(key: String) -> Gate {
    let mut gates = FETCHES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(gate) = gates.get(&key) {
        return gate.clone();
    }
    if gates.len() >= MAX_SPEC_CACHE_ENTRIES {
        // Prefer idle successes, then the earliest retry. Never split a
        // refresh in progress. At saturation an extra URL goes uncached.
        let oldest = gates
            .iter()
            .filter(|(_, gate)| Arc::strong_count(gate) == 1)
            .filter_map(|(key, gate)| Some((key, *gate.try_lock().ok()?)))
            .min_by_key(|(_, retry)| *retry)
            .map(|(key, _)| key.clone());
        let Some(oldest) = oldest else {
            return Gate::default();
        };
        gates.remove(&oldest);
    }
    gates.entry(key).or_default().clone()
}

pub(super) async fn fetch(
    url: url::Url,
    client: reqwest::Client,
    key: &str,
) -> AppResult<FetchedSpec> {
    let gate = gate(key.to_owned());
    let mut retry_at = gate.lock().await;
    if let Some(spec) = super::get_cached_spec(key) {
        return Ok(spec);
    }
    if retry_at.is_some_and(|deadline| Instant::now() < deadline) {
        return Err(AppError::BadRequest("Spec fetch retry pending".into()));
    }
    let result = super::load_remote_spec(url, client, key).await;
    *retry_at = result.is_err().then(|| Instant::now() + SPEC_CACHE_TTL);
    result
}

#[cfg(test)]
pub(super) fn clear() {
    FETCHES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

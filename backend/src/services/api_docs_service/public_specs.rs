use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::time::Instant;
use url::Url;

use super::{FetchedSpec, MAX_SPEC_CACHE_ENTRIES, read_spec_response, request_spec};
use crate::errors::{AppError, AppResult};
use crate::services::{openapi_parser, url_validation};

const REFRESH_INTERVAL: Duration = Duration::from_secs(10 * 60);
const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

struct Entry {
    spec: FetchedSpec,
    loaded_at: Instant,
    refresh_at: Instant,
}

type Slot = Arc<tokio::sync::Mutex<Option<Entry>>>;

pub(super) struct PublicSpecCache {
    origins: Vec<url::Origin>,
    entries: Mutex<HashMap<Url, (Instant, Slot)>>,
}

impl PublicSpecCache {
    pub(super) fn new(config: &crate::config::AppConfig) -> Self {
        Self {
            origins: config
                .accepted_base_urls()
                .filter_map(|base| Url::parse(base).ok())
                .map(|base| base.origin())
                .collect(),
            entries: Mutex::default(),
        }
    }

    pub(super) fn matches(&self, url: &Url) -> bool {
        url.path()
            .strip_prefix("/public/s/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(slug, _)| !slug.is_empty())
            && self.origins.contains(&url.origin())
    }

    // Hold the index lock only while finding a slot. Unrelated URLs can
    // refresh in parallel, and a burst for one URL shares its refresh.
    fn slot(&self, url: &Url) -> Slot {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((used, slot)) = entries.get_mut(url) {
            *used = Instant::now();
            return slot.clone();
        }
        if entries.len() >= MAX_SPEC_CACHE_ENTRIES {
            let oldest_idle = entries
                .iter()
                .filter(|(_, (_, slot))| Arc::strong_count(slot) == 1)
                .min_by_key(|(_, (used, _))| *used)
                .map(|(key, _)| key.clone());
            let Some(key) = oldest_idle else {
                // Every slot is in use. Fetch without retaining another entry.
                return Slot::default();
            };
            entries.remove(&key);
        }
        let slot = Slot::default();
        entries.insert(url.clone(), (Instant::now(), slot.clone()));
        slot
    }

    pub(super) async fn fetch(&self, url: Url, client: reqwest::Client) -> AppResult<FetchedSpec> {
        let slot = self.slot(&url);
        let mut cached = slot.lock().await;
        if let Some(entry) = cached.as_ref()
            && Instant::now() < entry.refresh_at
        {
            return Ok(entry.spec.clone());
        }

        let log_url = url_validation::url_host_for_logs(url.as_str());
        let response = request_spec(url, client, &log_url).await;
        if let Ok(response) = &response {
            let status = response.status();
            // A missing or disabled public rule returns 404. A definitive
            // refusal invalidates the copy even within its stale window.
            if !status.is_success()
                && !status.is_server_error()
                && status != reqwest::StatusCode::TOO_MANY_REQUESTS
            {
                *cached = None;
            }
        }

        let refreshed = async {
            let spec = read_spec_response(response?, &log_url).await?;
            // A 200 error document or a broken OpenAPI contract must not
            // displace a working mount. Never grant hosted overlay privileges.
            if openapi_parser::parse_openapi_spec_value(&spec.value)?.is_empty() {
                return Err(AppError::BadRequest("Spec contained no operations".into()));
            }
            Ok(spec)
        }
        .await;
        let now = Instant::now();
        match refreshed {
            Ok(spec) => {
                *cached = Some(Entry {
                    spec: spec.clone(),
                    loaded_at: now,
                    refresh_at: now + REFRESH_INTERVAL,
                });
                Ok(spec)
            }
            Err(error) => {
                if let Some(entry) = cached.as_mut()
                    && now < entry.loaded_at + MAX_AGE
                {
                    entry.refresh_at = (now + REFRESH_INTERVAL).min(entry.loaded_at + MAX_AGE);
                    tracing::warn!(url = %log_url, "Public spec refresh failed; serving stale copy");
                    return Ok(entry.spec.clone());
                }
                *cached = None;
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests;

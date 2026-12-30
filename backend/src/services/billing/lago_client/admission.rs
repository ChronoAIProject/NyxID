//! Conditional GETs only for reservation admission. A previous response
//! cannot authorize a later request without a fresh provider confirmation.
use super::*;
use reqwest::header::{CACHE_CONTROL, ETAG, HeaderValue, IF_NONE_MATCH};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::OnceCell;

const MAX_KEYS: usize = 256;
const MAX_AGE: Duration = Duration::from_secs(30);

type Flight = OnceCell<Result<Vec<Entitlement>, LagoError>>;
type Key = (String, String);

#[derive(Default)]
pub(super) struct Admissions(Mutex<HashMap<Key, Slot>>);

#[derive(Default)]
struct Slot {
    flight: Weak<Flight>,
    cached: Option<Cached>,
}

#[derive(Clone)]
struct Cached {
    at: Instant,
    tag: HeaderValue,
    items: Vec<Entitlement>,
}

impl LagoClient {
    pub(super) async fn admission_read(
        &self,
        owner: &str,
        subscription: &str,
    ) -> AppResult<Vec<Entitlement>> {
        let key = (owner.to_owned(), subscription.to_owned());
        let flight = {
            let mut slots = self.admissions.0.lock().unwrap();
            if slots.len() >= MAX_KEYS && !slots.contains_key(&key) {
                slots.retain(|_, slot| {
                    slot.flight.strong_count() > 0
                        || slot
                            .cached
                            .as_ref()
                            .is_some_and(|c| c.at.elapsed() < MAX_AGE)
                });
                if slots.len() >= MAX_KEYS
                    && let Some(id) = slots
                        .iter()
                        .find(|(_, s)| s.flight.strong_count() == 0)
                        .map(|(k, _)| k.clone())
                {
                    slots.remove(&id);
                }
            }
            if slots.len() >= MAX_KEYS && !slots.contains_key(&key) {
                None
            } else {
                let slot = slots.entry(key.clone()).or_default();
                Some(slot.flight.upgrade().unwrap_or_else(|| {
                    let flight = Arc::new(OnceCell::new());
                    slot.flight = Arc::downgrade(&flight);
                    flight
                }))
            }
        };
        let Some(flight) = flight else {
            return self.entitlements(subscription).await;
        };
        flight
            .get_or_init(|| async {
                // Only the fetcher consumes the old value. Cancellation drops it
                // and a waiting caller can retry without a validator.
                let prior = self
                    .admissions
                    .0
                    .lock()
                    .unwrap()
                    .get_mut(&key)
                    .and_then(|s| s.cached.take())
                    .filter(|c| c.at.elapsed() < MAX_AGE);
                let result = self.conditional_entitlements(subscription, prior).await;
                let mut slots = self.admissions.0.lock().unwrap();
                slots.remove(&key);
                result.map(|(items, cached)| {
                    if let Some(cached) = cached {
                        slots.insert(
                            key,
                            Slot {
                                cached: Some(cached),
                                ..Default::default()
                            },
                        );
                    }
                    items
                })
            })
            .await
            .clone()
            .map_err(lago_error_to_app)
    }

    async fn conditional_entitlements(
        &self,
        subscription: &str,
        prior: Option<Cached>,
    ) -> Result<(Vec<Entitlement>, Option<Cached>), LagoError> {
        let path = format!(
            "subscriptions/{}/entitlements",
            urlencoding::encode(subscription)
        );
        let mut request = self.request(reqwest::Method::GET, &path);
        if let Some(cached) = &prior {
            request = request.header(IF_NONE_MATCH, cached.tag.clone());
        }
        let response = request.send().await.map_err(LagoError::from_reqwest)?;
        let status = response.status();
        let tag = response.headers().get(ETAG).cloned();
        let store = !response.headers().get_all(CACHE_CONTROL).iter().any(|h| {
            h.to_str()
                .map_or(true, |s| s.to_ascii_lowercase().contains("no-store"))
        });
        if status == StatusCode::NOT_MODIFIED {
            if let Some(cached) = prior
                && tag.as_ref() == Some(&cached.tag)
            {
                return Ok((cached.items.clone(), store.then_some(cached)));
            }
            return Err(LagoError::from_response(status, Value::Null, String::new()));
        }
        let text = response.text().await.unwrap_or_default();
        let value = parse_lago_json(&text).unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(LagoError::from_response(status, value, text));
        }
        let items = parse_entitlements(&value);
        let cached = tag
            .filter(|t| valid_tag(t) && store && !items.is_empty() && text.len() <= 16 * 1024)
            .map(|tag| Cached {
                tag,
                at: Instant::now(),
                items: items.clone(),
            });
        Ok((items, cached))
    }
}

fn valid_tag(tag: &HeaderValue) -> bool {
    let Ok(text) = tag.to_str() else { return false };
    let value = text.strip_prefix("W/").unwrap_or(text);
    value.len() <= 256
        && value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .is_some_and(|s| !s.contains('"'))
}

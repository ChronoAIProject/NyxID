//! Shared owner-scoped model metadata. Discovery owns refresh; image turns can
//! read the same entry even when their transport has no account-level loader.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex, OnceCell};

#[derive(Clone)]
pub(crate) struct ModelInfo {
    pub id: String,
    pub label: String,
    pub available: bool,
    pub inference_credential: Option<InferenceCredential>,
    pub description: Option<String>,
    pub input_modalities: Option<Vec<String>>,
    pub reasoning: Option<Reasoning>,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
pub(crate) struct Reasoning {
    pub default_reasoning_effort: String,
    pub supported_reasoning_efforts: Vec<String>,
}

impl Reasoning {
    fn parse(row: &serde_json::Value) -> Option<Self> {
        let parsed = <Self as serde::Deserialize>::deserialize(row).ok()?;
        let efforts = &parsed.supported_reasoning_efforts;
        let mut seen = std::collections::HashSet::new();
        (efforts.contains(&parsed.default_reasoning_effort)
            && efforts.iter().all(|value| {
                !value.trim().is_empty()
                    && !value.chars().any(char::is_control)
                    && seen.insert(value)
            }))
        .then_some(parsed)
    }
}

pub(crate) fn supported<'a>(models: &[ModelInfo], model: &str, effort: &'a str) -> Option<&'a str> {
    if !super::assistant_nyxagent::valid_legacy_model(model) {
        return None;
    }
    models
        .iter()
        .find(|row| row.id == model && row.available)?
        .reasoning
        .as_ref()?
        .supported_reasoning_efforts
        .iter()
        .any(|value| value == effort)
        .then_some(effort)
}

#[derive(Default)]
pub(crate) struct ReasoningPatch {
    pub models: Vec<ModelInfo>,
    pub effort: Option<Option<String>>,
}

impl ReasoningPatch {
    /// PATCH omission preserves an existing setting unless the profile changes.
    pub fn selection<'a>(
        &'a self,
        model: &str,
        changed: bool,
        current: Option<&'a str>,
    ) -> crate::errors::AppResult<Option<&'a str>> {
        match &self.effort {
            Some(Some(effort)) => supported(&self.models, model, effort)
                .map(Some)
                .ok_or(crate::errors::AppError::AssistantModelUnavailable),
            Some(None) => Ok(None),
            None if changed => Ok(current.and_then(|value| supported(&self.models, model, value))),
            None => Ok(current),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum InferenceCredential {
    Thread,
    Platform,
}

type ModelCache = HashMap<String, (Instant, Option<Vec<ModelInfo>>)>;
pub(crate) static MODELS: LazyLock<Mutex<ModelCache>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Only overlapping readers own the cell. Cancellation releases initialization
/// to the next waiter. No credentials or futures are stored in the registry.
pub(super) struct Refreshes<K, V>(std::sync::Mutex<HashMap<K, Weak<OnceCell<V>>>>);

impl<K: Eq + std::hash::Hash, V> Refreshes<K, V> {
    pub(super) fn new() -> Self {
        Self(std::sync::Mutex::new(HashMap::new()))
    }

    pub(super) fn join(&self, key: K) -> Arc<OnceCell<V>> {
        let mut active = self.0.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(cell) = active.get(&key).and_then(Weak::upgrade) {
            return cell;
        }
        active.retain(|_, cell| cell.strong_count() != 0);
        let cell = Arc::new(OnceCell::new());
        // At capacity an unrelated miss can still proceed independently.
        if active.len() < 64 {
            active.insert(key, Arc::downgrade(&cell));
        }
        cell
    }
}

static REFRESHES: LazyLock<Refreshes<String, Option<Vec<ModelInfo>>>> =
    LazyLock::new(Refreshes::new);

async fn cached_models(key: &str) -> Option<Option<Vec<ModelInfo>>> {
    MODELS
        .lock()
        .await
        .get(key)
        .filter(|(at, _)| at.elapsed() < Duration::from_secs(60))
        .map(|(_, rows)| rows.clone())
}

pub(crate) async fn load(
    db: &mongodb::Database,
    owner: &str,
    fetch: impl Future<Output = crate::errors::AppResult<axum::response::Response>>,
) -> Option<Vec<ModelInfo>> {
    let key = format!("{}:{owner}", db.name());
    if let Some(rows) = cached_models(&key).await {
        return rows;
    }
    let cell = REFRESHES.join(key.clone());
    let read = cell.get_or_init(|| async {
        if let Some(rows) = cached_models(&key).await {
            return rows;
        }
        refresh(key, fetch).await
    });
    // Bound contention and a possible retry after leader cancellation.
    tokio::time::timeout(Duration::from_secs(20), read)
        .await
        .ok()?
        .clone()
}

async fn refresh(
    key: String,
    fetch: impl Future<Output = crate::errors::AppResult<axum::response::Response>>,
) -> Option<Vec<ModelInfo>> {
    let rows = async {
        let response = tokio::time::timeout(Duration::from_secs(10), fetch)
            .await
            .ok()?
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let bytes = tokio::time::timeout(
            Duration::from_secs(10),
            axum::body::to_bytes(response.into_body(), 65536),
        )
        .await
        .ok()?
        .ok()?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
        let rows: Vec<_> = value["data"]
            .as_array()?
            .iter()
            .filter_map(ModelInfo::parse)
            .take(50)
            .collect();
        (!rows.is_empty()).then_some(rows)
    }
    .await;
    let mut cache = MODELS.lock().await;
    if cache.len() >= 64 {
        cache.retain(|_, (time, _)| time.elapsed() < Duration::from_secs(60));
        if cache.len() >= 64
            && let Some(oldest) = cache
                .iter()
                .min_by_key(|(_, (time, _))| *time)
                .map(|(key, _)| key.clone())
        {
            cache.remove(&oldest);
        }
    }
    cache.insert(key, (Instant::now(), rows.clone()));
    rows
}

/// Outer None is a cache miss; inner None is cached unknown/failed discovery.
pub(super) async fn image_input(
    db: &mongodb::Database,
    owner: &str,
    model: &str,
) -> Option<Option<bool>> {
    let key = format!("{}:{owner}", db.name());
    let cache = MODELS.lock().await;
    let (_, models) = cache
        .get(&key)
        .filter(|(at, _)| at.elapsed() < Duration::from_secs(60))?;
    Some(
        models
            .as_ref()
            .and_then(|models| models.iter().find(|row| row.id == model))
            .and_then(|row| row.input_modalities.as_ref())
            .map(|modalities| modalities.iter().any(|value| value == "image")),
    )
}

/// Keep upstream display metadata; the routing alias is not a model name.
impl ModelInfo {
    pub(crate) fn parse(row: &serde_json::Value) -> Option<Self> {
        let id = row["id"]
            .as_str()
            .filter(|id| super::assistant_nyxagent::valid_legacy_model(id))?;
        let label = ["display_name", "label", "name"]
            .into_iter()
            .filter_map(|key| row[key].as_str())
            .map(str::trim)
            .find(|name| !name.is_empty());
        Some(Self {
            id: id.into(),
            label: label
                .unwrap_or_else(|| {
                    if id == super::assistant_nyxagent::DEFAULT_MODEL {
                        "Default model"
                    } else {
                        id.trim_start_matches("nyxagent/")
                    }
                })
                .into(),
            available: row["available"].as_bool() != Some(false),
            inference_credential: match row["inference_credential"].as_str() {
                Some("thread") => Some(InferenceCredential::Thread),
                Some("platform") => Some(InferenceCredential::Platform),
                _ => None,
            },
            description: row["description"].as_str().map(str::to_owned),
            input_modalities: input_modalities(row),
            reasoning: Reasoning::parse(row),
        })
    }
}

// Malformed optional metadata is unknown, never proof that images are unsupported.
fn input_modalities(row: &serde_json::Value) -> Option<Vec<String>> {
    let values = row["input_modalities"]
        .as_array()
        .filter(|values| values.len() <= 16)?;
    values
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|value| {
                    !value.is_empty()
                        && value.len() <= 32
                        && value
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                })
                .map(str::to_owned)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reasoning_requires_live_support_and_excludes_platform_models() {
        let profile = ModelInfo::parse(&json!({"id":"nyxagent/chat","default_reasoning_effort":"low","supported_reasoning_efforts":["low"]})).unwrap();
        let mut patch = ReasoningPatch {
            models: vec![profile],
            effort: Some(Some("low".into())),
        };
        assert_eq!(
            patch.selection("nyxagent/chat", false, None).unwrap(),
            Some("low")
        );
        for platform in ["nyxid/public", "nyxid/own-key"] {
            patch.models[0].id = platform.into();
            assert!(patch.selection(platform, true, None).is_err());
        }
        patch.models.clear();
        assert!(patch.selection("nyxagent/chat", false, None).is_err());
    }
}

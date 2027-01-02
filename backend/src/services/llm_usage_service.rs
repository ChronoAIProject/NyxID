use std::collections::HashSet;

use serde::Serialize;

use crate::services::audit_service;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageAggregationMode {
    Snapshot,
    Delta,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
pub struct ReportedLlmUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    /// Cache-read tokens (OpenAI `prompt_tokens_details.cached_tokens`,
    /// Anthropic `cache_read_input_tokens`).
    pub cached_tokens: u64,
    /// Cache-write tokens (Anthropic `cache_creation_input_tokens`).
    pub cache_creation_tokens: u64,
    /// Audio subsets of prompt/completion (OpenAI/xAI realtime and audio chat).
    pub audio_input_tokens: u64,
    pub audio_output_tokens: u64,
    /// Image subsets of prompt/completion; not additional tokens.
    pub image_input_tokens: u64,
    pub image_output_tokens: u64,
    pub reported_cost: Option<f64>,
    pub cached_tokens_included_in_prompt: bool,
    pub images: u64,
    pub completed_image_index: Option<u64>,
    /// Provider-reported model identifier; not a usage measure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl ReportedLlmUsage {
    pub fn is_empty(&self) -> bool {
        self.prompt_tokens == 0
            && self.completion_tokens == 0
            && self.total_tokens == 0
            && self.cached_tokens == 0
            && self.cache_creation_tokens == 0
            && self.audio_input_tokens == 0
            && self.audio_output_tokens == 0
            && self.image_input_tokens == 0
            && self.image_output_tokens == 0
            && self.reported_cost.is_none()
            && self.images == 0
    }

    pub fn apply_to(
        &self,
        mut usage: crate::models::service_billing::PlatformUsage,
    ) -> crate::models::service_billing::PlatformUsage {
        let clamp = |value: u64| value.min(i64::MAX as u64) as i64;
        usage.input_tokens = clamp(if self.cached_tokens_included_in_prompt {
            self.prompt_tokens
                .saturating_sub(self.cached_tokens)
                .saturating_sub(self.cache_creation_tokens)
        } else {
            self.prompt_tokens
        });
        usage.output_tokens = clamp(self.completion_tokens);
        usage.cache_read_tokens = clamp(self.cached_tokens);
        usage.cache_write_tokens = clamp(self.cache_creation_tokens);
        usage.images = clamp(self.images);
        usage
            .with_token_breakdown(Some(self.token_breakdown()))
            .with_audio_tokens(Some(crate::models::service_billing::AudioTokens {
                input_tokens: clamp(self.audio_input_tokens),
                output_tokens: clamp(self.audio_output_tokens),
            }))
            .with_image_tokens(Some(crate::models::service_billing::ImageTokens {
                input_tokens: clamp(self.image_input_tokens),
                output_tokens: clamp(self.image_output_tokens),
            }))
            .with_reported_model(self.model.clone())
    }

    /// Per-class breakdown for the usage meter row, following each
    /// provider's own accounting (see `TokenBreakdown`).
    pub fn token_breakdown(&self) -> crate::models::service_billing::TokenBreakdown {
        fn clamp(value: u64) -> i64 {
            value.min(i64::MAX as u64) as i64
        }
        crate::models::service_billing::TokenBreakdown {
            prompt_tokens: clamp(self.prompt_tokens),
            completion_tokens: clamp(self.completion_tokens),
            cached_tokens: clamp(self.cached_tokens),
            cache_creation_tokens: clamp(self.cache_creation_tokens),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReportedLlmUsageAccumulator {
    prompt_tokens: u64,
    completion_tokens: u64,
    total_tokens: u64,
    cached_tokens: u64,
    cache_creation_tokens: u64,
    audio_input_tokens: u64,
    audio_output_tokens: u64,
    image_input_tokens: u64,
    image_output_tokens: u64,
    reported_cost: Option<f64>,
    cached_tokens_included_in_prompt: bool,
    images: u64,
    seen_image_indexes: HashSet<u64>,
    model: Option<String>,
}

const MAX_REALTIME_RESPONSE_ID_LEN: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub struct RealtimeResponseDone {
    pub response_id: String,
    pub usage: Option<ReportedLlmUsage>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct RealtimeLlmUsageSummary {
    pub collection_enabled: bool,
    pub reported_usage: Option<ReportedLlmUsage>,
    pub uncovered_bytes: i64,
    pub reported_response_count: usize,
    pub estimated_response_count: usize,
}

impl RealtimeLlmUsageSummary {
    pub fn token_quantity(&self) -> i64 {
        let reported = self
            .reported_usage
            .as_ref()
            .map(|usage| usage.total_tokens.min(i64::MAX as u64) as i64)
            .unwrap_or(0);
        let estimated = if self.uncovered_bytes > 0 {
            estimate_tokens_from_bytes(self.uncovered_bytes)
        } else {
            0
        };

        reported.saturating_add(estimated)
    }
}

#[derive(Debug, Clone)]
pub struct RealtimeLlmUsageCollector {
    enabled: bool,
    seen_response_ids: HashSet<String>,
    reported_usage: ReportedLlmUsageAccumulator,
    segment_bytes: i64,
    segment_has_response_activity: bool,
    uncovered_bytes: i64,
    reported_response_count: usize,
    estimated_response_count: usize,
}

impl RealtimeLlmUsageCollector {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            seen_response_ids: HashSet::new(),
            reported_usage: ReportedLlmUsageAccumulator::default(),
            segment_bytes: 0,
            segment_has_response_activity: false,
            uncovered_bytes: 0,
            reported_response_count: 0,
            estimated_response_count: 0,
        }
    }

    pub fn observe_client_text(&mut self, text: &str) {
        if !self.enabled {
            return;
        }

        self.add_segment_bytes(text.len());
        if serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .is_some_and(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("response.create")
            })
        {
            self.segment_has_response_activity = true;
        }
    }

    pub fn observe_client_binary(&mut self, bytes: usize) {
        if self.enabled {
            self.add_segment_bytes(bytes);
        }
    }

    pub fn observe_downstream_text(&mut self, text: &str) -> bool {
        if !self.enabled {
            return false;
        }

        self.add_segment_bytes(text.len());
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return false;
        };
        let Some(event_type) = value.get("type").and_then(serde_json::Value::as_str) else {
            return false;
        };

        if event_type != "response.done" {
            if event_type.starts_with("response.") {
                self.segment_has_response_activity = true;
            }
            return false;
        }

        let segment_was_active = self.segment_has_response_activity;
        self.segment_has_response_activity = true;
        let Some(done) = extract_realtime_response_done(&value) else {
            return false;
        };
        if !self.seen_response_ids.insert(done.response_id) {
            self.segment_bytes = self
                .segment_bytes
                .saturating_sub(i64::try_from(text.len()).unwrap_or(i64::MAX));
            self.segment_has_response_activity = segment_was_active;
            return false;
        }

        match done.usage {
            Some(usage) if usage.total_tokens > 0 => {
                self.reported_usage.observe_delta(usage);
                self.reported_response_count = self.reported_response_count.saturating_add(1);
            }
            _ => {
                self.uncovered_bytes = self.uncovered_bytes.saturating_add(self.segment_bytes);
                self.estimated_response_count = self.estimated_response_count.saturating_add(1);
            }
        }

        self.segment_bytes = 0;
        self.segment_has_response_activity = false;
        true
    }

    /// Snapshot only completed arrival segments; the unfinished tail is added
    /// by normal close, never guessed by crash recovery.
    pub(crate) fn completed_prefix(&self) -> RealtimeLlmUsageSummary {
        RealtimeLlmUsageSummary {
            collection_enabled: self.enabled,
            reported_usage: self.reported_usage.clone().finalize(),
            uncovered_bytes: self.uncovered_bytes,
            reported_response_count: self.reported_response_count,
            estimated_response_count: self.estimated_response_count,
        }
    }

    pub fn observe_downstream_binary(&mut self, bytes: usize) {
        if self.enabled {
            self.add_segment_bytes(bytes);
        }
    }

    pub fn finalize(mut self) -> RealtimeLlmUsageSummary {
        if self.enabled && self.segment_has_response_activity {
            self.uncovered_bytes = self.uncovered_bytes.saturating_add(self.segment_bytes);
            self.estimated_response_count = self.estimated_response_count.saturating_add(1);
        }

        RealtimeLlmUsageSummary {
            collection_enabled: self.enabled,
            reported_usage: self.reported_usage.finalize(),
            uncovered_bytes: self.uncovered_bytes,
            reported_response_count: self.reported_response_count,
            estimated_response_count: self.estimated_response_count,
        }
    }

    fn add_segment_bytes(&mut self, bytes: usize) {
        self.segment_bytes = self
            .segment_bytes
            .saturating_add(i64::try_from(bytes).unwrap_or(i64::MAX));
    }
}

const FALLBACK_BYTES_PER_TOKEN: i64 = 4;

impl ReportedLlmUsageAccumulator {
    pub fn observe_snapshot(&mut self, usage: ReportedLlmUsage) {
        self.observe_model(&usage);
        self.cached_tokens_included_in_prompt |= usage.cached_tokens_included_in_prompt;
        if let Some(index) = usage.completed_image_index {
            if !self.seen_image_indexes.insert(index) {
                return;
            }
            self.images = self.images.saturating_add(usage.images);
        } else {
            self.images = self.images.max(usage.images);
        }
        self.prompt_tokens = self.prompt_tokens.max(usage.prompt_tokens);
        self.completion_tokens = self.completion_tokens.max(usage.completion_tokens);
        self.total_tokens = self.total_tokens.max(usage.total_tokens);
        self.cached_tokens = self.cached_tokens.max(usage.cached_tokens);
        self.cache_creation_tokens = self.cache_creation_tokens.max(usage.cache_creation_tokens);
        self.audio_input_tokens = self.audio_input_tokens.max(usage.audio_input_tokens);
        self.audio_output_tokens = self.audio_output_tokens.max(usage.audio_output_tokens);
        self.image_input_tokens = self.image_input_tokens.max(usage.image_input_tokens);
        self.image_output_tokens = self.image_output_tokens.max(usage.image_output_tokens);

        if let Some(cost) = usage.reported_cost {
            self.reported_cost = Some(
                self.reported_cost
                    .map(|current| current.max(cost))
                    .unwrap_or(cost),
            );
        }
    }

    pub fn observe_delta(&mut self, usage: ReportedLlmUsage) {
        self.observe_model(&usage);
        self.cached_tokens_included_in_prompt |= usage.cached_tokens_included_in_prompt;
        if let Some(index) = usage.completed_image_index {
            if !self.seen_image_indexes.insert(index) {
                return;
            }
            self.images = self.images.saturating_add(usage.images);
        } else {
            self.images = self.images.max(usage.images);
        }
        self.prompt_tokens = self.prompt_tokens.saturating_add(usage.prompt_tokens);
        self.completion_tokens = self
            .completion_tokens
            .saturating_add(usage.completion_tokens);
        self.total_tokens = self.total_tokens.saturating_add(usage.total_tokens);
        self.cached_tokens = self.cached_tokens.saturating_add(usage.cached_tokens);
        self.cache_creation_tokens = self
            .cache_creation_tokens
            .saturating_add(usage.cache_creation_tokens);
        self.audio_input_tokens = self
            .audio_input_tokens
            .saturating_add(usage.audio_input_tokens);
        self.audio_output_tokens = self
            .audio_output_tokens
            .saturating_add(usage.audio_output_tokens);
        self.image_input_tokens = self
            .image_input_tokens
            .saturating_add(usage.image_input_tokens);
        self.image_output_tokens = self
            .image_output_tokens
            .saturating_add(usage.image_output_tokens);

        if let Some(cost) = usage.reported_cost {
            self.reported_cost = Some(self.reported_cost.unwrap_or(0.0) + cost);
        }
    }

    fn observe_model(&mut self, usage: &ReportedLlmUsage) {
        if self.model.is_none() {
            self.model.clone_from(&usage.model);
        }
    }

    pub fn observe(&mut self, usage: ReportedLlmUsage, mode: UsageAggregationMode) {
        match mode {
            UsageAggregationMode::Snapshot => self.observe_snapshot(usage),
            UsageAggregationMode::Delta => self.observe_delta(usage),
        }
    }

    pub fn finalize(self) -> Option<ReportedLlmUsage> {
        // Native streams may report input and output in separate snapshots.
        // Preserve larger explicit totals (e.g. reasoning tokens), but never
        // lose a class that arrived in a different snapshot.
        let total_tokens = self
            .total_tokens
            .max(self.prompt_tokens.saturating_add(self.completion_tokens));

        let usage = ReportedLlmUsage {
            prompt_tokens: self.prompt_tokens,
            completion_tokens: self.completion_tokens,
            total_tokens,
            cached_tokens: self.cached_tokens,
            cache_creation_tokens: self.cache_creation_tokens,
            audio_input_tokens: self.audio_input_tokens,
            audio_output_tokens: self.audio_output_tokens,
            image_input_tokens: self.image_input_tokens,
            image_output_tokens: self.image_output_tokens,
            reported_cost: self.reported_cost,
            cached_tokens_included_in_prompt: self.cached_tokens_included_in_prompt,
            images: self.images,
            completed_image_index: None,
            model: self.model,
        };

        (!usage.is_empty()).then_some(usage)
    }
}

pub fn estimate_tokens_from_bytes(total_bytes: i64) -> i64 {
    let bytes = total_bytes.max(0);
    let estimated = bytes.saturating_add(FALLBACK_BYTES_PER_TOKEN - 1) / FALLBACK_BYTES_PER_TOKEN;
    estimated.max(1)
}

pub fn token_quantity_or_estimate(usage: Option<&ReportedLlmUsage>, fallback_bytes: i64) -> i64 {
    usage
        .and_then(|usage| {
            (usage.total_tokens > 0).then_some(usage.total_tokens.min(i64::MAX as u64) as i64)
        })
        .unwrap_or_else(|| estimate_tokens_from_bytes(fallback_bytes))
}

pub fn service_supports_stream_options_include_usage(service_slug: &str) -> bool {
    matches!(
        service_slug,
        "llm-openai" | "llm-deepseek" | "llm-xai" | "chrono-llm" | "chrono-llm-public"
    )
}

pub(crate) fn force_stream_usage_bytes(body: bytes::Bytes) -> bytes::Bytes {
    let Ok(mut json) = serde_json::from_slice(&body) else {
        return body;
    };
    if !force_stream_options_include_usage(&mut json) {
        return body;
    }

    // Keep the same JSON encoding for billing and forwarding. Reuse the
    // input allocation when no other request step shares it.
    let capacity = body.len() + br#","stream_options":{"include_usage":true}"#.len();
    let mut output = body.try_into_mut().map(Vec::from).unwrap_or_default();
    output.clear();
    output.reserve_exact(capacity);
    serde_json::to_writer(&mut output, &json).expect("JSON values serialize into a Vec");
    output.into()
}

pub fn force_stream_options_include_usage(body: &mut serde_json::Value) -> bool {
    let Some(object) = body.as_object_mut() else {
        return false;
    };
    if object.get("stream").and_then(|value| value.as_bool()) != Some(true) {
        return false;
    }

    match object.get_mut("stream_options") {
        Some(serde_json::Value::Object(options)) => {
            if options
                .get("include_usage")
                .and_then(|value| value.as_bool())
                == Some(true)
            {
                false
            } else {
                options.insert("include_usage".to_string(), serde_json::Value::Bool(true));
                true
            }
        }
        Some(_) => {
            object.insert(
                "stream_options".to_string(),
                serde_json::json!({ "include_usage": true }),
            );
            true
        }
        None => {
            object.insert(
                "stream_options".to_string(),
                serde_json::json!({ "include_usage": true }),
            );
            true
        }
    }
}

pub(crate) fn identity_encoding_header() -> (String, String) {
    ("accept-encoding".into(), "identity".into())
}

pub(crate) fn warn_http_usage_encoding(service_id: &str, response: &reqwest::Response) {
    warn_usage_encoding(
        service_id,
        response.status().as_u16(),
        response
            .headers()
            .get_all(http::header::CONTENT_ENCODING)
            .iter()
            .map(|value| value.to_str().unwrap_or("<invalid>")),
    );
}

pub(crate) fn warn_node_usage_encoding(
    service_id: &str,
    status: u16,
    headers: &[(String, String)],
) {
    warn_usage_encoding(
        service_id,
        status,
        headers
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case("content-encoding"))
            .map(|(_, value)| value.as_str()),
    );
}

fn warn_usage_encoding<'a>(service_id: &str, status: u16, values: impl Iterator<Item = &'a str>) {
    if let Some(coding) = values
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .find(|coding| !coding.eq_ignore_ascii_case("identity"))
    {
        let content_encoding = if coding.len() <= 64
            && !coding.is_empty()
            && coding.bytes().all(|b| b.is_ascii_graphic())
        {
            coding
        } else {
            "<invalid>"
        };
        tracing::warn!(
            service_id,
            status,
            content_encoding,
            "Encoded response received for usage capture"
        );
    }
}

#[derive(Debug, Clone)]
pub struct UsageAuditContext {
    pub db: mongodb::Database,
    pub user_id: String,
    pub provider_slug: Option<String>,
    pub service_id: Option<String>,
    pub model: Option<String>,
    pub path: String,
    pub api_key_id: Option<String>,
    pub api_key_name: Option<String>,
}

fn number_at(value: &serde_json::Value, pointer: &str) -> Option<f64> {
    value.pointer(pointer).and_then(|raw| match raw {
        serde_json::Value::Number(number) => number.as_f64(),
        serde_json::Value::String(text) => text.parse::<f64>().ok(),
        _ => None,
    })
}

fn token_at(value: &serde_json::Value, pointers: &[&str]) -> Option<u64> {
    pointers.iter().find_map(|pointer| {
        value.pointer(pointer).and_then(|raw| {
            raw.as_u64()
                .or_else(|| raw.as_f64().map(|count| count.max(0.0).trunc() as u64))
                .or_else(|| raw.as_str().and_then(|text| text.parse::<u64>().ok()))
        })
    })
}

pub fn extract_reported_usage(value: &serde_json::Value) -> Option<ReportedLlmUsage> {
    let prompt_tokens = token_at(
        value,
        &[
            "/usageMetadata/promptTokenCount",
            "/prompt_tokens",
            "/usage/prompt_tokens",
            "/usage/input_tokens",
            "/input_tokens",
            "/response/usage/prompt_tokens",
            "/response/usage/input_tokens",
            "/message/usage/prompt_tokens",
            "/message/usage/input_tokens",
        ],
    )
    .unwrap_or(0);

    let completion_tokens = token_at(
        value,
        &[
            "/usageMetadata/candidatesTokenCount",
            "/completion_tokens",
            "/usage/completion_tokens",
            "/usage/output_tokens",
            "/output_tokens",
            "/response/usage/completion_tokens",
            "/response/usage/output_tokens",
            "/message/usage/completion_tokens",
            "/message/usage/output_tokens",
        ],
    )
    .unwrap_or(0);

    let total_tokens = token_at(
        value,
        &[
            "/usageMetadata/totalTokenCount",
            "/total_tokens",
            "/usage/total_tokens",
            "/response/usage/total_tokens",
            "/message/usage/total_tokens",
        ],
    )
    .unwrap_or_else(|| prompt_tokens.saturating_add(completion_tokens));

    let cached_tokens = token_at(
        value,
        &[
            "/usageMetadata/cachedContentTokenCount",
            "/prompt_tokens_details/cached_tokens",
            "/input_tokens_details/cached_tokens",
            "/usage/prompt_tokens_details/cached_tokens",
            "/usage/input_tokens_details/cached_tokens",
            "/input_token_details/cached_tokens",
            "/usage/input_token_details/cached_tokens",
            "/response/usage/input_token_details/cached_tokens",
            "/usage/cache_read_input_tokens",
            "/cache_read_input_tokens",
            "/response/usage/prompt_tokens_details/cached_tokens",
            "/response/usage/input_tokens_details/cached_tokens",
            "/response/usage/cache_read_input_tokens",
            "/message/usage/cache_read_input_tokens",
        ],
    )
    .unwrap_or(0);

    let cache_creation_tokens = token_at(
        value,
        &[
            "/usage/cache_creation_input_tokens",
            "/cache_creation_input_tokens",
            "/response/usage/cache_creation_input_tokens",
            "/message/usage/cache_creation_input_tokens",
        ],
    )
    .unwrap_or(0);

    let audio_input_tokens = token_at(
        value,
        &[
            "/input_token_details/audio_tokens",
            "/usage/input_token_details/audio_tokens",
            "/response/usage/input_token_details/audio_tokens",
            "/prompt_tokens_details/audio_tokens",
            "/usage/prompt_tokens_details/audio_tokens",
            "/response/usage/prompt_tokens_details/audio_tokens",
        ],
    )
    .unwrap_or(0);

    let audio_output_tokens = token_at(
        value,
        &[
            "/output_token_details/audio_tokens",
            "/usage/output_token_details/audio_tokens",
            "/response/usage/output_token_details/audio_tokens",
            "/completion_tokens_details/audio_tokens",
            "/usage/completion_tokens_details/audio_tokens",
            "/response/usage/completion_tokens_details/audio_tokens",
        ],
    )
    .unwrap_or(0);

    let image_input_tokens = token_at(
        value,
        &[
            "/input_tokens_details/image_tokens",
            "/usage/input_tokens_details/image_tokens",
            "/response/usage/input_tokens_details/image_tokens",
            "/input_token_details/image_tokens",
            "/usage/input_token_details/image_tokens",
            "/response/usage/input_token_details/image_tokens",
            "/prompt_tokens_details/image_tokens",
            "/usage/prompt_tokens_details/image_tokens",
            "/response/usage/prompt_tokens_details/image_tokens",
        ],
    )
    .or_else(|| gemini_image_tokens(value, "promptTokensDetails"))
    .unwrap_or(0);

    let image_output_tokens = token_at(
        value,
        &[
            "/output_tokens_details/image_tokens",
            "/usage/output_tokens_details/image_tokens",
            "/response/usage/output_tokens_details/image_tokens",
            "/output_token_details/image_tokens",
            "/usage/output_token_details/image_tokens",
            "/response/usage/output_token_details/image_tokens",
            "/completion_tokens_details/image_tokens",
            "/usage/completion_tokens_details/image_tokens",
            "/response/usage/completion_tokens_details/image_tokens",
        ],
    )
    .or_else(|| gemini_image_tokens(value, "candidatesTokensDetails"))
    .unwrap_or(0);

    let reported_cost = [
        "/usage/reported_cost",
        "/usage/cost_usd",
        "/usage/total_cost_usd",
        "/usage/cost",
        "/usage/total_cost",
        "/response/usage/reported_cost",
        "/response/usage/cost_usd",
        "/response/usage/total_cost_usd",
        "/response/usage/cost",
        "/response/usage/total_cost",
        "/reported_cost",
        "/cost_usd",
        "/total_cost_usd",
        "/cost",
        "/total_cost",
    ]
    .iter()
    .find_map(|pointer| number_at(value, pointer));

    let usage = ReportedLlmUsage {
        prompt_tokens,
        completion_tokens,
        total_tokens,
        cached_tokens,
        cache_creation_tokens,
        audio_input_tokens,
        audio_output_tokens,
        image_input_tokens,
        image_output_tokens,
        reported_cost,
        cached_tokens_included_in_prompt: [
            "/prompt_tokens_details/cached_tokens",
            "/input_tokens_details/cached_tokens",
            "/input_token_details/cached_tokens",
            "/usage/input_token_details/cached_tokens",
            "/response/usage/input_token_details/cached_tokens",
            "/usage/prompt_tokens_details/cached_tokens",
            "/usage/input_tokens_details/cached_tokens",
            "/response/usage/prompt_tokens_details/cached_tokens",
            "/response/usage/input_tokens_details/cached_tokens",
            "/usageMetadata/cachedContentTokenCount",
        ]
        .iter()
        .any(|path| value.pointer(path).is_some()),
        images: 0,
        completed_image_index: None,
        model: reported_model(value),
    };

    (!usage.is_empty()).then_some(usage)
}

const MAX_REPORTED_MODEL_LEN: usize = 128;

/// Provider-reported model identifier (OpenAI/xAI `model`, Responses API
/// `response.model`, Anthropic `message.model`, Gemini `modelVersion`).
/// Anything that is not a plain bounded identifier is ignored, so response
/// content can never be stored as a model name.
fn reported_model(value: &serde_json::Value) -> Option<String> {
    [
        "/model",
        "/response/model",
        "/message/model",
        "/modelVersion",
    ]
    .iter()
    .find_map(|pointer| value.pointer(pointer)?.as_str())
    .filter(|model| valid_model_identifier(model))
    .map(str::to_owned)
}

pub(crate) fn valid_model_identifier(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= MAX_REPORTED_MODEL_LEN
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._:/@+".contains(&b))
}

pub fn is_image_generation_path(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path).trim_end_matches('/');
    ["/images/generations", "/images/edits", "/images/variations"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

fn gemini_image_tokens(value: &serde_json::Value, details: &str) -> Option<u64> {
    let tokens = value.get("usageMetadata")?.get(details)?.as_array()?;
    let mut found = false;
    let total = tokens.iter().fold(0_u64, |sum, entry| {
        if entry.get("modality").and_then(serde_json::Value::as_str) == Some("IMAGE")
            && let Some(count) = entry.get("tokenCount").and_then(serde_json::Value::as_u64)
        {
            found = true;
            sum.saturating_add(count)
        } else {
            sum
        }
    });
    found.then_some(total)
}

pub fn extract_reported_usage_for_path(
    value: &serde_json::Value,
    path: &str,
    successful: bool,
) -> Option<ReportedLlmUsage> {
    let mut usage = extract_reported_usage(value).unwrap_or_default();
    if successful && is_image_generation_path(path) {
        // OpenAI Images output_tokens describes generated images, while
        // input_tokens may contain both text and image input.
        usage.image_output_tokens = usage.completion_tokens;
        usage.images = value
            .get("data")
            .and_then(serde_json::Value::as_array)
            .map_or(0, |images| images.len() as u64);
    }
    (!usage.is_empty()).then_some(usage)
}

/// Incremental SSE usage observer with the same 512 KiB capture cap as proxy
/// response capture. Oversized events are discarded through their separator.
#[derive(Default)]
pub struct BoundedUsageEvents {
    decoder: super::sse_parser::BoundedEventDecoder,
    accumulator: ReportedLlmUsageAccumulator,
}
impl BoundedUsageEvents {
    pub fn push(&mut self, bytes: &[u8]) {
        self.push_with(bytes, true, |_| {});
    }
    pub(crate) fn push_observed(
        &mut self,
        bytes: &[u8],
        capture_usage: bool,
    ) -> Vec<ObservedUsageEvent> {
        let mut events = Vec::new();
        self.push_with(bytes, capture_usage, |event| events.push(event));
        events
    }
    fn push_with(
        &mut self,
        bytes: &[u8],
        capture_usage: bool,
        mut observe: impl FnMut(ObservedUsageEvent),
    ) {
        for event in self.decoder.push(bytes) {
            match event {
                Ok(event) => {
                    if let Ok(value) = serde_json::from_str(&event.data) {
                        if capture_usage
                            && let Some((usage, mode)) = extract_reported_usage_from_value(
                                event.event_type.as_deref(),
                                &value,
                            )
                        {
                            self.accumulator.observe(usage, mode);
                        }
                        observe(Ok((event.event_type, value)));
                    }
                }
                Err(error) => observe(Err(error)),
            }
        }
    }
    pub fn finalize(self) -> Option<ReportedLlmUsage> {
        self.accumulator.finalize()
    }
    pub fn finalize_success(self, successful: bool) -> Option<ReportedLlmUsage> {
        self.finalize().map(|mut usage| {
            if !successful {
                usage.images = 0;
            }
            usage
        })
    }
}

pub(crate) type ObservedUsageEvent =
    Result<(Option<String>, serde_json::Value), super::sse_parser::EventDecodeError>;

/// Bounded callers supply already-captured bodies; no additional body reads.
pub fn usage_from_body(body: &[u8], path: &str, successful: bool) -> Option<ReportedLlmUsage> {
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) {
        return extract_reported_usage_for_path(&value, path, successful);
    }
    let mut buffer = String::from_utf8_lossy(body).into_owned();
    let mut accumulator = ReportedLlmUsageAccumulator::default();
    while let Some(event) = super::sse_parser::parse_next_event(&mut buffer) {
        if let Some((mut usage, mode)) =
            extract_reported_usage_from_sse_event(event.event_type.as_deref(), &event.data)
        {
            if !successful {
                usage.images = 0;
            }
            accumulator.observe(usage, mode);
        }
    }
    accumulator.finalize()
}

pub fn platform_usage(
    usage: Option<&ReportedLlmUsage>,
    bytes: i64,
    estimate: bool,
) -> crate::models::service_billing::PlatformUsage {
    let tokens = if estimate {
        token_quantity_or_estimate(usage, bytes)
    } else {
        usage.map_or(0, |u| u.total_tokens.min(i64::MAX as u64) as i64)
    };
    let platform = crate::models::service_billing::PlatformUsage::llm_completion(bytes, tokens);
    usage.map_or(platform.clone(), |u| u.apply_to(platform))
}

pub fn extract_realtime_response_done(value: &serde_json::Value) -> Option<RealtimeResponseDone> {
    if value.get("type").and_then(serde_json::Value::as_str) != Some("response.done") {
        return None;
    }

    let response = value.get("response")?;
    let response_id = response.get("id")?.as_str()?;
    if response_id.is_empty()
        || response_id.trim() != response_id
        || response_id.len() > MAX_REALTIME_RESPONSE_ID_LEN
    {
        return None;
    }

    Some(RealtimeResponseDone {
        response_id: response_id.to_string(),
        usage: extract_reported_usage(response),
    })
}

fn has_explicit_total(value: &serde_json::Value) -> bool {
    [
        "/total_tokens",
        "/usage/total_tokens",
        "/response/usage/total_tokens",
        "/message/usage/total_tokens",
    ]
    .iter()
    .any(|pointer| number_at(value, pointer).is_some())
}

pub fn extract_reported_usage_from_sse_event(
    event_type: Option<&str>,
    data: &str,
) -> Option<(ReportedLlmUsage, UsageAggregationMode)> {
    if data.trim() == "[DONE]" {
        return None;
    }

    let value = serde_json::from_str::<serde_json::Value>(data).ok()?;
    extract_reported_usage_from_value(event_type, &value)
}

pub(crate) fn extract_reported_usage_from_value(
    event_type: Option<&str>,
    value: &serde_json::Value,
) -> Option<(ReportedLlmUsage, UsageAggregationMode)> {
    let image_event = event_type.or_else(|| value.get("type").and_then(serde_json::Value::as_str));
    if matches!(
        image_event,
        Some("image_generation.completed" | "image_edit.completed")
    ) {
        let mut usage = extract_reported_usage(value).unwrap_or_default();
        usage.image_output_tokens = usage.completion_tokens;
        usage.images = 1;
        usage.completed_image_index = Some(
            value
                .get("image_index")
                .or_else(|| value.get("index"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0),
        );
        return Some((usage, UsageAggregationMode::Delta));
    }
    let usage = extract_reported_usage(value)?;

    let mode = match event_type {
        Some("message_start")
        | Some("message_delta")
        | Some("response.completed")
        | Some("response.incomplete") => UsageAggregationMode::Snapshot,
        Some("usage.delta") | Some("response.usage.delta") => UsageAggregationMode::Delta,
        _ if has_explicit_total(value) => UsageAggregationMode::Snapshot,
        _ => return None,
    };

    Some((usage, mode))
}

pub fn log_reported_usage_async(context: UsageAuditContext, usage: ReportedLlmUsage) {
    if usage.is_empty() {
        return;
    }

    audit_service::log_async(
        context.db,
        Some(context.user_id),
        "llm_usage_reported".to_string(),
        Some(serde_json::json!({
            "provider_slug": context.provider_slug,
            "service_id": context.service_id,
            "model": context.model.or_else(|| usage.model.clone()),
            "path": context.path,
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "total_tokens": usage.total_tokens,
            "reported_cost": usage.reported_cost,
        })),
        None,
        None,
        context.api_key_id,
        context.api_key_name,
    );
}

/// Inference execution endpoints, independent of price/capture configuration.
pub(crate) fn inference_service(
    service: &crate::models::downstream_service::DownstreamService,
) -> bool {
    service.inference.is_some()
        || super::llm_gateway_service::gateway_provider(
            &service.slug,
            service.provider_config_id.as_deref(),
        )
        .is_some()
}

pub(crate) fn model_execution(
    inference: bool,
    method: &str,
    path: &str,
    websocket_upgrade: bool,
) -> bool {
    let path = path
        .split('?')
        .next()
        .unwrap_or(path)
        .trim_start_matches('/');
    if inference
        && method == "GET"
        && websocket_upgrade
        && (path == "realtime" || path.ends_with("/realtime"))
    {
        return true;
    }
    if !inference || method != "POST" {
        return false;
    }
    let path = path.trim_start_matches('/');
    [
        "chat/completions",
        "completions",
        "responses",
        "responses/compact",
        "messages",
        "embeddings",
        "images/generations",
        "images/edits",
        "images/variations",
        "audio/transcriptions",
        "audio/translations",
        "audio/speech",
    ]
    .iter()
    .any(|suffix| path == *suffix || path.ends_with(&format!("/{suffix}")))
        || [
            ":generateContent",
            ":streamGenerateContent",
            ":predict",
            ":embedContent",
            ":batchEmbedContents",
        ]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

#[cfg(test)]
mod tests {
    use super::{
        BoundedUsageEvents, MAX_REPORTED_MODEL_LEN, RealtimeLlmUsageCollector, ReportedLlmUsage,
        ReportedLlmUsageAccumulator, UsageAggregationMode, estimate_tokens_from_bytes,
        extract_realtime_response_done, extract_reported_usage,
        extract_reported_usage_from_sse_event, force_stream_options_include_usage,
        token_quantity_or_estimate, usage_from_body,
    };

    #[test]
    fn pool_native_usage_preserves_cr_only_and_split_utf8_frames() {
        for (ending, separator) in [
            ("\r", "\r\r"),
            ("\n", "\n\n"),
            ("\r\n", "\r\n\r\n"),
            ("\n", "\n\r"),
            ("\r", "\r\n\r"),
        ] {
            let native = format!(
                "event: message_start{ending}data: {{\"type\":\"message_start\",\"message\":{{\"model\":\"你好\",\"usage\":{{\"input_tokens\":7,\"cache_read_input_tokens\":3,\"cache_creation_input_tokens\":2}}}}}}{separator}event: message_delta{ending}data: {{\"type\":\"message_delta\",\"usage\":{{\"output_tokens\":4}}}}{separator}"
            );
            let mut observer = super::BoundedUsageEvents::default();
            for byte in native.as_bytes() {
                observer.push(&[*byte]);
            }
            let usage = observer.finalize().expect("native reported usage");
            assert_eq!(
                (
                    usage.prompt_tokens,
                    usage.completion_tokens,
                    usage.cached_tokens,
                    usage.cache_creation_tokens,
                    usage.total_tokens
                ),
                (7, 4, 3, 2, 11)
            );
            let priced = super::platform_usage(Some(&usage), 0, false);
            assert_eq!(
                (
                    priced.input_tokens,
                    priced.output_tokens,
                    priced.cache_read_tokens,
                    priced.cache_write_tokens,
                    priced.tokens
                ),
                (7, 4, 3, 2, 11)
            );
            assert_eq!(priced.token_breakdown, Some(usage.token_breakdown()));
        }
    }

    #[test]
    fn partial_usage_snapshots_include_all_classes_and_preserve_larger_provider_total() {
        for explicit_total in [0, 50] {
            let mut accumulator = ReportedLlmUsageAccumulator::default();
            for value in [
                serde_json::json!({"usage":{"input_tokens":7}}),
                serde_json::json!({"usage":{"output_tokens":4}}),
            ] {
                accumulator.observe_snapshot(extract_reported_usage(&value).unwrap());
            }
            if explicit_total > 0 {
                accumulator.observe_snapshot(
                    extract_reported_usage(
                        &serde_json::json!({"usage":{"total_tokens":explicit_total}}),
                    )
                    .unwrap(),
                );
            }
            let usage = accumulator.finalize().unwrap();
            assert_eq!(
                (
                    usage.prompt_tokens,
                    usage.completion_tokens,
                    usage.total_tokens
                ),
                (7, 4, explicit_total.max(11))
            );
        }
    }

    #[test]
    fn provider_token_counts_accept_floats_and_preserve_integer_precision() {
        let usage = extract_reported_usage(&serde_json::json!({
            "usage": {"prompt_tokens": 25.0, "completion_tokens": 9.75,
                "prompt_tokens_details": {"cached_tokens": 2.9}}
        }))
        .unwrap();
        assert_eq!(usage.prompt_tokens, 25);
        assert_eq!(usage.completion_tokens, 9);
        assert_eq!(usage.cached_tokens, 2);
        for (value, expected) in [
            (serde_json::json!(-5.5), 0),
            (serde_json::json!(u64::MAX), u64::MAX),
            (serde_json::json!("25"), 25),
        ] {
            assert_eq!(
                super::token_at(&serde_json::json!({"count": value}), &["/count"]),
                Some(expected)
            );
        }
    }

    #[test]
    fn extracts_usage_from_openai_style_payload() {
        let value = serde_json::json!({
            "usage": {
                "prompt_tokens": 12,
                "completion_tokens": 7,
                "total_tokens": 19,
                "reported_cost": 0.0042
            }
        });

        let usage = extract_reported_usage(&value).expect("usage");

        assert_eq!(
            usage,
            ReportedLlmUsage {
                prompt_tokens: 12,
                completion_tokens: 7,
                total_tokens: 19,
                cached_tokens: 0,
                cache_creation_tokens: 0,
                reported_cost: Some(0.0042),
                ..Default::default()
            }
        );
    }

    #[test]
    fn extracts_usage_from_nested_provider_payload() {
        let value = serde_json::json!({
            "response": {
                "usage": {
                    "input_tokens": 25,
                    "output_tokens": 15
                }
            }
        });

        let usage = extract_reported_usage(&value).expect("usage");

        assert_eq!(usage.prompt_tokens, 25);
        assert_eq!(usage.completion_tokens, 15);
        assert_eq!(usage.total_tokens, 40);
        assert_eq!(usage.reported_cost, None);
    }

    #[test]
    fn realtime_done_adapter_requires_nested_response_id_and_usage() {
        let value = serde_json::json!({
            "type": "response.done",
            "response": {
                "id": "resp_123",
                "usage": {
                    "input_tokens": 25,
                    "output_tokens": 15,
                    "total_tokens": 40
                }
            }
        });

        let done = extract_realtime_response_done(&value).expect("response.done");
        assert_eq!(done.response_id, "resp_123");
        assert_eq!(done.usage.expect("usage").total_tokens, 40);

        let wrong_type = serde_json::json!({
            "type": "response.completed",
            "response": { "id": "resp_123", "usage": { "total_tokens": 40 } }
        });
        assert!(extract_realtime_response_done(&wrong_type).is_none());

        let root_only = serde_json::json!({
            "type": "response.done",
            "id": "resp_123",
            "usage": { "total_tokens": 40 }
        });
        assert!(extract_realtime_response_done(&root_only).is_none());
    }

    #[test]
    fn realtime_collector_sums_unique_response_done_usage() {
        let mut collector = RealtimeLlmUsageCollector::new(true);
        collector.observe_client_text(r#"{"type":"response.create"}"#);
        collector.observe_downstream_text(
            r#"{"type":"response.done","response":{"id":"resp_1","usage":{"input_tokens":20,"output_tokens":10,"total_tokens":30}}}"#,
        );
        collector.observe_downstream_text(
            r#"{"type":"response.done","response":{"id":"resp_1","usage":{"total_tokens":999}}}"#,
        );
        collector.observe_client_text(r#"{"type":"response.create"}"#);
        collector.observe_downstream_text(
            r#"{"type":"response.done","response":{"id":"resp_2","usage":{"input_tokens":5,"output_tokens":7,"total_tokens":12}}}"#,
        );

        let summary = collector.finalize();
        let usage = summary.reported_usage.as_ref().expect("reported usage");
        assert_eq!(usage.prompt_tokens, 25);
        assert_eq!(usage.completion_tokens, 17);
        assert_eq!(usage.total_tokens, 42);
        assert_eq!(summary.reported_response_count, 2);
        assert_eq!(summary.estimated_response_count, 0);
        assert_eq!(summary.uncovered_bytes, 0);
        assert_eq!(summary.token_quantity(), 42);
    }

    #[test]
    fn realtime_collector_sums_audio_token_details_without_changing_prices() {
        let mut collector = RealtimeLlmUsageCollector::new(true);
        collector.observe_client_text(r#"{"type":"response.create"}"#);
        collector.observe_downstream_text(
            r#"{"type":"response.done","response":{"id":"resp_1","usage":{"input_tokens":120,"output_tokens":80,"total_tokens":200,"input_token_details":{"text_tokens":20,"audio_tokens":100,"cached_tokens":0},"output_token_details":{"text_tokens":15,"audio_tokens":65}}}}"#,
        );
        collector.observe_client_text(r#"{"type":"response.create"}"#);
        collector.observe_downstream_text(
            r#"{"type":"response.done","response":{"id":"resp_2","usage":{"input_tokens":40,"output_tokens":30,"total_tokens":70,"input_token_details":{"audio_tokens":25},"output_token_details":{"audio_tokens":20}}}}"#,
        );

        let summary = collector.finalize();
        let usage = summary.reported_usage.as_ref().expect("reported usage");
        assert_eq!(
            (usage.audio_input_tokens, usage.audio_output_tokens),
            (125, 85)
        );
        let platform = super::platform_usage(Some(usage), 0, false);
        assert_eq!(
            platform.audio_tokens,
            Some(crate::models::service_billing::AudioTokens {
                input_tokens: 125,
                output_tokens: 85,
            })
        );
        // Audio is a subset of the priced classes, never added to them.
        assert_eq!(
            (
                platform.input_tokens,
                platform.output_tokens,
                platform.tokens
            ),
            (160, 110, 270)
        );
    }

    #[test]
    fn chat_audio_token_details_are_captured_and_text_only_usage_has_none() {
        let audio = extract_reported_usage(&serde_json::json!({
            "usage": {
                "prompt_tokens": 50, "completion_tokens": 40, "total_tokens": 90,
                "prompt_tokens_details": { "audio_tokens": 30, "cached_tokens": 0 },
                "completion_tokens_details": { "audio_tokens": 35 },
            }
        }))
        .expect("usage");
        assert_eq!(
            (audio.audio_input_tokens, audio.audio_output_tokens),
            (30, 35)
        );

        let text = extract_reported_usage(&serde_json::json!({
            "usage": { "prompt_tokens": 5, "completion_tokens": 3, "total_tokens": 8 }
        }))
        .expect("usage");
        assert!(
            super::platform_usage(Some(&text), 0, false)
                .audio_tokens
                .is_none()
        );
    }

    #[test]
    fn image_token_details_are_subsets_and_do_not_increase_total_or_priced_classes() {
        let usage = super::extract_reported_usage_for_path(
            &serde_json::json!({
                "data": [{"url": "image"}],
                "usage": {
                    "input_tokens": 120, "output_tokens": 40,
                    "input_tokens_details": {"image_tokens": 80, "text_tokens": 40, "cached_tokens": 20}
                }
            }),
            "/v1/images/edits?model=gpt-image-1",
            true,
        ).expect("image usage");
        assert_eq!(
            (usage.image_input_tokens, usage.image_output_tokens),
            (80, 40)
        );
        assert_eq!(usage.total_tokens, 160);
        let platform = super::platform_usage(Some(&usage), 0, false);
        assert_eq!(
            platform.image_tokens,
            Some(crate::models::service_billing::ImageTokens {
                input_tokens: 80,
                output_tokens: 40,
            })
        );
        assert_eq!(
            (
                platform.input_tokens,
                platform.output_tokens,
                platform.cache_read_tokens,
                platform.tokens
            ),
            (100, 40, 20, 160)
        );

        let text = extract_reported_usage(&serde_json::json!({
            "usage": {"prompt_tokens": 120, "completion_tokens": 40}
        }))
        .unwrap();
        assert!(
            super::platform_usage(Some(&text), 0, false)
                .image_tokens
                .is_none()
        );
    }

    #[test]
    fn captures_chat_and_gemini_image_subsets_and_preserves_stream_deduplication() {
        let chat = extract_reported_usage(&serde_json::json!({
            "response": {"usage": {"input_tokens": 100, "output_tokens": 30,
                "input_tokens_details": {"image_tokens": 70},
                "output_tokens_details": {"image_tokens": 20}}}
        }))
        .unwrap();
        let gemini = extract_reported_usage(&serde_json::json!({
            "usageMetadata": {"promptTokenCount": 100, "candidatesTokenCount": 30,
                "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 30}, {"modality": "IMAGE", "tokenCount": 70}],
                "candidatesTokensDetails": [{"modality": "IMAGE", "tokenCount": 20}, {"modality": "TEXT", "tokenCount": 10}]}
        })).unwrap();
        assert_eq!(
            (chat.image_input_tokens, chat.image_output_tokens),
            (70, 20)
        );
        assert_eq!(
            (gemini.image_input_tokens, gemini.image_output_tokens),
            (70, 20)
        );
        let mut snapshots = ReportedLlmUsageAccumulator::default();
        snapshots.observe_snapshot(chat.clone());
        snapshots.observe_snapshot(chat);
        let snapshots = snapshots.finalize().unwrap();
        assert_eq!(
            (
                snapshots.image_input_tokens,
                snapshots.image_output_tokens,
                snapshots.total_tokens
            ),
            (70, 20, 130)
        );

        let event = r#"{"type":"image_generation.completed","image_index":0,"usage":{"input_tokens":10,"output_tokens":30,"input_tokens_details":{"image_tokens":4}}}"#;
        let (first, mode) = extract_reported_usage_from_sse_event(None, event).unwrap();
        let mut stream = ReportedLlmUsageAccumulator::default();
        stream.observe(first.clone(), mode);
        stream.observe(first, mode);
        let second = event.replace("\"image_index\":0", "\"image_index\":1");
        let (next, mode) = extract_reported_usage_from_sse_event(None, &second).unwrap();
        stream.observe(next, mode);
        let stream = stream.finalize().unwrap();
        assert_eq!(
            (
                stream.images,
                stream.image_input_tokens,
                stream.image_output_tokens,
                stream.total_tokens
            ),
            (2, 8, 60, 80)
        );
    }

    #[test]
    fn realtime_collector_ignores_trailing_duplicate_without_fallback() {
        let done =
            r#"{"type":"response.done","response":{"id":"resp_1","usage":{"total_tokens":30}}}"#;
        let mut collector = RealtimeLlmUsageCollector::new(true);
        collector.observe_client_text(r#"{"type":"response.create"}"#);
        collector.observe_downstream_text(done);
        collector.observe_downstream_text(done);

        let summary = collector.finalize();
        assert_eq!(summary.token_quantity(), 30);
        assert_eq!(summary.reported_response_count, 1);
        assert_eq!(summary.estimated_response_count, 0);
        assert_eq!(summary.uncovered_bytes, 0);
    }

    #[test]
    fn realtime_collector_estimates_only_uncovered_response_segment() {
        let first_create = r#"{"type":"response.create"}"#;
        let first_done =
            r#"{"type":"response.done","response":{"id":"resp_1","usage":{"total_tokens":30}}}"#;
        let second_create = r#"{"type":"response.create"}"#;
        let second_done = r#"{"type":"response.done","response":{"id":"resp_2"}}"#;
        let mut collector = RealtimeLlmUsageCollector::new(true);

        collector.observe_client_text(first_create);
        collector.observe_downstream_text(first_done);
        collector.observe_client_text(second_create);
        collector.observe_downstream_text(second_done);

        let summary = collector.finalize();
        let expected_uncovered = (second_create.len() + second_done.len()) as i64;
        assert_eq!(summary.uncovered_bytes, expected_uncovered);
        assert_eq!(summary.reported_response_count, 1);
        assert_eq!(summary.estimated_response_count, 1);
        assert_eq!(
            summary.token_quantity(),
            30 + estimate_tokens_from_bytes(expected_uncovered)
        );
    }

    #[test]
    fn realtime_collector_estimates_trailing_incomplete_response() {
        let create = r#"{"type":"response.create"}"#;
        let created = r#"{"type":"response.created","response":{"id":"resp_1"}}"#;
        let mut collector = RealtimeLlmUsageCollector::new(true);

        collector.observe_client_text(create);
        collector.observe_client_binary(64);
        collector.observe_downstream_text(created);
        collector.observe_downstream_binary(32);

        let summary = collector.finalize();
        assert_eq!(
            summary.uncovered_bytes,
            (create.len() + created.len() + 64 + 32) as i64
        );
        assert_eq!(summary.reported_response_count, 0);
        assert_eq!(summary.estimated_response_count, 1);
        assert!(summary.token_quantity() > 0);
    }

    #[test]
    fn realtime_collector_ignores_non_response_control_traffic() {
        let mut collector = RealtimeLlmUsageCollector::new(true);
        collector.observe_client_text(r#"{"type":"session.update"}"#);
        collector.observe_downstream_text(r#"{"type":"session.updated"}"#);

        let summary = collector.finalize();
        assert_eq!(summary.token_quantity(), 0);
        assert_eq!(summary.uncovered_bytes, 0);
        assert_eq!(summary.estimated_response_count, 0);
    }

    #[test]
    fn accumulator_keeps_latest_cumulative_values() {
        let mut accumulator = ReportedLlmUsageAccumulator::default();
        accumulator.observe_snapshot(ReportedLlmUsage {
            prompt_tokens: 10,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            reported_cost: None,
            ..Default::default()
        });
        accumulator.observe_snapshot(ReportedLlmUsage {
            prompt_tokens: 10,
            completion_tokens: 20,
            total_tokens: 30,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            reported_cost: Some(0.012),
            ..Default::default()
        });

        let usage = accumulator.finalize().expect("usage");
        assert_eq!(usage.prompt_tokens, 10);
        assert_eq!(usage.completion_tokens, 20);
        assert_eq!(usage.total_tokens, 30);
        assert_eq!(usage.reported_cost, Some(0.012));
    }

    #[test]
    fn extracts_snapshot_usage_from_known_sse_event() {
        let result = extract_reported_usage_from_sse_event(
            Some("message_delta"),
            r#"{"usage":{"output_tokens":15}}"#,
        )
        .expect("usage");

        assert_eq!(result.0.completion_tokens, 15);
        assert_eq!(result.1, UsageAggregationMode::Snapshot);
    }

    #[test]
    fn ignores_ambiguous_sse_usage_without_total_or_known_event_type() {
        let result = extract_reported_usage_from_sse_event(
            Some("unknown"),
            r#"{"usage":{"output_tokens":15}}"#,
        );

        assert!(result.is_none());
    }

    #[test]
    fn extracts_delta_usage_from_delta_sse_event() {
        let result = extract_reported_usage_from_sse_event(
            Some("usage.delta"),
            r#"{"usage":{"prompt_tokens":5,"completion_tokens":3,"total_tokens":8}}"#,
        )
        .expect("should extract delta usage");

        assert_eq!(result.0.prompt_tokens, 5);
        assert_eq!(result.0.completion_tokens, 3);
        assert_eq!(result.0.total_tokens, 8);
        assert_eq!(result.1, UsageAggregationMode::Delta);

        // Also verify response.usage.delta variant
        let result2 = extract_reported_usage_from_sse_event(
            Some("response.usage.delta"),
            r#"{"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}}"#,
        )
        .expect("should extract response.usage.delta");

        assert_eq!(result2.1, UsageAggregationMode::Delta);
    }

    #[test]
    fn accumulator_sums_delta_values() {
        let mut accumulator = ReportedLlmUsageAccumulator::default();

        accumulator.observe_delta(ReportedLlmUsage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            reported_cost: Some(0.001),
            ..Default::default()
        });
        accumulator.observe_delta(ReportedLlmUsage {
            prompt_tokens: 3,
            completion_tokens: 7,
            total_tokens: 10,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            reported_cost: Some(0.002),
            ..Default::default()
        });

        let usage = accumulator.finalize().expect("should have usage");
        assert_eq!(usage.prompt_tokens, 13);
        assert_eq!(usage.completion_tokens, 12);
        assert_eq!(usage.total_tokens, 25);
        assert_eq!(usage.reported_cost, Some(0.003));
    }

    #[test]
    fn falls_back_to_snapshot_when_unknown_event_has_total_tokens() {
        // Unknown event type but has explicit total_tokens -> Snapshot fallback
        let result = extract_reported_usage_from_sse_event(
            Some("some.unknown.event"),
            r#"{"usage":{"prompt_tokens":10,"completion_tokens":5,"total_tokens":15}}"#,
        )
        .expect("should fall back to snapshot when total_tokens present");

        assert_eq!(result.0.prompt_tokens, 10);
        assert_eq!(result.0.completion_tokens, 5);
        assert_eq!(result.0.total_tokens, 15);
        assert_eq!(result.1, UsageAggregationMode::Snapshot);
    }

    #[test]
    fn empty_accumulator_finalizes_to_none() {
        let accumulator = ReportedLlmUsageAccumulator::default();
        assert!(accumulator.finalize().is_none());
    }

    #[test]
    fn token_quantity_uses_reported_total_before_estimate() {
        let usage = ReportedLlmUsage {
            prompt_tokens: 20,
            completion_tokens: 10,
            total_tokens: 30,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            reported_cost: None,
            ..Default::default()
        };

        assert_eq!(token_quantity_or_estimate(Some(&usage), 10_000), 30);
    }

    #[test]
    fn token_quantity_estimate_has_positive_floor() {
        assert_eq!(estimate_tokens_from_bytes(0), 1);
        assert_eq!(estimate_tokens_from_bytes(1), 1);
        assert_eq!(estimate_tokens_from_bytes(4), 1);
        assert_eq!(estimate_tokens_from_bytes(5), 2);
        assert_eq!(token_quantity_or_estimate(None, 0), 1);
    }

    #[test]
    fn token_quantity_estimates_when_usage_has_no_tokens() {
        let usage = ReportedLlmUsage {
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: 0,
            cache_creation_tokens: 0,
            reported_cost: Some(0.01),
            ..Default::default()
        };

        assert_eq!(token_quantity_or_estimate(Some(&usage), 17), 5);
    }

    #[test]
    fn stream_usage_bytes_preserve_wire_encoding_and_shared_input() {
        for input in [
            r#" {"stream":false} "#,
            r#" {"stream":true,"stream_options":{"include_usage":true}} "#,
            r#"{"stream":true,"stream_options":null}"#,
            r#"{"stream":false,"stream":true,"stream_options":{"other":1}}"#,
            r#"{"messages":[{"content":"\u00e9"}],"stream":true}"#,
            r#"{"stream":true} trailing"#,
        ] {
            let bytes = bytes::Bytes::from_static(input.as_bytes());
            let output = super::force_stream_usage_bytes(bytes.clone());
            assert_eq!(bytes, input);
            let expected = serde_json::from_str::<serde_json::Value>(input)
                .ok()
                .and_then(|mut value| {
                    force_stream_options_include_usage(&mut value)
                        .then(|| serde_json::to_vec(&value).unwrap())
                });
            assert_eq!(
                output.as_ref(),
                expected.as_deref().unwrap_or(input.as_bytes())
            );
        }
    }

    #[test]
    fn stream_usage_bytes_reuse_owned_buffer() {
        let mut input = Vec::with_capacity(4096);
        input.extend_from_slice(br#"{"stream":true}"#);
        let bytes = bytes::Bytes::from(input);
        let start = bytes.as_ptr();
        let output = super::force_stream_usage_bytes(bytes);
        assert_eq!(output.as_ptr(), start);
        let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(value["stream_options"]["include_usage"], true);
    }

    #[test]
    fn force_stream_options_include_usage_preserves_existing_options() {
        let mut body = serde_json::json!({
            "model": "gpt-4o-mini",
            "stream": true,
            "stream_options": {
                "another_option": true
            }
        });

        assert!(force_stream_options_include_usage(&mut body));
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert_eq!(body["stream_options"]["another_option"], true);
        assert!(!force_stream_options_include_usage(&mut body));
    }

    #[test]
    fn records_provider_reported_model_for_each_wire_format() {
        let chat =
            br#"{"model":"gpt-5.5-2026-09-01","usage":{"prompt_tokens":3,"completion_tokens":2}}"#;
        assert_eq!(
            usage_from_body(chat, "/v1/chat/completions", true)
                .and_then(|usage| usage.model)
                .as_deref(),
            Some("gpt-5.5-2026-09-01")
        );
        let responses = concat!(
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"model\":\"gpt-5.5\",\"usage\":null}}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-5.5\",\"usage\":{\"input_tokens\":7,\"output_tokens\":4,\"total_tokens\":11}}}\n\n",
        );
        let mut events = BoundedUsageEvents::default();
        events.push(responses.as_bytes());
        let usage = events.finalize_success(true).expect("responses usage");
        assert_eq!(
            (usage.total_tokens, usage.model.as_deref()),
            (11, Some("gpt-5.5"))
        );
        let anthropic = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"model\":\"claude-opus-5-5\",\"usage\":{\"input_tokens\":9}}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"usage\":{\"output_tokens\":5}}\n\n",
        );
        let usage = usage_from_body(anthropic.as_bytes(), "/v1/messages", true).expect("anthropic");
        assert_eq!(usage.model.as_deref(), Some("claude-opus-5-5"));
        let gemini = br#"{"modelVersion":"gemini-3.0-pro","usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":1}}"#;
        assert_eq!(
            usage_from_body(gemini, "/v1beta/models/x:generateContent", true)
                .and_then(|usage| usage.model)
                .as_deref(),
            Some("gemini-3.0-pro")
        );
    }

    #[test]
    fn reported_model_ignores_non_identifier_values() {
        for model in [
            serde_json::json!("private content with spaces"),
            serde_json::json!("x".repeat(MAX_REPORTED_MODEL_LEN + 1)),
            serde_json::json!(""),
            serde_json::json!({"id": "gpt"}),
        ] {
            let value = serde_json::json!({"model": model, "usage": {"total_tokens": 1}});
            let usage = extract_reported_usage(&value).expect("usage");
            assert_eq!(usage.model, None);
        }
        assert_eq!(
            extract_reported_usage(&serde_json::json!({"model": "gpt-5.5"})),
            None
        );
    }

    #[test]
    fn reported_model_is_observability_only() {
        let usage = ReportedLlmUsage {
            prompt_tokens: 3,
            completion_tokens: 2,
            total_tokens: 5,
            ..Default::default()
        };
        let named = ReportedLlmUsage {
            model: Some("gpt-5.5".into()),
            ..usage.clone()
        };
        let base = crate::models::service_billing::PlatformUsage::llm_completion(10, 5);
        let priced = usage.apply_to(base.clone());
        let observed = named.apply_to(base);
        assert_eq!(observed.reported_model.as_deref(), Some("gpt-5.5"));
        assert_eq!(
            crate::models::service_billing::PlatformUsage {
                reported_model: None,
                ..observed
            },
            priced
        );
    }

    #[test]
    fn done_marker_returns_none() {
        let result = extract_reported_usage_from_sse_event(None, "[DONE]");
        assert!(result.is_none());

        // Also with whitespace
        let result2 = extract_reported_usage_from_sse_event(Some("message"), "  [DONE]  ");
        assert!(result2.is_none());
    }

    #[test]
    fn extracts_openai_cached_tokens() {
        let value = serde_json::json!({
            "usage": {
                "prompt_tokens": 120,
                "completion_tokens": 40,
                "total_tokens": 160,
                "prompt_tokens_details": { "cached_tokens": 100 }
            }
        });

        let usage = extract_reported_usage(&value).expect("usage");
        assert_eq!(usage.prompt_tokens, 120);
        assert_eq!(usage.completion_tokens, 40);
        assert_eq!(usage.cached_tokens, 100);
        assert_eq!(usage.cache_creation_tokens, 0);
    }

    #[test]
    fn extracts_anthropic_cache_read_and_creation_tokens() {
        let value = serde_json::json!({
            "usage": {
                "input_tokens": 25,
                "output_tokens": 60,
                "cache_read_input_tokens": 900,
                "cache_creation_input_tokens": 300
            }
        });

        let usage = extract_reported_usage(&value).expect("usage");
        assert_eq!(usage.prompt_tokens, 25);
        assert_eq!(usage.completion_tokens, 60);
        assert_eq!(usage.cached_tokens, 900);
        assert_eq!(usage.cache_creation_tokens, 300);
    }

    #[test]
    fn extracts_anthropic_stream_message_usage_cache_tokens() {
        let value = serde_json::json!({
            "type": "message_start",
            "message": {
                "usage": {
                    "input_tokens": 10,
                    "output_tokens": 1,
                    "cache_read_input_tokens": 500
                }
            }
        });

        let usage = extract_reported_usage(&value).expect("usage");
        assert_eq!(usage.cached_tokens, 500);
    }

    #[test]
    fn accumulator_sums_cache_tokens_across_deltas() {
        let mut accumulator = ReportedLlmUsageAccumulator::default();
        accumulator.observe_delta(ReportedLlmUsage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            cached_tokens: 8,
            cache_creation_tokens: 2,
            reported_cost: None,
            ..Default::default()
        });
        accumulator.observe_delta(ReportedLlmUsage {
            prompt_tokens: 4,
            completion_tokens: 6,
            total_tokens: 10,
            cached_tokens: 3,
            cache_creation_tokens: 0,
            reported_cost: None,
            ..Default::default()
        });

        let usage = accumulator.finalize().expect("usage");
        assert_eq!(usage.cached_tokens, 11);
        assert_eq!(usage.cache_creation_tokens, 2);
    }

    #[test]
    fn token_breakdown_maps_all_classes() {
        let usage = ReportedLlmUsage {
            prompt_tokens: 1,
            completion_tokens: 2,
            total_tokens: 3,
            cached_tokens: 4,
            cache_creation_tokens: 5,
            reported_cost: None,
            ..Default::default()
        };
        let breakdown = usage.token_breakdown();
        assert_eq!(breakdown.prompt_tokens, 1);
        assert_eq!(breakdown.completion_tokens, 2);
        assert_eq!(breakdown.cached_tokens, 4);
        assert_eq!(breakdown.cache_creation_tokens, 5);
        assert!(!breakdown.is_empty());
    }
    #[test]
    fn bounded_sse_capture_handles_chunk_boundaries_limits_and_failed_images() {
        let event = b"data: {\"type\":\"image_generation.completed\",\"image_index\":0,\"usage\":{\"input_tokens\":120,\"output_tokens\":40,\"input_tokens_details\":{\"cached_tokens\":100}}}\r\n\r\n";
        for success in [true, false] {
            let mut observer = super::BoundedUsageEvents::default();
            observer.push(&vec![b'x'; 512 * 1024 + 20]);
            observer.push(b"\n\n");
            for chunk in event.chunks(7) {
                observer.push(chunk);
            }
            observer.push(event); // A duplicate completion never bills a second image.
            let usage = observer.finalize_success(success).unwrap();
            let priced = usage.apply_to(crate::models::service_billing::PlatformUsage::default());
            assert_eq!(
                (
                    priced.input_tokens,
                    priced.output_tokens,
                    priced.cache_read_tokens
                ),
                (20, 40, 100)
            );
            assert_eq!(priced.images, i64::from(success));
        }
    }

    #[test]
    fn priced_classes_preserve_provider_cache_accounting() {
        let cases = [
            (
                serde_json::json!({"usage":{"prompt_tokens":120,"completion_tokens":40,"prompt_tokens_details":{"cached_tokens":100}}}),
                [20, 40, 100, 0],
            ),
            (
                serde_json::json!({"usage":{"input_tokens":25,"output_tokens":60,"cache_read_input_tokens":900,"cache_creation_input_tokens":300}}),
                [25, 60, 900, 300],
            ),
            (
                serde_json::json!({"usageMetadata":{"promptTokenCount":120,"candidatesTokenCount":40,"cachedContentTokenCount":100}}),
                [20, 40, 100, 0],
            ),
            (
                serde_json::json!({"usage":{"input_tokens":5,"input_tokens_details":{"cached_tokens":8}}}),
                [0, 0, 8, 0],
            ),
        ];
        for (value, expected) in cases {
            let usage = extract_reported_usage(&value).unwrap();
            let priced = usage.apply_to(crate::models::service_billing::PlatformUsage::default());
            assert_eq!(
                [
                    priced.input_tokens,
                    priced.output_tokens,
                    priced.cache_read_tokens,
                    priced.cache_write_tokens
                ],
                expected
            );
        }
    }

    #[test]
    fn images_count_successes_with_path_prefixes_and_stream_deduplication() {
        let body = serde_json::json!({"data":[{"b64_json":"one"},{"url":"two"}],"usage":{"input_tokens":10,"output_tokens":30}});
        for path in [
            "/v1/images/generations",
            "/api/v1/proxy/s/image-service/v1/images/edits",
            "/api/v1/proxy/uuid/images/variations",
        ] {
            let usage = super::extract_reported_usage_for_path(&body, path, true).unwrap();
            assert_eq!(usage.images, 2);
            let priced = usage.apply_to(crate::models::service_billing::PlatformUsage::default());
            assert_eq!((priced.input_tokens, priced.output_tokens), (10, 30));
            assert_eq!(
                super::extract_reported_usage_for_path(&body, path, false)
                    .unwrap()
                    .images,
                0
            );
        }
        assert_eq!(
            super::extract_reported_usage_for_path(&body, "/models", true)
                .unwrap()
                .images,
            0
        );
        let event = r#"{"type":"image_generation.completed","image_index":0,"usage":{"input_tokens":10,"output_tokens":30}}"#;
        let mut accumulator = ReportedLlmUsageAccumulator::default();
        for _ in 0..2 {
            let (usage, mode) = extract_reported_usage_from_sse_event(None, event).unwrap();
            accumulator.observe(usage, mode);
        }
        let usage = accumulator.finalize().unwrap();
        assert_eq!(usage.images, 1);
        assert!(
            extract_reported_usage_from_sse_event(
                Some("image_generation.partial_image"),
                r#"{"b64_json":"partial"}"#
            )
            .is_none()
        );
    }
}

#[cfg(test)]
mod model_execution_tests {
    use super::model_execution;
    #[test]
    fn provider_linked_gateway_service_remains_inference_without_catalog_metadata() {
        let mut service = crate::test_utils::test_auto_connected_catalog_service();
        service.inference = None;
        service.slug = "llm-provider".into();
        service.provider_config_id = Some("provider".into());
        assert!(super::inference_service(&service));
        assert!(model_execution(
            super::inference_service(&service),
            "POST",
            "/v1/responses",
            false
        ));
        service.slug = "telnyx".into();
        assert!(!model_execution(
            super::inference_service(&service),
            "POST",
            "/v2/messages",
            false
        ));
    }
    #[test]
    fn execution_requires_inference_semantics_and_execution_endpoint() {
        assert!(!model_execution(false, "POST", "/v2/messages", false));
        assert!(!model_execution(true, "GET", "/v1/models", false));
        assert!(!model_execution(true, "POST", "/models/list", false));
        assert!(model_execution(
            true,
            "GET",
            "/v1/realtime?model=audio",
            true
        ));
        assert!(!model_execution(true, "GET", "/v1/realtime", false));
        assert!(!model_execution(false, "GET", "/v1/realtime", true));
        assert!(!model_execution(
            true,
            "GET",
            "/v1/realtime/client_secrets",
            true
        ));
        assert!(model_execution(
            true,
            "POST",
            "/v1/images/variations",
            false
        ));
        assert!(model_execution(
            true,
            "POST",
            "/v1beta/models/alias:embedContent",
            false
        ));
        assert!(model_execution(
            true,
            "POST",
            "/v1beta/models/alias:batchEmbedContents",
            false
        ));
        // Requests pricing and disabled token capture do not change execution.
        assert!(model_execution(true, "POST", "/v1/messages", false));
        assert!(model_execution(true, "POST", "/v1/responses", false));
        assert!(model_execution(
            true,
            "POST",
            "/v1beta/models/alias:generateContent",
            false
        ));
    }
}

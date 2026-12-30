//! Closed v2 wire evidence. Unknown usage is an unsettled obligation, including
//! unknown zero-valued fields.
use super::adapters::{self, Native, invalid_response};
use crate::{errors::AppResult, models::platform_model_tariff::UsageContract};
use serde_json::Value;

pub(super) fn parse(bytes: &[u8]) -> AppResult<Value> {
    crate::unique_json::from_slice(bytes).map_err(|_| invalid_response())
}

const CLAUDE_CACHE_COUNTERS: [&str; 2] = ["cache_read_input_tokens", "cache_creation_input_tokens"];

/// Initial cache totals follow JSON Usage. A null delta leaves the
/// cumulative value unchanged. Missing counters remain unknown.
pub(super) fn claude_stream_update(event: &mut Value) {
    let (usage, initial) = match event["type"].as_str() {
        Some("message_start") => (event.pointer_mut("/message/usage"), true),
        Some("message_delta") => (event.get_mut("usage"), false),
        _ => return,
    };
    if let Some(fields) = usage.and_then(Value::as_object_mut) {
        for key in CLAUDE_CACHE_COUNTERS.into_iter().chain(["input_tokens"]) {
            if !fields.get(key).is_some_and(Value::is_null) {
                continue;
            }
            if initial && key != "input_tokens" {
                fields.insert(key.into(), Value::from(0));
            } else {
                fields.remove(key);
            }
        }
    }
}

fn object<'a>(v: &'a Value, allowed: &[&str]) -> AppResult<&'a serde_json::Map<String, Value>> {
    let o = v.as_object().ok_or_else(invalid_response)?;
    if let Some(key) = o.keys().find(|k| !allowed.contains(&k.as_str())) {
        // Provider keys are untrusted. Log only short schema identifiers.
        let field = if key.len() <= 64
            && key.starts_with(|c: char| c.is_ascii_alphabetic())
            && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            key.as_str()
        } else {
            "invalid_identifier"
        };
        tracing::warn!(field, "platform_model_unknown_usage_field");
        return Err(invalid_response());
    }
    Ok(o)
}
fn counters(v: &Value, allowed: &[&str]) -> AppResult<()> {
    for n in object(v, allowed)?.values() {
        if n.as_i64().is_none_or(|n| n < 0) {
            return Err(invalid_response());
        }
    }
    Ok(())
}
fn optional_counters(v: &Value, key: &str, allowed: &[&str]) -> AppResult<()> {
    if let Some(v) = v.get(key) {
        counters(v, allowed)?;
    }
    Ok(())
}
fn zero_counters(v: &Value, allowed: &[&str]) -> AppResult<()> {
    counters(v, allowed)?;
    if v.as_object()
        .unwrap()
        .values()
        .any(|v| v.as_i64() != Some(0))
    {
        return Err(invalid_response());
    }
    Ok(())
}
fn metadata(v: &Value, key: &str, values: &[&str]) -> AppResult<()> {
    if let Some(v) = v.get(key)
        && v.as_str().is_none_or(|s| !values.contains(&s))
    {
        return Err(invalid_response());
    }
    Ok(())
}

/// Validates partial snapshots too, before a later snapshot can hide a new cost.
pub(super) fn validate(native: Native, usage: &Value) -> AppResult<()> {
    let numbers: &[&str] = match native {
        Native::Responses => {
            object(
                usage,
                &[
                    "input_tokens",
                    "output_tokens",
                    "total_tokens",
                    "input_tokens_details",
                    "output_tokens_details",
                ],
            )?;
            if let Some(details) = usage.get("input_tokens_details") {
                object(
                    details,
                    &[
                        "cached_tokens",
                        "cache_write_tokens",
                        "cache_write_tokens_details",
                    ],
                )?;
                for name in ["cached_tokens", "cache_write_tokens"] {
                    if details
                        .get(name)
                        .is_some_and(|v| v.as_i64().is_none_or(|n| n < 0))
                    {
                        return Err(invalid_response());
                    }
                }
                optional_counters(
                    details,
                    "cache_write_tokens_details",
                    &["ttl_30m_tokens", "ttl_12h_tokens"],
                )?;
            }
            optional_counters(usage, "output_tokens_details", &["reasoning_tokens"])?;
            &["input_tokens", "output_tokens", "total_tokens"]
        }
        Native::Claude => {
            object(
                usage,
                &[
                    "input_tokens",
                    "output_tokens",
                    "cache_read_input_tokens",
                    "cache_creation_input_tokens",
                    "cache_creation",
                    "output_tokens_details",
                    "server_tool_use",
                    "service_tier",
                    "inference_geo",
                    "speed",
                ],
            )?;
            if let Some(cache) = usage.get("cache_creation").filter(|v| !v.is_null()) {
                counters(
                    cache,
                    &["ephemeral_5m_input_tokens", "ephemeral_1h_input_tokens"],
                )?;
            }
            if let Some(details) = usage.get("output_tokens_details").filter(|v| !v.is_null()) {
                counters(details, &["thinking_tokens"])?;
                if let (Some(thinking), Some(output)) = (
                    details["thinking_tokens"].as_i64(),
                    usage["output_tokens"].as_i64(),
                ) && thinking > output
                {
                    return Err(invalid_response());
                }
            }
            if let Some(tools) = usage.get("server_tool_use").filter(|v| !v.is_null()) {
                zero_counters(tools, &["web_search_requests", "web_fetch_requests"])?;
            }
            for (key, values) in [
                ("service_tier", &["standard"][..]),
                ("speed", &["standard"]),
                ("inference_geo", &["global", "us", "eu"]),
            ] {
                if !usage[key].is_null() {
                    metadata(usage, key, values)?;
                }
            }
            &[
                "input_tokens",
                "output_tokens",
                "cache_read_input_tokens",
                "cache_creation_input_tokens",
            ]
        }
        Native::Gemini => {
            object(
                usage,
                &[
                    "promptTokenCount",
                    "candidatesTokenCount",
                    "totalTokenCount",
                    "cachedContentTokenCount",
                    "thoughtsTokenCount",
                    "toolUsePromptTokenCount",
                    "promptTokensDetails",
                    "cacheTokensDetails",
                    "candidatesTokensDetails",
                    "toolUsePromptTokensDetails",
                    "trafficType",
                ],
            )?;
            for key in [
                "promptTokensDetails",
                "cacheTokensDetails",
                "candidatesTokensDetails",
                "toolUsePromptTokensDetails",
            ] {
                if let Some(details) = usage.get(key) {
                    let mut seen = std::collections::HashSet::new();
                    let mut sum = 0_i64;
                    for d in details.as_array().ok_or_else(invalid_response)? {
                        object(d, &["modality", "tokenCount"])?;
                        let modality = d["modality"].as_str().ok_or_else(invalid_response)?;
                        if !matches!(modality, "TEXT" | "IMAGE")
                            || !seen.insert(modality)
                            || matches!(
                                key,
                                "candidatesTokensDetails" | "toolUsePromptTokensDetails"
                            ) && modality != "TEXT"
                        {
                            return Err(invalid_response());
                        }
                        let n = d["tokenCount"]
                            .as_i64()
                            .filter(|n| *n >= 0)
                            .ok_or_else(invalid_response)?;
                        sum = sum.checked_add(n).ok_or_else(invalid_response)?;
                    }
                    let aggregate = match key {
                        "promptTokensDetails" => "promptTokenCount",
                        "cacheTokensDetails" => "cachedContentTokenCount",
                        "candidatesTokensDetails" => "candidatesTokenCount",
                        _ => "toolUsePromptTokenCount",
                    };
                    let count = match usage.get(aggregate) {
                        None if aggregate != "promptTokenCount" => Some(0),
                        value => value.and_then(Value::as_i64),
                    };
                    if count != Some(sum) {
                        return Err(invalid_response());
                    }
                }
            }
            metadata(
                usage,
                "trafficType",
                &["ON_DEMAND", "PROVISIONED_THROUGHPUT"],
            )?;
            &[
                "promptTokenCount",
                "candidatesTokenCount",
                "totalTokenCount",
                "cachedContentTokenCount",
                "thoughtsTokenCount",
                "toolUsePromptTokenCount",
            ]
        }
        Native::GptOss => return Err(invalid_response()),
    };
    for key in numbers {
        if usage
            .get(*key)
            .is_some_and(|v| v.as_i64().is_none_or(|n| n < 0))
        {
            return Err(invalid_response());
        }
    }
    Ok(())
}

/// Costs outside the base-model usage object cannot silently disappear either.
pub(super) fn envelope(native: Native, body: &Value) -> AppResult<()> {
    if native == Native::Responses && body.get("tool_usage").is_some() {
        // This entrance never enables provider-hosted tools. Even a new zero
        // shape needs review; a provider may omit incomplete tool records.
        return Err(invalid_response());
    }
    Ok(())
}

#[derive(PartialEq, Eq)]
pub(super) enum GeminiFinish {
    InProgress,
    Terminal,
    Unsupported,
}

pub(super) fn gemini_finish(reason: &Value, family_contract: bool) -> GeminiFinish {
    if reason.is_null() || !family_contract && reason == "FINISH_REASON_UNSPECIFIED" {
        return GeminiFinish::InProgress;
    }
    if !family_contract
        || matches!(
            reason.as_str(),
            Some(
                "STOP"
                    | "MAX_TOKENS"
                    | "SAFETY"
                    | "RECITATION"
                    | "OTHER"
                    | "BLOCKLIST"
                    | "PROHIBITED_CONTENT"
                    | "SPII"
                    | "MALFORMED_FUNCTION_CALL"
                    | "UNEXPECTED_TOOL_CALL"
            )
        )
    {
        GeminiFinish::Terminal
    } else {
        GeminiFinish::Unsupported
    }
}

pub(super) fn gpt_oss_finished(choice: &Value) -> bool {
    choice["finish_reason"]
        .as_str()
        .is_some_and(|s| !s.is_empty())
}

/// Non-stream responses must carry terminal evidence too. A cumulative usage
/// object on a queued/in-progress response is not the final billed quantity.
pub(super) fn final_response(native: Native, body: &Value, family_contract: bool) -> AppResult<()> {
    envelope(native, body)?;
    let terminal = match native {
        Native::Responses => matches!(body["status"].as_str(), Some("completed" | "incomplete")),
        Native::Claude => {
            body["type"] == "message" && super::claude::finish(&body["stop_reason"]).is_ok()
        }
        Native::Gemini => {
            body["candidates"].as_array().is_some_and(|c| c.len() == 1)
                && gemini_finish(&body["candidates"][0]["finishReason"], family_contract)
                    == GeminiFinish::Terminal
        }
        Native::GptOss => body["choices"]
            .as_array()
            .is_some_and(|choices| choices.len() == 1 && gpt_oss_finished(&choices[0])),
    };
    if !terminal {
        return Err(invalid_response());
    }
    Ok(())
}

pub(super) fn evidence(
    native: Native,
    usage: &Value,
    c: &UsageContract,
) -> AppResult<crate::services::billing::model_usage::Evidence> {
    if !super::certification::family_contract(c) {
        return adapters::evidence(native, usage);
    }
    // Stream counters have already been normalized. In a complete JSON
    // response only explicit cache nulls denote zero. Missing keys stay absent.
    let mut normalized = std::borrow::Cow::Borrowed(usage);
    if native == Native::Claude {
        for key in CLAUDE_CACHE_COUNTERS {
            if usage.get(key).is_some_and(Value::is_null) {
                normalized.to_mut()[key] = Value::from(0);
            }
        }
    }
    let usage = normalized.as_ref();
    validate(native, usage)?;
    let mut e = adapters::evidence(native, usage).map_err(|_| invalid_response())?;
    match native {
        Native::Responses => {
            e.cache_write = usage
                .pointer("/input_tokens_details/cache_write_tokens")
                .and_then(Value::as_i64);
            if e.total.is_none() || e.reasoning.is_none() {
                return Err(invalid_response());
            }
        }
        Native::Claude => {
            e.cache_write = usage["cache_creation_input_tokens"].as_i64();
            // Aggregate billing only. The inclusive counter was checked above.
            e.reasoning = usage["output_tokens_details"]["thinking_tokens"].as_i64();
        }
        Native::Gemini => {
            if !c.bill_tool_input && e.tool_input != Some(0) {
                return Err(invalid_response());
            }
        }
        Native::GptOss => return Err(invalid_response()),
    }
    if e.input.is_none()
        || e.output.is_none()
        || e.cache_read.is_none()
        || native != Native::Gemini && e.cache_write.is_none()
    {
        return Err(invalid_response());
    }
    // A known zero sum of nonnegative writes proves each configured TTL is
    // zero. An absent aggregate or a positive sum never supplies partitions.
    if e.cache_write == Some(0) {
        for ttl in &c.cache_write_ttls {
            e.writes.entry(*ttl).or_insert(0);
        }
    }
    Ok(e)
}

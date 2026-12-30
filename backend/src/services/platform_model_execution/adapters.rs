//! Closed, stateless text/image/function adapters. No arbitrary provider fields cross
//! this boundary; native evidence is extracted before public serialization.
use crate::{
    errors::{AppError, AppResult},
    models::{
        platform_model::*,
        platform_model_tariff::{ModelTariff, UsageFamily},
    },
    services::{
        billing::model_usage::{self, Evidence},
        llm_gateway_service::LlmTranslator,
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Native {
    Gemini,
    Claude,
    Responses,
    GptOss,
}
impl Native {
    pub fn family(self) -> UsageFamily {
        match self {
            Self::Gemini => UsageFamily::Gemini,
            Self::Claude => UsageFamily::Claude,
            Self::Responses => UsageFamily::Openai,
            Self::GptOss => UsageFamily::OpenMaas,
        }
    }
    pub fn fixture(self) -> &'static str {
        match self {
            Self::Gemini => include_str!("fixtures/gemini.json"),
            Self::Claude => include_str!("fixtures/claude.json"),
            Self::Responses => include_str!("fixtures/responses.json"),
            Self::GptOss => include_str!("fixtures/gpt-oss.json"),
        }
    }
    pub fn digest(self) -> String {
        hex::encode(Sha256::digest(self.fixture().as_bytes()))
    }
}
pub(super) fn unsupported() -> AppError {
    AppError::BadRequest("unsupported_model_feature".into())
}
pub(super) fn invalid_response() -> AppError {
    AppError::BillingProviderUnavailable("model_usage_pending".into())
}

pub(super) fn google_refusal_status(status: u16) -> Option<&'static str> {
    match status {
        401 => Some("UNAUTHENTICATED"),
        403 => Some("PERMISSION_DENIED"),
        429 => Some("RESOURCE_EXHAUSTED"),
        _ => None,
    }
}

/// Only documented pre-inference error envelopes certify zero consumption.
/// A status alone (including 429 from an intermediary) is not such evidence.
pub(super) fn zero_consumption(native: Native, status: u16, body: &[u8]) -> bool {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return false;
    };
    let Some(root) = value.as_object() else {
        return false;
    };
    if root
        .keys()
        .any(|key| !matches!(key.as_str(), "error" | "type"))
        || root.get("type").is_some_and(|kind| kind != "error")
    {
        return false;
    }
    let Some(error) = value["error"].as_object() else {
        return false;
    };
    if error.keys().any(|key| {
        !matches!(
            key.as_str(),
            "code" | "status" | "message" | "details" | "type" | "param"
        )
    }) {
        return false;
    }
    let kind = value["error"]["type"].as_str();
    let code = value["error"]["code"].as_str();
    let google = value["error"]["code"].as_u64() == Some(u64::from(status))
        && google_refusal_status(status).is_some_and(|s| value["error"]["status"] == s);
    match native {
        Native::Gemini | Native::GptOss => google,
        Native::Claude => {
            google
                || matches!(
                    (status, kind),
                    (401, Some("authentication_error"))
                        | (403, Some("permission_error"))
                        | (429, Some("rate_limit_error"))
                )
        }
        Native::Responses => matches!(
            (status, code),
            (401, Some("invalid_api_key"))
                | (403, Some("permission_denied"))
                | (429, Some("rate_limit_exceeded" | "insufficient_quota"))
        ),
    }
}
fn fields(v: &Value, allowed: &[&str]) -> AppResult<()> {
    if v.as_object()
        .is_none_or(|o| o.keys().any(|k| !allowed.contains(&k.as_str())))
    {
        return Err(unsupported());
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Request {
    pub body: Value,
    pub streaming: bool,
    pub max_output: i64,
    ingress_limit: usize,
    pub(super) images: super::images::Summary,
}
impl Request {
    #[cfg(test)]
    pub fn parse(method: &http::Method, path: &str, body: Value) -> AppResult<Self> {
        let memory = Self::image_memory(
            &body,
            &uuid::Uuid::new_v4().to_string(),
            &super::images::decode_budget(),
        )?;
        Self::parse_inner(method, path, body, memory)
    }
    fn image_memory(
        body: &Value,
        person: &str,
        budget: &std::sync::Arc<super::images::DecodeBudget>,
    ) -> AppResult<Option<super::images::DecodePermit>> {
        if super::images::contains_images(body) {
            let size = super::images::json_size(body)?;
            let parts = body["messages"]
                .as_array()
                .ok_or_else(unsupported)?
                .iter()
                .filter_map(|m| m["content"].as_array())
                .flatten()
                .filter(|p| p["type"] == "image_url");
            let mut count = 0;
            let mut uri_bytes = 0;
            for part in parts {
                count += 1;
                super::images::data_uri(part)?;
                uri_bytes += part["image_url"]["url"]
                    .as_str()
                    .ok_or_else(unsupported)?
                    .len();
            }
            if count > super::images::MAX_IMAGES || size.saturating_sub(uri_bytes) > 1024 * 1024 {
                return Err(unsupported());
            }
            Ok(Some(budget.reserve(person, size)?))
        } else {
            Ok(None)
        }
    }
    /// `person` is the authenticated acting person, never a client selector or
    /// shared credential owner. Its decode slot ends before this method returns.
    /// The caller checks image readiness before invoking this CPU-bound parser.
    pub async fn parse_async(
        method: http::Method,
        path: String,
        body: Value,
        person: &str,
    ) -> AppResult<Self> {
        Self::parse_with_budget(method, path, body, person, &super::images::decode_budget()).await
    }
    async fn parse_with_budget(
        method: http::Method,
        path: String,
        body: Value,
        person: &str,
        budget: &std::sync::Arc<super::images::DecodeBudget>,
    ) -> AppResult<Self> {
        let memory = Self::image_memory(&body, person, budget)?;
        if memory.is_none() {
            return Self::parse_inner(&method, &path, body, memory);
        }
        // Acquire memory before queueing work; cancellation leaves the permit
        // with the bounded decoder until it actually exits.
        tokio::task::spawn_blocking(move || Self::parse_inner(&method, &path, body, memory))
            .await
            .map_err(|_| unsupported())?
    }
    fn parse_inner(
        method: &http::Method,
        path: &str,
        body: Value,
        _memory: Option<super::images::DecodePermit>,
    ) -> AppResult<Self> {
        if method != http::Method::POST
            || !matches!(
                path.trim_matches('/'),
                "chat/completions" | "v1/chat/completions"
            )
        {
            return Err(unsupported());
        }
        fields(
            &body,
            &[
                "model",
                "messages",
                "stream",
                "stream_options",
                "max_tokens",
                "max_completion_tokens",
                "temperature",
                "top_p",
                "tools",
                "tool_choice",
                "parallel_tool_calls",
                "n",
            ],
        )?;
        if body.get("stream").is_some_and(|v| !v.is_boolean()) {
            return Err(unsupported());
        }
        // Shared pool validation rejects lossy/unknown message, tool and option fields.
        crate::services::pool_ai_service::ChatRequest::parse(
            method,
            path,
            &serde_json::to_vec(&body).map_err(|_| unsupported())?,
        )?;
        crate::services::pool_ai_service::validate_translated_chat(&body, false)?;
        let max_output = body
            .get("max_completion_tokens")
            .or_else(|| body.get("max_tokens"))
            .and_then(Value::as_i64)
            .filter(|n| *n > 0)
            .ok_or_else(unsupported)?;
        for key in ["temperature", "top_p"] {
            if let Some(v) = body.get(key)
                && v.as_f64().is_none_or(|n| {
                    !n.is_finite() || n < 0.0 || n > if key == "top_p" { 1.0 } else { 2.0 }
                })
            {
                return Err(unsupported());
            }
        }
        let mut calls = std::collections::HashMap::new();
        let mut images = super::images::Summary::default();
        for message in body["messages"].as_array().ok_or_else(unsupported)? {
            let content = &message["content"];
            if let Some(parts) = content.as_array() {
                for part in parts {
                    match part["type"].as_str() {
                        Some("text")
                            if fields(part, &["type", "text"]).is_ok()
                                && part["text"].is_string() => {}
                        Some("image_url") if message["role"] == "user" => {
                            fields(part, &["type", "image_url"])?;
                            images.push(part)?;
                        }
                        _ => return Err(unsupported()),
                    }
                }
            } else if !content.is_null() && !content.is_string() {
                return Err(unsupported());
            }
            if let Some(tc) = message["tool_calls"].as_array() {
                for call in tc {
                    let id = call["id"].as_str().ok_or_else(unsupported)?;
                    if calls
                        .insert(
                            id.to_owned(),
                            call["function"]["name"]
                                .as_str()
                                .ok_or_else(unsupported)?
                                .to_owned(),
                        )
                        .is_some()
                    {
                        return Err(unsupported());
                    }
                }
            }
            if message["role"] == "tool"
                && !calls.contains_key(message["tool_call_id"].as_str().ok_or_else(unsupported)?)
            {
                return Err(unsupported());
            }
        }
        Ok(Self {
            streaming: body["stream"] == true,
            body,
            max_output,
            ingress_limit: super::images::MAX_REQUEST,
            images,
        })
    }
    pub fn with_ingress_limit(mut self, limit: usize) -> Self {
        self.ingress_limit = limit.min(super::images::MAX_REQUEST);
        self
    }
    pub fn has_images(&self) -> bool {
        self.images.count != 0
    }
    pub fn validate_bounds(&self, model: &PlatformModel, tariff: &ModelTariff) -> AppResult<()> {
        let b = &tariff.bounds;
        let size = serde_json::to_vec(&self.body)
            .map_err(|_| unsupported())?
            .len();
        if !model
            .capabilities
            .protocols
            .contains(&CallerProtocol::OpenaiChat)
            || self.streaming && model.capabilities.streaming != Some(true)
            || self.body.get("tools").is_some() && model.capabilities.tools != Some(true)
            || model
                .capabilities
                .context_tokens
                .is_none_or(|n| n == 0 || i64::from(n) > b.max_input_tokens)
            || model
                .capabilities
                .output_tokens
                .is_none_or(|n| self.max_output > i64::from(n))
            || self.max_output > b.max_output_tokens
            || size as i64 > b.max_request_bytes
            || size.saturating_sub(self.images.uri_bytes) > 1024 * 1024
            || size > self.ingress_limit
            || self.has_images()
                && (!model
                    .capabilities
                    .input_modalities
                    .contains(&Modality::Image)
                    || self.images.count as i64 > b.max_images)
            || b.max_response_bytes > 8 * 1024 * 1024
            || !tariff.variant.is_empty()
            || !tariff.contract.tokens
            || tariff.contract.images
            || tariff
                .contract
                .input_modalities
                .iter()
                .any(|m| *m != crate::models::platform_model_tariff::Modality::Image)
            || !tariff.contract.output_modalities.is_empty()
        {
            return Err(unsupported());
        }
        // Reserve the FULL verified native context bound, not an input-byte estimate.
        // Native endpoints enforce their context maximum; max output is sent explicitly.
        Ok(())
    }
}

pub(super) struct Prepared {
    pub native: Native,
    pub url: String,
    pub body: Value,
    pub claude_prefix: Option<super::claude::Prefix>,
}
fn vertex_base(project: &str, location: &str) -> String {
    let host = if location == "global" {
        "aiplatform.googleapis.com".into()
    } else {
        format!("{location}-aiplatform.googleapis.com")
    };
    format!("https://{host}/v1/projects/{project}/locations/{location}")
}
fn text(content: &Value) -> AppResult<String> {
    if let Some(t) = content.as_str() {
        return Ok(t.into());
    }
    if content.is_null() {
        return Ok(String::new());
    }
    let mut result = String::new();
    for part in content.as_array().ok_or_else(unsupported)? {
        result.push_str(part["text"].as_str().ok_or_else(unsupported)?);
    }
    Ok(result)
}
fn gemini_request(
    request: &Request,
    signatures: &super::signatures::Signatures,
) -> AppResult<Value> {
    if request.body.get("parallel_tool_calls").is_some() {
        return Err(unsupported());
    }
    let mut system = vec![];
    let mut contents: Vec<Value> = vec![];
    let mut names = std::collections::HashMap::new();
    for message in request.body["messages"]
        .as_array()
        .ok_or_else(unsupported)?
    {
        let role = message["role"].as_str().ok_or_else(unsupported)?;
        let multipart = role == "user"
            && message["content"]
                .as_array()
                .is_some_and(|parts| parts.iter().any(|p| p["type"] == "image_url"));
        let t = if multipart {
            String::new()
        } else {
            text(&message["content"])?
        };
        if matches!(role, "system" | "developer") {
            system.push(json!({"text":t}));
            continue;
        }
        let mut parts = vec![];
        if role == "tool" {
            let name = names
                .get(message["tool_call_id"].as_str().ok_or_else(unsupported)?)
                .ok_or_else(unsupported)?;
            parts.push(json!({"functionResponse":{"name":name,"response":{"result":t}}}));
        } else if multipart {
            for part in message["content"].as_array().ok_or_else(unsupported)? {
                if part["type"] == "text" {
                    parts.push(json!({"text":part["text"]}));
                } else {
                    let (mime, data) = super::images::data_uri(part)?;
                    parts.push(json!({"inlineData":{"mimeType":mime,"data":data}}));
                }
            }
        } else if !t.is_empty() {
            parts.push(json!({"text":t}));
        }
        if let Some(calls) = message["tool_calls"].as_array() {
            for call in calls {
                let name = call["function"]["name"].as_str().ok_or_else(unsupported)?;
                let id = call["id"].as_str().ok_or_else(unsupported)?;
                names.insert(id, name);
                let args: Value = serde_json::from_str(
                    call["function"]["arguments"]
                        .as_str()
                        .ok_or_else(unsupported)?,
                )
                .map_err(|_| unsupported())?;
                let mut part = json!({"functionCall":{"name":name,"args":args}});
                if let Some(signature) = signatures.get(id) {
                    part["thoughtSignature"] = json!(signature);
                }
                parts.push(part);
            }
        }
        if parts.is_empty() {
            return Err(unsupported());
        }
        // Chat carries one message per tool result. Vertex expects the results
        // of parallel calls together in one user content, in their given order.
        if role == "tool"
            && let Some(previous) = contents.last_mut()
            && previous["parts"][0].get("functionResponse").is_some()
        {
            previous["parts"]
                .as_array_mut()
                .ok_or_else(unsupported)?
                .extend(parts);
            continue;
        }
        contents.push(
            json!({"role": if role == "assistant" { "model" } else { "user" },"parts":parts}),
        );
    }
    let mut generation = json!({"maxOutputTokens":request.max_output,"candidateCount":1});
    if let Some(t) = request.body.get("temperature") {
        generation["temperature"] = t.clone();
    }
    if let Some(t) = request.body.get("top_p") {
        generation["topP"] = t.clone();
    }
    let mut body = json!({"contents":contents,"generationConfig":generation});
    if !system.is_empty() {
        body["systemInstruction"] = json!({"parts":system});
    }
    if let Some(tools) = request.body["tools"].as_array() {
        let mut declarations = vec![];
        for tool in tools {
            let f = &tool["function"];
            if f.get("strict").is_some() {
                return Err(unsupported());
            }
            let mut declaration = json!({"name":f["name"],"parametersJsonSchema":f.get("parameters").cloned().unwrap_or(json!({"type":"object"}))});
            if let Some(d) = f.get("description") {
                declaration["description"] = d.clone();
            }
            declarations.push(declaration);
        }
        body["tools"] = json!([{"functionDeclarations":declarations}]);
    }
    if let Some(choice) = request.body.get("tool_choice") {
        body["toolConfig"] = json!({"functionCallingConfig":match choice.as_str() {
            Some("auto") => json!({"mode":"AUTO"}), Some("none") => json!({"mode":"NONE"}), Some("required") => json!({"mode":"ANY"}),
            _ => json!({"mode":"ANY","allowedFunctionNames":[choice["function"]["name"]]}),
        }});
    }
    Ok(body)
}
pub(super) fn prepare(
    model: &PlatformModel,
    route: &ModelRoute,
    tariff: &ModelTariff,
    request: &Request,
) -> AppResult<Prepared> {
    prepare_with_signatures(model, route, tariff, request, &Default::default())
}

pub(super) fn prepare_with_signatures(
    model: &PlatformModel,
    route: &ModelRoute,
    tariff: &ModelTariff,
    request: &Request,
    signatures: &super::signatures::Signatures,
) -> AppResult<Prepared> {
    crate::services::platform_model_service::validate_route(model, route)?;
    request.validate_bounds(model, tariff)?;
    let (native, url, native_model) = match &route.target {
        RouteTarget::VertexPublisher {
            publisher,
            project,
            location,
            native_model,
        } => {
            let (native, publisher, operation) = match publisher {
                VertexPublisher::Google => (
                    Native::Gemini,
                    "google",
                    if request.streaming {
                        "streamGenerateContent?alt=sse"
                    } else {
                        "generateContent"
                    },
                ),
                VertexPublisher::Anthropic => (
                    Native::Claude,
                    "anthropic",
                    if request.streaming {
                        "streamRawPredict"
                    } else {
                        "rawPredict"
                    },
                ),
            };
            (
                native,
                format!(
                    "{}/publishers/{publisher}/models/{native_model}:{operation}",
                    vertex_base(project, location)
                ),
                native_model.clone(),
            )
        }
        RouteTarget::VertexOpenapiMaas {
            project,
            location,
            publisher,
            native_model,
        } => {
            // This is the certified MaaS mapping, not a generic compatibility guess.
            if publisher != "openai"
                || native_model != "gpt-oss-120b-maas"
                || tariff.contract.cache_read
                || tariff.contract.split_reasoning
                || !tariff.contract.cache_write_ttls.is_empty()
                || request.body.get("parallel_tool_calls").is_some()
            {
                return Err(unsupported());
            }
            (
                Native::GptOss,
                format!(
                    "{}/endpoints/openapi/chat/completions",
                    vertex_base(project, location)
                ),
                format!("{publisher}/{native_model}"),
            )
        }
        RouteTarget::DirectProvider {
            provider: DirectProvider::Openai,
            native_model,
        } => (
            Native::Responses,
            "https://api.openai.com/v1/responses".into(),
            native_model.clone(),
        ),
        RouteTarget::DirectProvider {
            provider: DirectProvider::Anthropic,
            native_model,
        } => (
            Native::Claude,
            "https://api.anthropic.com/v1/messages".into(),
            native_model.clone(),
        ),
    };
    super::certification::certify(native, &route.target, tariff, request.has_images())?;
    super::certification::request_limits(native, &request.images)?;
    let mut claude_prefix = None;
    let mut body = match native {
        Native::Gemini => gemini_request(request, signatures)?,
        Native::Claude => {
            let mut body = crate::services::pool_ai_service::anthropic_request(&request.body)?;
            super::claude::prepare_request(&native_model, &mut body)?;
            if super::certification::family_contract(&tariff.contract) {
                claude_prefix = Some(super::claude::restore(
                    &mut body,
                    &request.body,
                    route,
                    signatures,
                )?);
            } else {
                for message in body["messages"].as_array_mut().ok_or_else(unsupported)? {
                    super::claude::omit_blank_text(&mut message["content"])?;
                }
            }
            body["max_tokens"] = json!(request.max_output);
            if matches!(route.target, RouteTarget::VertexPublisher { .. }) {
                body.as_object_mut()
                    .ok_or_else(unsupported)?
                    .remove("model");
                body["anthropic_version"] = json!("vertex-2023-10-16");
            } else {
                body["model"] = json!(native_model);
            }
            body
        }
        Native::Responses => {
            // The Responses API documents a minimum of 16 output tokens.
            // Refuse locally before admission rather than create an uncertain
            // hold for a predictably invalid provider request.
            if request.max_output < 16 {
                return Err(unsupported());
            }
            let mut body = crate::services::chatgpt_translator::ChatgptTranslator
                .translate_request("chat/completions", &request.body)?
                .body;
            body["model"] = json!(native_model);
            body["max_output_tokens"] = json!(request.max_output);
            body["store"] = json!(false);
            body
        }
        Native::GptOss => {
            let mut body = request.body.clone();
            body["model"] = json!(native_model);
            body.as_object_mut()
                .ok_or_else(unsupported)?
                .remove("max_completion_tokens");
            body["max_tokens"] = json!(request.max_output);
            // Google's documented SSE contract provides terminal usage without
            // the OpenAI-only include_usage option. Never infer compatibility.
            body.as_object_mut().unwrap().remove("stream_options");
            body
        }
    };
    if native != Native::Gemini {
        body["stream"] = json!(request.streaming);
    }
    if serde_json::to_vec(&body).map_err(|_| unsupported())?.len() as i64
        > tariff
            .bounds
            .max_request_bytes
            .min(request.ingress_limit as i64)
    {
        return Err(unsupported());
    }
    Ok(Prepared {
        native,
        url,
        body,
        claude_prefix,
    })
}

// Keep only the three certified counters per GPT-OSS observation. A read
// can contain many corrections, but only its final state needs a stored vector.
pub(super) struct GptOssUsage {
    input: i64,
    output: i64,
    total: i64,
}

impl GptOssUsage {
    pub(super) fn parse(usage: &Value) -> AppResult<Self> {
        fields(
            usage,
            &["prompt_tokens", "completion_tokens", "total_tokens"],
        )
        .map_err(|_| invalid_response())?;
        let count = |key: &str| {
            usage[key]
                .as_i64()
                .filter(|n| *n >= 0)
                .ok_or_else(invalid_response)
        };
        Ok(Self {
            input: count("prompt_tokens")?,
            output: count("completion_tokens")?,
            total: count("total_tokens")?,
        })
    }

    pub(super) fn evidence(self) -> Evidence {
        Evidence {
            input: Some(self.input),
            output: Some(self.output),
            total: Some(self.total),
            cache_write: Some(0),
            requests: Some(1),
            ..Default::default()
        }
    }
}

pub(super) fn evidence(native: Native, usage: &Value) -> AppResult<Evidence> {
    if !usage.is_object() {
        return Err(invalid_response());
    }
    if native == Native::GptOss {
        return Ok(GptOssUsage::parse(usage)?.evidence());
    }
    let mut e = if native == Native::Gemini {
        let mut e =
            model_usage::parse_usage(native.family(), usage).map_err(|_| invalid_response())?;
        // ProtoJSON omits zero scalars. Prompt and total anchor the final
        // snapshot, and cached tokens are a subset of prompt tokens.
        let prompt = e.input.ok_or_else(invalid_response)?;
        let total = e.total.ok_or_else(invalid_response)?;
        let candidates = *e.output.get_or_insert(0);
        let thoughts = *e.reasoning.get_or_insert(0);
        let tool = *e.tool_input.get_or_insert(0);
        let cached = *e.cache_read.get_or_insert(0);
        if cached > prompt
            || prompt
                .checked_add(candidates)
                .and_then(|n| n.checked_add(thoughts))
                .and_then(|n| n.checked_add(tool))
                != Some(total)
        {
            return Err(invalid_response());
        }
        // parse_usage already proved each supplied modality array sums exactly
        // to its aggregate. A complete all-text partition proves image zero;
        // an absent array still supplies no such evidence.
        if usage.get("promptTokensDetails").is_some() && e.input_image.is_none() {
            e.input_image = Some(0);
        }
        if usage.get("cacheTokensDetails").is_some() && e.cached_image.is_none() {
            e.cached_image = Some(0);
        }
        e
    } else {
        model_usage::parse_usage(native.family(), usage)?
    };
    // No adapter accepts cache-creation directives.
    if e.cache_write.is_none() {
        e.cache_write = Some(0);
    }
    e.requests = Some(1);
    Ok(e)
}

/// Public transport is always an allowlisted Chat response, never native JSON.
pub(super) struct Output {
    pub text: String,
    pub calls: Vec<Value>,
    pub signatures: super::signatures::Signatures,
    pub claude_turn: Option<super::claude::Turn>,
    pub finish: &'static str,
}
pub(super) fn gemini_call_signature(
    part: &Value,
    family_contract: bool,
) -> AppResult<Option<&str>> {
    let Some(signature) = part.get("thoughtSignature") else {
        return Ok(None);
    };
    if part["functionCall"].is_object() && part.get("text").is_none() && part["thought"] != true {
        return signature
            .as_str()
            .filter(|s| !s.is_empty())
            .map(Some)
            .ok_or_else(invalid_response);
    }
    if family_contract && part.get("functionCall").is_none() && part["text"].is_string() {
        return Ok(None);
    }
    Err(invalid_response())
}

pub(super) fn output_contract(
    native: Native,
    body: &Value,
    request_id: &str,
    contract: &crate::models::platform_model_tariff::UsageContract,
) -> AppResult<Output> {
    let family_contract = super::certification::family_contract(contract);
    output(native, body, request_id, family_contract)
}

pub(super) fn output(
    native: Native,
    body: &Value,
    request_id: &str,
    family_contract: bool,
) -> AppResult<Output> {
    let mut out = Output {
        text: String::new(),
        calls: vec![],
        signatures: Default::default(),
        claude_turn: None,
        finish: "stop",
    };
    let mut call = |name: &Value, args: Value, signature: Option<&str>| -> AppResult<()> {
        let name = name
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(invalid_response)?;
        let id = format!("call_{request_id}_{}", out.calls.len());
        if let Some(value) = signature {
            out.signatures.insert(id.clone(), value.to_owned());
        }
        out.calls.push(json!({
            "id": id,
            "type": "function",
            "function": {
                "name": name,
                "arguments": serde_json::to_string(&args).map_err(|_| invalid_response())?,
            },
        }));
        Ok(())
    };
    match native {
        Native::Claude => {
            if body["type"] != "message" {
                return Err(invalid_response());
            }
            out.finish = super::claude::finish(&body["stop_reason"])?;
            if body["stop_reason"] == "schema_enforcement_failed" {
                return Ok(out);
            }
            let parts = body["content"].as_array().ok_or_else(invalid_response)?;
            let mut thinking = false;
            for p in parts {
                match p["type"].as_str() {
                    Some("text") => out
                        .text
                        .push_str(p["text"].as_str().ok_or_else(invalid_response)?),
                    Some("thinking" | "redacted_thinking") if family_contract => thinking = true,
                    Some(kind)
                        if body["stop_reason"] == "pause_turn"
                            && super::claude::server_block(kind) => {}
                    // Never execute partial or refused tools.
                    Some("tool_use") if matches!(out.finish, "content_filter" | "length") => {}
                    Some("tool_use") if out.finish == "tool_calls" && p["input"].is_object() => {
                        call(&p["name"], p["input"].clone(), None)?
                    }
                    _ => return Err(invalid_response()),
                }
            }
            if out.finish == "tool_calls" && out.calls.is_empty() {
                return Err(invalid_response());
            }
            if thinking && !out.calls.is_empty() {
                out.claude_turn = Some(super::claude::Turn::capture(parts, &out)?);
            }
        }
        Native::Responses => {
            out.finish = match body["status"].as_str() {
                Some("completed") => "stop",
                Some("incomplete")
                    if body.pointer("/incomplete_details/reason")
                        == Some(&json!("max_output_tokens")) =>
                {
                    "length"
                }
                _ => return Err(invalid_response()),
            };
            for item in body["output"].as_array().ok_or_else(invalid_response)? {
                match item["type"].as_str() {
                    Some("message") => {
                        for p in item["content"].as_array().ok_or_else(invalid_response)? {
                            if p["type"] != "output_text" {
                                return Err(invalid_response());
                            }
                            out.text
                                .push_str(p["text"].as_str().ok_or_else(invalid_response)?);
                        }
                    }
                    Some("function_call") => {
                        let args: Value = serde_json::from_str(
                            item["arguments"].as_str().ok_or_else(invalid_response)?,
                        )
                        .map_err(|_| invalid_response())?;
                        call(&item["name"], args, None)?;
                    }
                    Some("reasoning") => { /* Never emit provider continuation/signature state. */ }
                    _ => return Err(invalid_response()),
                }
            }
        }
        Native::Gemini => {
            let candidates = body["candidates"]
                .as_array()
                .filter(|v| v.len() == 1)
                .ok_or_else(invalid_response)?;
            let c = &candidates[0];
            out.finish = match c["finishReason"].as_str() {
                Some("STOP") => "stop",
                Some("MAX_TOKENS") => "length",
                Some("SAFETY" | "RECITATION") => "content_filter",
                _ => return Err(invalid_response()),
            };
            for p in c["content"]["parts"]
                .as_array()
                .ok_or_else(invalid_response)?
            {
                let signature = gemini_call_signature(p, family_contract)?;
                if p["thought"] == true {
                    continue;
                }
                if let Some(t) = p["text"].as_str() {
                    out.text.push_str(t);
                } else if let Some(f) = p.get("functionCall") {
                    call(&f["name"], f["args"].clone(), signature)?;
                } else {
                    return Err(invalid_response());
                }
            }
        }
        Native::GptOss => {
            let choices = body["choices"]
                .as_array()
                .filter(|v| v.len() == 1)
                .ok_or_else(invalid_response)?;
            out.finish = match choices[0]["finish_reason"].as_str() {
                Some("stop") => "stop",
                Some("length") => "length",
                Some("tool_calls") => "tool_calls",
                Some("content_filter") => "content_filter",
                _ => return Err(invalid_response()),
            };
            let message = &choices[0]["message"];
            if let Some(t) = message["content"].as_str() {
                out.text.push_str(t);
            }
            if let Some(calls) = message["tool_calls"].as_array() {
                for c in calls {
                    if c["type"] != "function" {
                        return Err(invalid_response());
                    }
                    let args: Value = serde_json::from_str(
                        c["function"]["arguments"]
                            .as_str()
                            .ok_or_else(invalid_response)?,
                    )
                    .map_err(|_| invalid_response())?;
                    call(&c["function"]["name"], args, None)?;
                }
            }
        }
    }
    if !out.calls.is_empty() && out.finish == "stop" {
        out.finish = "tool_calls";
    }
    Ok(out)
}
pub(super) fn public_json(out: Output, model: &str, request_id: &str, usage: Value) -> Value {
    let mut message = json!({"role":"assistant","content":out.text});
    if !out.calls.is_empty() {
        message["tool_calls"] = json!(out.calls);
    }
    json!({
        "id": format!("chatcmpl-{request_id}"),
        "object": "chat.completion",
        "created": chrono::Utc::now().timestamp(),
        "model": model,
        "choices": [{"index": 0, "message": message, "finish_reason": out.finish}],
        "usage": usage,
    })
}
pub(super) fn chunk(delta: Value, finish: Option<&str>, model: &str, id: &str) -> bytes::Bytes {
    bytes::Bytes::from(format!(
        "data: {}\n\n",
        json!({
            "id": format!("chatcmpl-{id}"),
            "object": "chat.completion.chunk",
            "created": chrono::Utc::now().timestamp(),
            "model": model,
            "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
        })
    ))
}

#[cfg(test)]
#[path = "decode_tests.rs"]
mod decode_tests;

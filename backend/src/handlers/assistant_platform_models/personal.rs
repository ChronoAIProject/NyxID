use super::*;
use crate::models::downstream_service::InferenceWireProtocol as Wire;
use crate::services::{assistant_platform_model::own, pool_ai_service as ai};

fn prepare(bound: &own::Bound, mut request: execution::Request) -> AppResult<ai::PreparedChat> {
    let d = &bound.declaration;
    if request.max_output > i64::from(d.output)
        || (!d.tools && request.body.get("tools").is_some())
        || (!d.images && request.has_images())
        || (d.protocol == Wire::OpenaiResponses && request.max_output < 16)
    {
        return Err(adapter::unavailable());
    }
    // The bridge requires final usage on every step, including compaction.
    // Some Chat-compatible providers omit it on streams.
    request.body["stream"] = json!(false);
    let object = request
        .body
        .as_object_mut()
        .ok_or_else(adapter::unavailable)?;
    object.remove("stream_options");
    object.remove("max_completion_tokens");
    if bound.is_chatgpt() {
        // The bridge budget was checked above. Codex rejects every output
        // limit field. Keep the ordinary pool adapter's strict limit policy.
        object.remove("max_tokens");
        object.remove("temperature");
        object.remove("top_p");
    } else {
        object.insert("max_tokens".into(), json!(request.max_output));
    }
    let chat = ai::ChatRequest::parse(
        &Method::POST,
        "chat/completions",
        &serde_json::to_vec(&request.body).map_err(|_| adapter::unavailable())?,
    )?;
    let mut prepared = ai::plan_protocol(
        d.protocol,
        &bound.url,
        bound.catalog.as_deref(),
        &bound.native,
        &chat,
    )?
    .prepare(&chat)?;
    if d.protocol == Wire::OpenaiResponses {
        let mut body: Value =
            serde_json::from_slice(&prepared.body).map_err(|_| adapter::unavailable())?;
        body["store"] = Value::Bool(false);
        prepared.body = serde_json::to_vec(&body)
            .map_err(|_| adapter::unavailable())?
            .into();
    }
    Ok(prepared)
}

fn project(model: &str, streaming: bool, bytes: &[u8]) -> AppResult<Response> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| adapter::unavailable())?;
    let usage = &value["usage"];
    let input = usage["prompt_tokens"]
        .as_u64()
        .ok_or_else(adapter::unavailable)?;
    let output = usage["completion_tokens"]
        .as_u64()
        .ok_or_else(adapter::unavailable)?;
    let total = input.checked_add(output).ok_or_else(adapter::unavailable)?;
    if value.get("error").is_some()
        || usage
            .get("total_tokens")
            .is_some_and(|n| n.as_u64() != Some(total))
        || value["choices"].as_array().is_none_or(|a| a.len() != 1)
    {
        return Err(adapter::unavailable());
    }
    let choice = &value["choices"][0];
    let finish = choice["finish_reason"]
        .as_str()
        .filter(|s| matches!(*s, "stop" | "length" | "tool_calls"))
        .ok_or_else(adapter::unavailable)?;
    let msg = &choice["message"];
    let mut message = json!({"role":"assistant","content":msg["content"].as_str()});
    if let Some(calls) = msg["tool_calls"].as_array() {
        message["tool_calls"]=Value::Array(calls.iter().enumerate().map(|(index,c)|{
            let mut tool=json!({"type":"function","id":c["id"],"function":{"name":c["function"]["name"],"arguments":c["function"]["arguments"]}});
            if streaming {tool["index"]=json!(index);}
            tool
        }).collect());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let usage = json!({"prompt_tokens":input,"completion_tokens":output,"total_tokens":total});
    if !streaming {
        return Ok(Json(json!({"id":id,"model":model,"object":"chat.completion","choices":[{"index":0,"message":message,"finish_reason":finish}],"usage":usage})).into_response());
    }
    let delta = json!({"id":id,"model":model,"object":"chat.completion.chunk","choices":[{"index":0,"delta":message,"finish_reason":finish}]});
    let counts =
        json!({"id":id,"model":model,"object":"chat.completion.chunk","choices":[],"usage":usage});
    Ok((
        [
            (http::header::CONTENT_TYPE, "text/event-stream"),
            (http::header::CACHE_CONTROL, "no-store"),
        ],
        format!("data: {delta}\n\ndata: {counts}\n\ndata: [DONE]\n\n"),
    )
        .into_response())
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn execute(
    state: &AppState,
    auth: &AuthUser,
    admission: &adapter::Admission,
    occurrence: &str,
    request: execution::Request,
    body: bytes::Bytes,
    headers: HeaderMap,
    cancel: CancellationToken,
) -> AppResult<Response> {
    let raw = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .or_else(|| headers.get("x-api-key").and_then(|h| h.to_str().ok()))
        .ok_or_else(adapter::unavailable)?;
    let (actor, key, child) =
        crate::services::key_service::validate_api_key(&state.db, raw).await?;
    if child.is_some() || key.id != admission.api_key_id || actor != admission.user_id {
        return Err(adapter::unavailable());
    }
    let bound = own::resolve(&state.db, &actor, &admission.model).await?;
    let proof = own::Dispatch {
        handle: admission.handle.clone(),
        images: adapter::image_digests(&request.body)?,
        bound,
    };
    let streaming = request.streaming;
    let prepared = prepare(&proof.bound, request).map_err(|_| adapter::unavailable())?;
    if prepared.body.len() > state.config.proxy_max_body_size {
        return Err(adapter::unavailable());
    }
    proof.revalidate(state, auth).await?;
    adapter::claim_occurrence(&state.db, admission, occurrence, &body).await?;
    let mut builder = Request::builder()
        .method(Method::POST)
        .uri(format!(
            "/{}?_nyxid_via={}",
            prepared.path, proof.bound.connection
        ))
        .header("content-type", "application/json")
        .header("accept-encoding", "identity");
    if !proof.bound.is_chatgpt() {
        builder = builder.header("accept", "application/json");
    }
    for (name, value) in &prepared.headers {
        builder = builder.header(name, value);
    }
    let mut req = builder
        .body(Body::from(prepared.body.clone()))
        .map_err(|_| adapter::unavailable())?;
    req.extensions_mut().insert(adapter::CAPABILITY_POLICY);
    req.extensions_mut().insert(proof.clone());
    if let Some(started_at) = crate::mw::request_trace::current_exchange_start() {
        req.extensions_mut()
            .insert(crate::handlers::proxy::ProxyExchangeStartedAt(started_at));
    }
    let work = async {
        let mut resolved = String::new();
        let response = crate::handlers::proxy::proxy_request_by_slug_boxed(
            state,
            auth,
            &proof.bound.slug,
            &prepared.path,
            req,
            &mut resolved,
        )
        .await?;
        if !response.status().is_success() {
            return Err(adapter::unavailable());
        }
        let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .map_err(|_| adapter::unavailable())?;
        let mut translator =
            ai::ResponseAdapter::new(&prepared).with_native_streaming(proof.bound.is_chatgpt());
        translator
            .push(&bytes)
            .map_err(|_| adapter::unavailable())?;
        let translated = translator.finish().map_err(|_| adapter::unavailable())?;
        proof.revalidate(state, auth).await?;
        project(
            &admission.model,
            streaming,
            translated.first().ok_or_else(adapter::unavailable)?,
        )
    };
    tokio::select! {
        biased;
        _=cancel.cancelled()=>Err(AppError::ClientDisconnected),
        result=Box::pin(work)=>result.map_err(|e| match e {
            AppError::AssistantTurnRequired|AppError::ClientDisconnected|AppError::InsufficientCredits=>e,
            _=>adapter::unavailable()
        }),
    }
}

//! Webhook handler for incoming platform messages (unauthenticated).
//!
//! Each channel bot has a unique webhook URL. The platform (e.g. Telegram,
//! Discord, Lark, Feishu) posts updates to this endpoint. The handler
//! verifies the signature, routes the message to the correct agent, and
//! forwards it via the agent's callback URL.
//!
//! Agent replies flow back asynchronously via POST /api/v1/channel-relay/reply
//! (synchronous 200+body replies are not supported per ADR-013 / NyxID#221).

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use mongodb::bson::doc;

use crate::AppState;
use crate::handlers::channel_bots::resolve_adapter;
#[cfg(test)]
use crate::models::api_key::COLLECTION_NAME as API_KEYS;
use crate::services::channel_bot_service;
use crate::services::channel_inbound_diagnostics::{self as inbound_diagnostics, Outcome};

use crate::errors::AppError;
use crate::services::channel_inbound_service::{InboundDeps as WebhookHandlerDeps, WebhookBatch};

fn retry() -> axum::response::Response {
    (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "1")]).into_response()
}

fn refusal_status(error: &(dyn std::error::Error + Send + Sync + 'static)) -> StatusCode {
    if error.is::<crate::services::channel_forwarding::Failed>() {
        return StatusCode::BAD_GATEWAY;
    }
    match error.downcast_ref::<AppError>() {
        Some(AppError::ChannelWebhookVerificationFailed(_)) => StatusCode::UNAUTHORIZED,
        Some(AppError::BadRequest(_)) => StatusCode::BAD_REQUEST,
        Some(error) if crate::services::channel_billing_service::blocks_channel(error) => {
            StatusCode::OK
        }
        Some(
            AppError::ValidationError(_)
            | AppError::ChannelBotNotFound(_)
            | AppError::ChannelBotInactive(_)
            | AppError::ChannelMediaUnsupported
            | AppError::Forbidden(_)
            | AppError::ChannelConversationNotReachable(_),
        ) => StatusCode::OK,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

// Only enqueue after deciding to reject. The tracked worker flushes the
// throttled counter after releasing the HTTP waiter.
fn count_rejection(
    batch: &mut WebhookBatch,
    db: &mongodb::Database,
    platform: &str,
    reason: &'static str,
) {
    let db = db.clone();
    let platform = platform.to_owned();
    batch.defer(async move {
        crate::services::channel_bot_health::record_webhook_rejection(&db, &platform, reason).await;
    });
}

fn failure(error: &(dyn std::error::Error + Send + Sync + 'static)) -> axum::response::Response {
    match refusal_status(error) {
        StatusCode::SERVICE_UNAVAILABLE => retry(),
        status => status.into_response(),
    }
}

/// Only the waiter times out. A disconnected platform cannot cancel a commit
/// or discard earlier successful members of the same batch.
async fn receive<F>(platform: String, admit: F) -> axum::response::Response
where
    F: for<'a> FnOnce(
            &'a mut WebhookBatch,
        ) -> futures::future::BoxFuture<'a, axum::response::Response>
        + Send
        + 'static,
{
    let start = tokio::time::Instant::now();
    let deadline = start + ADMISSION_BUDGET;
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let work = async move {
        let mut batch = WebhookBatch::default();
        let answer = admit(&mut batch).await;
        let _ = sender.send((answer, batch.forward.take()));
        #[cfg(test)]
        if matches!(
            crate::services::channel_inbound_service::WEBHOOK_TEST.try_with(Clone::clone),
            Ok(crate::services::channel_inbound_service::WebhookTest::Stop)
        ) {
            return;
        }
        batch.dispatch().await;
        #[cfg(test)]
        if let Ok(crate::services::channel_inbound_service::WebhookTest::Drained(done)) =
            crate::services::channel_inbound_service::WEBHOOK_TEST.try_with(Clone::clone)
        {
            done.notify_one();
        }
    };
    #[cfg(test)]
    let work = {
        use crate::services::channel_inbound_service::WEBHOOK_TEST;
        let fault = WEBHOOK_TEST.try_with(Clone::clone).ok();
        let graph = crate::services::channel_adapters::meta::test_graph_base();
        async move {
            let work = async move {
                match fault {
                    Some(f) => WEBHOOK_TEST.scope(f, work).await,
                    None => work.await,
                }
            };
            match graph {
                Some(base) => {
                    crate::services::channel_adapters::meta::with_test_graph_base(base, work).await
                }
                None => work.await,
            }
        }
    };
    crate::services::platform_native_reply_service::spawn_in_native_scope(work);
    let Ok(Ok((response, forward))) = tokio::time::timeout_at(deadline, receiver).await else {
        tracing::warn!(
            platform,
            reason = "admission_unconfirmed",
            "Channel webhook refused"
        );
        return retry();
    };
    // timeout_at may poll a ready receiver after the deadline on a busy executor.
    if tokio::time::Instant::now() >= deadline {
        tracing::warn!(
            platform,
            reason = "admission_timeout",
            "Channel webhook refused"
        );
        return retry();
    }
    if !response.status().is_success() {
        tracing::warn!(
            platform,
            reason = response.status().as_str(),
            "Channel webhook refused"
        );
        return response;
    }
    // Only an already admitted Lark/Feishu request can wait longer, for
    // the independent raw receiver. Neither timeout cancels the worker.
    if let Some(forward) = forward {
        let until = start + std::time::Duration::from_millis(2650);
        if !matches!(
            tokio::time::timeout_at(until, forward).await,
            Ok(Ok(Ok(())))
        ) {
            return StatusCode::BAD_GATEWAY.into_response();
        }
    }
    response
}

const ADMISSION_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

// ---------------------------------------------------------------------------
// Adapter-driven webhook handlers
// ---------------------------------------------------------------------------

type ManagerProducers =
    std::sync::Arc<crate::services::platform_manager_contract::PlatformManagerProducers>;

pub async fn channel_webhook_with_runtime(
    State(state): State<AppState>,
    Path((platform, bot_id)): Path<(String, String)>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    producers: Option<axum::Extension<ManagerProducers>>,
    body: Bytes,
) -> axum::response::Response {
    channel_webhook_with_producers(
        State(state),
        Path((platform, bot_id)),
        uri,
        headers,
        body,
        "https://api.telegram.org",
        producers.map(|axum::Extension(value)| value),
    )
    .await
}

#[cfg(test)]
pub async fn channel_webhook(
    State(state): State<AppState>,
    Path((platform, bot_id)): Path<(String, String)>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> axum::response::Response {
    channel_webhook_with_api(
        State(state),
        Path((platform, bot_id)),
        uri,
        headers,
        body,
        "https://api.telegram.org",
    )
    .await
}

#[cfg(test)]
pub(crate) async fn channel_webhook_with_api(
    State(state): State<AppState>,
    Path((platform, bot_id)): Path<(String, String)>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
    telegram_api_base: &str,
) -> axum::response::Response {
    channel_webhook_with_producers(
        State(state),
        Path((platform, bot_id)),
        uri,
        headers,
        body,
        telegram_api_base,
        None,
    )
    .await
}

pub(crate) async fn channel_webhook_with_producers(
    State(state): State<AppState>,
    Path((platform, bot_id)): Path<(String, String)>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
    telegram_api_base: &str,
    producers: Option<ManagerProducers>,
) -> axum::response::Response {
    use crate::services::channel_platform::WebhookPolicy;
    let Ok(adapter) = resolve_adapter(&platform, &state.token_exchange_cache) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !adapter.registration().enabled || !adapter.registration().webhook_ingestion {
        return StatusCode::NOT_FOUND.into_response();
    }
    let policy = adapter.webhook_policy(&body);
    if matches!(policy, WebhookPolicy::RetryAwareInline) {
        let Ok(axum::extract::Query(query)) =
            axum::extract::Query::<std::collections::HashMap<String, String>>::try_from_uri(&uri)
        else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        let context = crate::services::channel_retry_ingress::IngressContext {
            db: &state.db,
            config: &state.config,
            jwt_keys: &state.jwt_keys,
            encryption_keys: &state.encryption_keys,
            rate_limiter: &state.per_channel_event_limiter,
        };
        return match tokio::time::timeout(
            std::time::Duration::from_secs(25),
            adapter.retryable_webhook(&context, &bot_id, &headers, &query, &body),
        )
        .await
        .unwrap_or_else(|_| Err(crate::services::channel_retry_ingress::retry_later()))
        {
            Ok(Some(challenge)) => (
                [(axum::http::header::CONTENT_TYPE, "text/plain")],
                challenge,
            )
                .into_response(),
            Ok(None) => StatusCode::OK.into_response(),
            Err(error) => {
                // Never return 422: Aurinko interprets it as unsubscribe.
                let status = match error {
                    crate::errors::AppError::ChannelWebhookVerificationFailed(_) => {
                        StatusCode::UNAUTHORIZED
                    }
                    crate::errors::AppError::BadRequest(_)
                    | crate::errors::AppError::ValidationError(_) => StatusCode::BAD_REQUEST,
                    _ => StatusCode::SERVICE_UNAVAILABLE,
                };
                (status, [("retry-after", "10")]).into_response()
            }
        };
    }
    let telegram_api_base = telegram_api_base.to_owned();
    receive(platform.clone(), move |batch| {
        Box::pin(admit_bot(
            state,
            platform,
            bot_id,
            headers,
            body,
            telegram_api_base,
            producers,
            adapter,
            policy,
            batch,
        ))
    })
    .await
}

#[allow(clippy::too_many_arguments)]
async fn admit_bot(
    state: AppState,
    platform: String,
    bot_id: String,
    headers: HeaderMap,
    body: Bytes,
    telegram_api_base: String,
    producers: Option<ManagerProducers>,
    adapter: Box<dyn crate::services::channel_platform::PlatformAdapter>,
    policy: crate::services::channel_platform::WebhookPolicy,
    batch: &mut WebhookBatch,
) -> axum::response::Response {
    use crate::services::channel_platform::WebhookPolicy;
    if matches!(platform.as_str(), "telegram" | "telegram-new") {
        match crate::services::platform_runtime_service::managed(&state.db, &bot_id).await {
            Ok(true) => {
                let bot = match channel_bot_service::get_bot(&state.db, &bot_id).await {
                    Ok(bot) => bot,
                    Err(error) => {
                        return super::telegram_new::native_dispatch_status(&error).into_response();
                    }
                };
                if bot.platform != platform || !bot.is_active {
                    return StatusCode::OK.into_response();
                }
                if adapter
                    .verify_webhook(&bot, None, &headers, &body)
                    .await
                    .is_err()
                {
                    return StatusCode::UNAUTHORIZED.into_response();
                }
                let Ok(update) = serde_json::from_slice::<serde_json::Value>(&body) else {
                    inbound_diagnostics::invalid_payload(&state.db, &bot).await;
                    return StatusCode::OK.into_response();
                };
                let api = crate::services::telegram_new_api::TelegramApi {
                    http: &state.http_client,
                    base_url: &telegram_api_base,
                };
                if let Err(error) = crate::services::platform_customer_service::dispatch_verified(
                    &state, &bot_id, &update, &api,
                )
                .await
                {
                    tracing::warn!(
                        platform,
                        reason = error.error_code(),
                        "Native public child effect refused"
                    );
                    return super::telegram_new::native_dispatch_status(&error).into_response();
                }
                return StatusCode::OK.into_response();
            }
            Ok(false) => {}
            Err(_) => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
        }
    }
    if platform == "discord" {
        let verified = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            crate::services::platform_entry_native::authenticate_discord_ack(
                &state.db,
                adapter.as_ref(),
                &bot_id,
                &headers,
                &body,
            ),
        )
        .await;
        match verified {
            Ok(Ok(())) => {}
            Ok(Err(
                crate::errors::AppError::ChannelWebhookVerificationFailed(_)
                | crate::errors::AppError::Forbidden(_),
            )) => return StatusCode::UNAUTHORIZED.into_response(),
            // Missing or unreadable verification state is not a signed
            // exclusion. Preserve the Discord authentication contract.
            Ok(Err(_)) | Err(_) => return retry(),
        }
    }
    if platform == "discord" {
        match serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|v| v["type"].as_u64())
        {
            Some(0) => {
                let _ =
                    crate::services::discord_gateway::record_setup_probe(&state.db, &bot_id, true)
                        .await;
                return (StatusCode::BAD_REQUEST, Json(serde_json::json!({
                    "error":"discord_event_webhooks_wrong_endpoint",
                    "message":"Use General Information > Interactions Endpoint URL for this URL. Event Webhooks do not deliver ordinary bot chat messages. Ordinary chat requires Discord Gateway ingress and Message Content Intent."
                }))).into_response();
            }
            Some(1) => {
                let _ =
                    crate::services::discord_gateway::record_setup_probe(&state.db, &bot_id, false)
                        .await;
            }
            _ => {}
        }
    }
    if let WebhookPolicy::Challenge(response) = policy {
        return Json(response).into_response();
    }
    let empty_ack_is_text = adapter.registration().empty_ack_is_text;
    // A WABA override can cover several numbers. Use the same verified
    // target selection as the shared route.
    let shared = if adapter.platform_webhook() {
        match channel_bot_service::get_bot(&state.db, &bot_id).await {
            Ok(bot) => bot.platform == platform && bot.credential_source == "platform",
            Err(error) => return failure(&error),
        }
    } else {
        false
    };
    let result: WebhookResult = if shared {
        dispatch_platform_webhook_with_producers(
            &state, &platform, &headers, &body, producers, batch,
        )
        .await
        .map(|()| None)
        .map_err(Into::into)
    } else {
        handle_webhook_inner_with_producers_and_bot(
            &state, &bot_id, &platform, &headers, &body, producers, None, batch,
        )
        .await
    };
    match result {
        Ok(response) => webhook_response(
            match policy {
                WebhookPolicy::Deferred(deferred) => Some(deferred),
                _ => response,
            },
            empty_ack_is_text,
        ),
        Err(error) => {
            tracing::warn!(bot_id = %bot_id, platform = %platform, error_code = ?error.downcast_ref::<AppError>().map(|error| error.error_code()), "channel webhook processing failed");
            failure(error.as_ref())
        }
    }
}

pub async fn platform_subscription(
    State(state): State<AppState>,
    Path(platform): Path<String>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> axum::response::Response {
    let Ok(adapter) = resolve_adapter(&platform, &state.token_exchange_cache) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(descriptor) = adapter
        .platform_credentials()
        .filter(|_| adapter.platform_webhook())
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if adapter.validate_platform_subscription(&query).is_err() {
        tracing::debug!(
            platform,
            stage = "challenge_query",
            "platform webhook challenge rejected"
        );
        return StatusCode::FORBIDDEN.into_response();
    }
    let result = async {
        let credentials = crate::services::platform_credential_service::load_decrypted(
            &state.db,
            &state.encryption_keys,
            &descriptor,
        )
        .await?;
        adapter.platform_subscription_handshake(&credentials, &query)
    }
    .await;
    match result {
        Ok(challenge) => (
            StatusCode::OK,
            [(
                axum::http::header::CONTENT_TYPE,
                adapter.platform_subscription_content_type(),
            )],
            challenge,
        )
            .into_response(),
        Err(error) => {
            tracing::warn!(
                platform,
                stage = "challenge",
                error_code = error.error_code(),
                "platform webhook challenge failed"
            );
            StatusCode::FORBIDDEN.into_response()
        }
    }
}

pub async fn platform_webhook(
    State(state): State<AppState>,
    Path(platform): Path<String>,
    headers: HeaderMap,
    producers: Option<axum::Extension<ManagerProducers>>,
    body: Bytes,
) -> axum::response::Response {
    let producers = producers.map(|axum::Extension(value)| value);
    if !resolve_adapter(&platform, &state.token_exchange_cache)
        .is_ok_and(|adapter| adapter.platform_webhook())
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    receive(platform.clone(), move |batch| {
        Box::pin(async move {
            match dispatch_platform_webhook_with_producers(
                &state, &platform, &headers, &body, producers, batch,
            )
            .await
            {
                Ok(()) => StatusCode::OK.into_response(),
                Err(error) => failure(&error),
            }
        })
    })
    .await
}

#[cfg(test)]
pub(super) async fn dispatch_platform_webhook(
    state: &AppState,
    platform: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> crate::errors::AppResult<()> {
    let mut batch = WebhookBatch::default();
    let outcome =
        dispatch_platform_webhook_with_producers(state, platform, headers, body, None, &mut batch)
            .await;
    batch.dispatch().await;
    outcome
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct SharedDispatchPauseHandle {
    pub(crate) bot_id: String,
    pub(crate) reached: std::sync::Arc<tokio::sync::Notify>,
    pub(crate) release: std::sync::Arc<tokio::sync::Notify>,
}

#[cfg(test)]
tokio::task_local! {
    static SHARED_DISPATCH_PAUSE: SharedDispatchPauseHandle;
}

#[cfg(test)]
pub(crate) fn new_shared_dispatch_pause(bot_id: &str) -> SharedDispatchPauseHandle {
    SharedDispatchPauseHandle {
        bot_id: bot_id.to_owned(),
        reached: std::sync::Arc::new(tokio::sync::Notify::new()),
        release: std::sync::Arc::new(tokio::sync::Notify::new()),
    }
}

#[cfg(test)]
pub(crate) async fn dispatch_platform_webhook_with_pause(
    state: &AppState,
    platform: &str,
    headers: &HeaderMap,
    body: &[u8],
    pause: SharedDispatchPauseHandle,
) -> crate::errors::AppResult<()> {
    SHARED_DISPATCH_PAUSE
        .scope(
            pause,
            dispatch_platform_webhook(state, platform, headers, body),
        )
        .await
}

#[cfg(test)]
async fn pause_shared_dispatch_after_lookup(bot_id: &str) {
    let handle = SHARED_DISPATCH_PAUSE.try_with(Clone::clone).ok();
    let Some(handle) = handle.filter(|handle| handle.bot_id == bot_id) else {
        return;
    };
    handle.reached.notify_one();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        handle.release.notified(),
    )
    .await
    .expect("the test must release dispatch after resuming the inbox");
}

fn meta_delivery_hold_observed(bot: &crate::models::channel_bot::ChannelBot) -> bool {
    crate::services::channel_adapters::meta::is_meta(&bot.platform)
        && (bot.status == "suspended"
            || bot.meta_binding.as_ref().is_some_and(|binding| {
                binding.operator_suspended || binding.subscription == "suspended"
            }))
}

pub(crate) async fn dispatch_platform_webhook_with_producers(
    state: &AppState,
    platform: &str,
    headers: &HeaderMap,
    body: &[u8],
    producers: Option<ManagerProducers>,
    batch: &mut WebhookBatch,
) -> crate::errors::AppResult<()> {
    let adapter = resolve_adapter(platform, &state.token_exchange_cache)?;
    let descriptor = adapter
        .platform_credentials()
        .ok_or_else(crate::services::channel_managed::unavailable)?;
    let credentials = crate::services::platform_credential_service::load_decrypted(
        &state.db,
        &state.encryption_keys,
        &descriptor,
    )
    .await
    .inspect_err(|_| tracing::warn!(platform, reason = "credentials", "Channel webhook refused"))?;
    let targets = match adapter
        .platform_webhook_targets(&credentials, headers, body)
        .await
    {
        Ok(targets) => targets,
        Err(error) => {
            tracing::warn!(
                platform,
                stage = "signature_or_target",
                error_code = error.error_code(),
                "platform webhook rejected"
            );
            let reason = if matches!(error, AppError::ChannelWebhookVerificationFailed(_)) {
                "signature"
            } else {
                "target"
            };
            count_rejection(batch, &state.db, platform, reason);
            return Err(error);
        }
    };
    let source = if crate::services::channel_connection_webhook_service::supports(adapter.as_ref())
    {
        "connection"
    } else {
        "platform"
    };
    let mut incomplete = false;
    for target in targets {
        let bot =
            channel_bot_service::find_active_webhook_bot(&state.db, platform, source, &target)
                .await?;
        let Some(bot) = bot else {
            if platform == "x" {
                // A signed stale subscription can still name a disabled bot.
                // Bind its exact tag/account; never dispatch or revive it.
                let value = serde_json::from_slice::<serde_json::Value>(body).ok();
                if let Some(id) = value
                    .as_ref()
                    .and_then(|v| v["data"]["tag"].as_str())
                    .and_then(|tag| tag.strip_prefix("nyxid:"))
                    && let Ok(bot) = channel_bot_service::get_bot(&state.db, id).await
                    && bot.platform == "x"
                    && bot.credential_source == source
                    && crate::services::channel_adapters::x::authenticated_bot(
                        &bot,
                        &credentials,
                        headers,
                        body,
                    )
                {
                    inbound_diagnostics::authenticated(&state.db, &bot).await;
                    inbound_diagnostics::record(&state.db, &bot, Outcome::BotInactive).await;
                } else {
                    count_rejection(batch, &state.db, platform, "bot_unavailable");
                }
            }
            tracing::warn!(
                platform,
                stage = "bot_lookup",
                platform_bot_id = %target,
                "platform webhook has no active managed channel"
            );
            continue;
        };
        #[cfg(test)]
        pause_shared_dispatch_after_lookup(&bot.id).await;
        let observed_meta_hold = meta_delivery_hold_observed(&bot);
        // Keep a hold seen at lookup so a concurrent resume cannot admit DMs from this batch.
        let result = handle_webhook_inner_with_producers_and_bot(
            state,
            &bot.id,
            platform,
            headers,
            body,
            producers.clone(),
            observed_meta_hold.then(|| bot.clone()),
            batch,
        )
        .await;
        if let Err(error) = result {
            tracing::warn!(platform,bot_id = %bot.id,"platform webhook bot processing failed");
            // The shared signature already passed. A stale target or tag
            // cannot authenticate this bot, even on a later attempt.
            incomplete |= matches!(
                refusal_status(error.as_ref()),
                StatusCode::SERVICE_UNAVAILABLE | StatusCode::BAD_GATEWAY
            );
        }
    }
    if incomplete {
        return Err(AppError::ChannelPlatformError(
            "Webhook batch admission incomplete".into(),
        ));
    }
    Ok(())
}

fn webhook_response(
    response: Option<serde_json::Value>,
    empty_ack_is_text: bool,
) -> axum::response::Response {
    match response {
        Some(response) => Json(response).into_response(),
        None if empty_ack_is_text => (StatusCode::OK, String::new()).into_response(),
        None => StatusCode::OK.into_response(),
    }
}

pub async fn channel_subscription(
    State(state): State<AppState>,
    Path((platform, bot_id)): Path<(String, String)>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> axum::response::Response {
    let Ok(adapter) = resolve_adapter(&platform, &state.token_exchange_cache) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !adapter.registration().enabled || !adapter.registration().webhook_ingestion {
        return StatusCode::NOT_FOUND.into_response();
    }
    let result = async {
        let bot = channel_bot_service::get_bot(&state.db, &bot_id).await?;
        if bot.platform != platform
            || !bot.is_active
            || !matches!(bot.status.as_str(), "active" | "pending_webhook")
        {
            return Err(crate::errors::AppError::Forbidden(
                "Invalid subscription".to_string(),
            ));
        }
        adapter.subscription_handshake(&bot, &query)
    }
    .await;
    match result {
        Ok(challenge) => (
            StatusCode::OK,
            [(
                axum::http::header::CONTENT_TYPE,
                "text/plain; charset=utf-8",
            )],
            challenge,
        )
            .into_response(),
        Err(_) => StatusCode::FORBIDDEN.into_response(),
    }
}

// ---------------------------------------------------------------------------
// Shared inner handler
// ---------------------------------------------------------------------------

/// Test driver that also drains work outside the response deadline.
#[cfg(test)]
async fn handle_webhook_inner(
    state: &AppState,
    bot_id: &str,
    expected_platform: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Option<serde_json::Value>, Box<dyn std::error::Error + Send + Sync>> {
    handle_webhook_inner_with_producers(state, bot_id, expected_platform, headers, body, None).await
}

#[cfg(test)]
pub(crate) async fn handle_webhook_inner_with_producers(
    state: &AppState,
    bot_id: &str,
    expected_platform: &str,
    headers: &HeaderMap,
    body: &[u8],
    producers: Option<ManagerProducers>,
) -> Result<Option<serde_json::Value>, Box<dyn std::error::Error + Send + Sync>> {
    let mut batch = WebhookBatch::default();
    let result = handle_webhook_inner_with_producers_and_bot(
        state,
        bot_id,
        expected_platform,
        headers,
        body,
        producers,
        None,
        &mut batch,
    )
    .await;
    batch.dispatch().await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn handle_webhook_inner_with_producers_and_bot(
    state: &AppState,
    bot_id: &str,
    expected_platform: &str,
    headers: &HeaderMap,
    body: &[u8],
    producers: Option<ManagerProducers>,
    looked_up_bot: Option<crate::models::channel_bot::ChannelBot>,
    batch: &mut WebhookBatch,
) -> Result<Option<serde_json::Value>, Box<dyn std::error::Error + Send + Sync>> {
    let intercepted = crate::services::platform_entry_ingress_service::intercept(
        state,
        bot_id,
        expected_platform,
        headers,
        body,
        producers,
        batch,
    )
    .await;
    if let Err(error) = &intercepted
        && expected_platform == "x"
        && let Ok(bot) = channel_bot_service::get_bot(&state.db, bot_id).await
    {
        let outcome = if error.is_forbidden() {
            Outcome::AuthorityChanged
        } else {
            Outcome::StorageUnavailable
        };
        diagnose_x_refusal(
            WebhookHandlerDeps::from(state),
            &bot,
            headers,
            body,
            outcome,
        )
        .await;
    }
    let looked_up_bot = match intercepted? {
        crate::services::platform_entry_ingress_service::NativeWebhook::Ordinary(current) => {
            Some(looked_up_bot.unwrap_or(*current))
        }
        crate::services::platform_entry_ingress_service::NativeWebhook::Consumed(response) => {
            return Ok(response);
        }
    };
    handle_webhook_inner_with_deps_and_bot(
        WebhookHandlerDeps::from(state),
        bot_id,
        expected_platform,
        headers,
        body,
        looked_up_bot,
        Some((state, batch)),
    )
    .await
}

/// An early local refusal is attributable only after independent signature,
/// account and subscription-tag verification. No credentials are refreshed.
async fn diagnose_x_refusal(
    state: WebhookHandlerDeps<'_>,
    bot: &crate::models::channel_bot::ChannelBot,
    headers: &HeaderMap,
    body: &[u8],
    outcome: Outcome,
) {
    if bot.platform != "x" {
        return;
    }
    let Ok(adapter) = resolve_adapter("x", state.token_exchange_cache) else {
        return;
    };
    let Ok(secrets) = crate::services::channel_managed::build_verify_secrets(
        state.db,
        state.encryption_keys,
        adapter.as_ref(),
        bot,
    )
    .await
    else {
        return;
    };
    if crate::services::channel_adapters::x::authenticated_bot(bot, &secrets, headers, body) {
        inbound_diagnostics::authenticated(state.db, bot).await;
        inbound_diagnostics::record(state.db, bot, outcome).await;
    }
}

type WebhookResult = Result<Option<serde_json::Value>, Box<dyn std::error::Error + Send + Sync>>;

#[cfg(test)]
fn handle_webhook_inner_with_deps<'a>(
    state: WebhookHandlerDeps<'a>,
    bot_id: &'a str,
    expected_platform: &'a str,
    headers: &'a HeaderMap,
    body: &'a [u8],
) -> futures::future::BoxFuture<'a, WebhookResult> {
    handle_webhook_inner_with_deps_and_bot(
        state,
        bot_id,
        expected_platform,
        headers,
        body,
        None,
        None,
    )
}

fn handle_webhook_inner_with_deps_and_bot<'a>(
    state: WebhookHandlerDeps<'a>,
    bot_id: &'a str,
    expected_platform: &'a str,
    headers: &'a HeaderMap,
    body: &'a [u8],
    looked_up_bot: Option<crate::models::channel_bot::ChannelBot>,
    app: Option<(&'a AppState, &'a mut WebhookBatch)>,
) -> futures::future::BoxFuture<'a, WebhookResult> {
    // Construct the large dispatch future outside caller poll frames, including
    // concurrent deliveries. Signature verification and admission stay inside.
    Box::pin(handle_webhook_inner_impl(
        state,
        bot_id,
        expected_platform,
        headers,
        body,
        looked_up_bot,
        app,
    ))
}

async fn handle_webhook_inner_impl(
    state: WebhookHandlerDeps<'_>,
    bot_id: &str,
    expected_platform: &str,
    headers: &HeaderMap,
    body: &[u8],
    looked_up_bot: Option<crate::models::channel_bot::ChannelBot>,
    mut app: Option<(&AppState, &mut WebhookBatch)>,
) -> WebhookResult {
    // Look up the bot
    let bot = match looked_up_bot {
        Some(bot) => bot,
        None => match channel_bot_service::get_bot(state.db, bot_id).await {
            Ok(b) => b,
            Err(AppError::ChannelBotNotFound(_)) => {
                tracing::debug!(bot_id = %bot_id, "webhook for unknown bot");
                return Ok(None);
            }
            Err(error) => return Err(Box::new(error)),
        },
    };

    // Verify the bot platform matches the webhook route
    if bot.platform != expected_platform {
        tracing::warn!(
            bot_id = %bot_id,
            expected = %expected_platform,
            actual = %bot.platform,
            "webhook platform mismatch"
        );
        if let Some((_, batch)) = &mut app {
            count_rejection(batch, state.db, expected_platform, "platform_mismatch");
        }
        return Ok(None);
    }

    // The manager ingress authenticates its shared secret and consumes setup events.
    if bot.credential_source == "telegram_manager" {
        return Ok(None);
    }

    // Reject if bot is inactive
    if !bot.is_active {
        diagnose_x_refusal(state, &bot, headers, body, Outcome::BotInactive).await;
        tracing::debug!(bot_id = %bot_id, status = %bot.status, "webhook for inactive bot");
        return Ok(None);
    }

    // Allow pending_webhook bots through to verification -- they'll be promoted
    // after signature verification succeeds (not before).
    let is_pending_webhook = bot.status == "pending_webhook";
    let meta_control_hold = meta_delivery_hold_observed(&bot);
    if !is_pending_webhook && bot.status != "active" && !meta_control_hold {
        diagnose_x_refusal(state, &bot, headers, body, Outcome::BotInactive).await;
        tracing::debug!(bot_id = %bot_id, status = %bot.status, "webhook for non-active bot");
        return Ok(None);
    }

    let adapter = resolve_adapter(&bot.platform, state.token_exchange_cache).map_err(
        |e| -> Box<dyn std::error::Error + Send + Sync> {
            format!("unsupported platform {}: {e}", bot.platform).into()
        },
    )?;

    let adapter: std::sync::Arc<dyn crate::services::channel_platform::PlatformAdapter> =
        adapter.into();
    #[cfg(test)]
    let adapter = crate::services::assistant_channel_media::TEST_ADAPTERS
        .lock()
        .unwrap()
        .get(bot_id)
        .cloned()
        .unwrap_or(adapter);

    let snapshot_required = adapter.records_verification_result()
        || crate::services::channel_adapters::meta::is_meta(&bot.platform);
    let snapshot = if snapshot_required {
        crate::services::channel_verification_service::CredentialSnapshot::load(
            state.db,
            adapter.as_ref(),
            &bot,
        )
        .await?
    } else {
        crate::services::channel_verification_service::CredentialSnapshot::local(&bot)
    };
    let verify_secrets = if snapshot_required {
        snapshot
            .secrets(state.encryption_keys, adapter.as_ref())
            .await
    } else {
        crate::services::channel_managed::build_verify_secrets(
            state.db,
            state.encryption_keys,
            adapter.as_ref(),
            &bot,
        )
        .await
    }?;

    let prepared = match adapter
        .prepare_webhook(&bot, Some(&verify_secrets), headers, body)
        .await
    {
        Ok(prepared) => prepared,
        Err(error) => {
            if bot.platform == "x"
                && let Some(outcome) = crate::services::channel_adapters::x::authenticated_rejection(
                    &bot,
                    &verify_secrets,
                    headers,
                    body,
                )
            {
                inbound_diagnostics::authenticated(state.db, &bot).await;
                inbound_diagnostics::record(state.db, &bot, outcome).await;
                return Ok(None);
            }
            if matches!(error, AppError::ValidationError(_)) {
                inbound_diagnostics::invalid_payload(state.db, &bot).await;
                return Ok(None);
            }
            if let Some((_, batch)) = &mut app {
                count_rejection(batch, state.db, &bot.platform, "signature");
            }
            return Err(Box::new(error));
        }
    };

    adapter
        .apply_webhook_state(state.db, &bot, &prepared.body, &snapshot)
        .await?;
    // Held Meta installations still project authenticated control evidence,
    // but their ordinary DMs must never enter relay admission. This check is
    // deliberately after signature, app, asset and control-state processing.
    if meta_control_hold {
        return Ok(None);
    }
    if let Some(challenge_response) = prepared.challenge_response {
        // This proves only callback reachability with the current verification
        // secrets. It is not a message, a route check, or member verification.
        if snapshot.record_callback_challenge(state.db).await.is_err() {
            tracing::warn!(
                bot_id,
                "channel callback challenge diagnostics write failed"
            );
        }
        return Ok(Some(challenge_response));
    }

    let forwarding = adapter.supports_verified_forwarding() && bot.forward_url_encrypted.is_some();
    if forwarding && let Some((app, batch)) = &mut app {
        let app = (*app).clone();
        let (bot, headers, body) = (bot.clone(), headers.clone(), body.to_vec());
        batch.forward = Some(
            crate::services::platform_native_reply_service::spawn_in_native_scope(async move {
                crate::services::channel_forwarding::deliver(
                    &app.db,
                    &app.encryption_keys,
                    &bot,
                    &headers,
                    &body,
                )
                .await
            }),
        );
    }
    #[cfg(test)]
    let inline_forward = (app.is_none() && forwarding).then_some((state.db, state.encryption_keys));
    let local = async {
        inbound_diagnostics::authenticated(state.db, &bot).await;
        if bot.credential_source == "connection" {
            if !bot.webhook_registered {
                inbound_diagnostics::record(state.db, &bot, Outcome::Unregistered).await;
                tracing::warn!(platform = %bot.platform, bot_id, stage = "subscription", "channel webhook is not registered");
                channel_bot_service::record_webhook_error(
                    state.db,
                    bot_id,
                    crate::services::channel_bot_health::codes::UNREGISTERED,
                )
                .await?;
                return Ok(None);
            }
            if let Err(error) = crate::services::channel_credentials::resolve_bot_token(
                state.db,
                state.encryption_keys,
                adapter.as_ref(),
                &bot,
            )
            .await
            {
                inbound_diagnostics::record(state.db, &bot, Outcome::ConnectionUnavailable).await;
                tracing::warn!(platform = %bot.platform, bot_id, stage = "connection", error_code = error.error_code(), "channel webhook connection unavailable");
                return Err(Box::new(error) as Box<dyn std::error::Error + Send + Sync>);
            }
        }

        // Auto-promote pending_webhook bots AFTER successful signature verification.
        // This proves the user correctly configured the webhook URL on the platform.
        if is_pending_webhook && prepared.activate_bot {
            if !inbound_diagnostics::checked(
                state.db,
                &bot,
                Outcome::StorageUnavailable,
                snapshot.activate(state.db).await,
            )
            .await?
            {
                inbound_diagnostics::record(state.db, &bot, Outcome::AuthorityChanged).await;
                return Ok(None);
            }
            tracing::info!(bot_id = %bot_id, "verified bot webhook is active");
        }

        // Parse inbound messages
        if crate::services::channel_delivery_service::observe(
            state.db,
            &bot,
            &adapter.receipt_observations(&prepared.body),
        )
        .await
        .is_err()
        {
            // Receipt storage is independent of message admission. Do not log the
            // database error, which can include the rejected document or validator.
            tracing::warn!(bot_id = %bot.id, "unable to persist channel receipt metadata");
        }

        // Native WhatsApp owns Meta's callback while gateway-owned. Keep signed
        // relay deliveries explicit: during rollback they are admitted and fence
        // native intake; during the gateway phase they are diagnosed and dropped
        // because native ownership remains authoritative.
        if bot.platform == "whatsapp"
            && bot.credential_source == "user"
            && let Some(config) = crate::services::whatsapp_native::load(state.db, &bot).await?
        {
            let payload = serde_json::from_slice::<serde_json::Value>(&prepared.body).ok();
            match config.callback.phase {
                crate::models::channel_whatsapp_native::CallbackPhase::AwaitingRelay => {
                    let mut observed = config.clone();
                    if payload.as_ref().is_some_and(|payload| {
                        crate::services::whatsapp_native::callback::observe_relay_intake(
                            &mut observed,
                            &bot,
                            payload,
                        )
                    }) {
                        let _ = state
                        .db
                        .collection::<crate::models::channel_whatsapp_native::NativeWhatsapp>(
                            crate::models::channel_whatsapp_native::COLLECTION_NAME,
                        )
                        .update_one(
                            doc! {
                                "_id": &config.bot_id,
                                "revision": config.revision,
                                "callback.phase": "awaiting_relay",
                            },
                            doc! {
                                "$set": {
                                    "callback.intake_seen_at": observed.callback.intake_seen_at,
                                    "callback.relay_observed_at": observed.callback.relay_observed_at,
                                    "updated_at": bson::DateTime::now(),
                                }
                            },
                        )
                        .await;
                    }
                }
                phase
                    if crate::services::whatsapp_native::callback::suppress_relay_messages(
                        &config,
                    ) =>
                {
                    if phase == crate::models::channel_whatsapp_native::CallbackPhase::Gateway
                        && payload.as_ref().is_some_and(|body| {
                            crate::services::whatsapp_native::callback::relay_message_evidence(
                                &config, &bot, body,
                            )
                        })
                    {
                        crate::services::channel_bot_health::record_native_relay_conflict(
                            state.db, &bot,
                        )
                        .await?;
                    }
                    return Ok(None);
                }
                _ => {}
            }
        }

        let messages = match adapter.parse_inbound(&prepared.body).await {
            Ok(messages) => messages,
            Err(_) => {
                inbound_diagnostics::invalid_payload(state.db, &bot).await;
                return Ok(None);
            }
        };
        if crate::services::channel_adapters::meta::is_meta(&bot.platform) && messages.is_empty() {
            inbound_diagnostics::record(state.db, &bot, Outcome::EmptyBatch).await;
        }
        if bot.platform == "x" {
            let outcomes = crate::services::channel_adapters::x::filtered_webhook_outcomes(
                &prepared.body,
                &bot.platform_bot_id,
            );
            if messages.is_empty() && outcomes.is_empty() {
                inbound_diagnostics::record(state.db, &bot, Outcome::EmptyBatch).await;
            }
            for outcome in outcomes {
                inbound_diagnostics::record(state.db, &bot, outcome).await;
            }
        }

        if let Some((app, batch)) = app {
            if !crate::services::channel_inbound_service::admit_webhook(
                app,
                &bot,
                adapter.clone(),
                &messages,
                batch,
            )
            .await?
            {
                return Err(Box::new(AppError::ChannelPlatformError(
                    "Webhook admission incomplete".into(),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
        } else {
            crate::services::channel_inbound_service::process_inbound_messages(
                crate::services::channel_inbound_service::InboundSource::Webhook,
                state,
                &bot,
                adapter.as_ref(),
                &messages,
            )
            .await?;
        }
        Ok(None)
    };
    let result = local.await;
    #[cfg(test)]
    if let Some((db, keys)) = inline_forward {
        crate::services::channel_forwarding::deliver(db, keys, &bot, headers, body).await?;
    }
    result
}

#[cfg(test)]
mod tests {
    use crate::handlers::credential_record_fixtures::{BotSecret, KeySecret};
    use std::{sync::Arc, time::Duration};

    use super::*;
    use crate::models::api_key::ApiKey;
    use axum::{Router, body::Bytes, http::StatusCode, routing::post};
    use chrono::Utc;
    #[cfg(test)]
    use mongodb::bson::doc;
    use tokio::sync::{Mutex, oneshot};

    #[tokio::test]
    async fn x_signed_delivery_is_account_bound_deduplicated_and_requires_live_connection() {
        use crate::crypto::hmac_keys::HmacKeyInit;
        use crate::services::{channel_adapters::x::REQUIRED_SCOPES, platform_credential_service};
        use base64::{Engine, engine::general_purpose::STANDARD};
        use hmac::{Hmac, Mac};
        use sha2::Sha256;

        let db = crate::test_utils::connect_transaction_test_database("x_webhook_delivery").await;
        let state = crate::test_utils::test_app_state(db.clone());
        crate::services::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new(
            [2u8; 32],
        ));
        let owner = uuid::Uuid::new_v4().to_string();
        let bot_id = uuid::Uuid::new_v4().to_string();
        let connection = uuid::Uuid::new_v4().to_string();
        let provider = uuid::Uuid::new_v4().to_string();
        let agent = uuid::Uuid::new_v4().to_string();
        let (callback_url, received, shutdown) = spawn_mock_callback_server().await;
        db.collection(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        db.collection::<bson::Document>(crate::models::provider_config::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": &provider, "slug": "twitter", "name": "X", "provider_type": "oauth2", "is_active": true,
                "credential_mode": "user", "supports_pkce": true, "created_by": &owner,
                "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
            }).await.unwrap();
        KeySecret::AccessToken
            .insert(
                &db,
                &state.encryption_keys,
                doc! {
                    "_id": &connection,
                    "user_id": &owner,
                    "label": "X",
                    "credential_type": "oauth2",
                    "credential_source": "platform",
                    "provider_config_id": &provider,
                    "status": "active",
                    "token_scopes": REQUIRED_SCOPES.join(" "),
                    "created_at": bson::DateTime::now(),
                    "updated_at": bson::DateTime::now(),
                },
                b"user-token",
            )
            .await;
        let adapter = resolve_adapter("x", &state.token_exchange_cache).unwrap();
        platform_credential_service::update(
            &db,
            &state.encryption_keys,
            &adapter.platform_credentials().unwrap(),
            &owner,
            &[
                (
                    "consumer_secret".into(),
                    Some(zeroize::Zeroizing::new("api-secret".into())),
                ),
                (
                    "app_bearer_token".into(),
                    Some(zeroize::Zeroizing::new("app-token".into())),
                ),
            ]
            .into(),
            false,
        )
        .await
        .unwrap();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": &bot_id, "user_id": &owner, "platform": "x", "label": "Support",
                "credential_source": "connection", "connection_id": &connection,
                "platform_bot_id": "10", "platform_bot_username": "support", "webhook_registered": true,
                "bot_token_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: vec![] },
                "webhook_secret_hash": "", "status": "active", "is_active": true,
                "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
            }).await.unwrap();
        db.collection::<bson::Document>(API_KEYS)
            .insert_one(doc! {
                "_id": &agent, "user_id": &owner, "name": "agent", "key_prefix": "nyxid_ag",
                "key_hash": "deadbeef".repeat(8), "scopes": "read write", "is_active": true,
                "callback_url": callback_url, "created_at": bson::DateTime::now(),
            })
            .await
            .unwrap();
        db.collection::<bson::Document>(crate::models::channel_conversation::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": uuid::Uuid::new_v4().to_string(), "user_id": &owner, "channel_bot_id": &bot_id,
                "platform": "x", "platform_conversation_id": "2-10", "platform_conversation_type": "private",
                "agent_api_key_id": &agent, "default_agent": false, "is_active": true,
                "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
            }).await.unwrap();
        let payload = |id: &str, target: &str, recipient: &str| {
            serde_json::to_vec(&serde_json::json!({
            "data": {"event_type": "dm.received", "tag": format!("nyxid:{bot_id}"), "filter": {"user_id": target}, "payload": {
                "direct_message_events": [{"id": id, "type": "message_create", "message_create": {
                    "sender_id": "2", "target": {"recipient_id": recipient},
                    "message_data": {"text": "private webhook message"}
                }}]
            }}
        })).unwrap()
        };
        let sign = |body: &[u8]| {
            let mut mac = Hmac::<Sha256>::new_from_slice(b"api-secret").unwrap();
            mac.update(body);
            HeaderMap::from_iter([(
                "x-twitter-webhooks-signature".parse().unwrap(),
                format!("sha256={}", STANDARD.encode(mac.finalize().into_bytes()))
                    .parse()
                    .unwrap(),
            )])
        };
        let body = payload("500", "10", "10");
        let provider_api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path("/2/webhooks"))
            .respond_with(wiremock::ResponseTemplate::new(503))
            .expect(1)
            .mount(&provider_api)
            .await;
        let setup_adapter = crate::services::channel_adapters::x::XAdapter {
            api_base: Some(provider_api.uri()),
        };
        let bot = channel_bot_service::get_bot(&db, &bot_id).await.unwrap();
        assert!(
            crate::services::channel_connection_webhook_service::configure(
                &db,
                &state.billing,
                &state.encryption_keys,
                &state.http_client,
                &setup_adapter,
                &bot,
                "https://nyx.example",
            )
            .await
            .is_err()
        );
        assert_eq!(
            channel_bot_service::get_bot(&db, &bot_id)
                .await
                .unwrap()
                .status,
            "active"
        );
        assert!(
            dispatch_platform_webhook(&state, "x", &HeaderMap::new(), &body)
                .await
                .is_err()
        );
        let mut tampered = body.clone();
        tampered.push(b' ');
        assert!(
            dispatch_platform_webhook(&state, "x", &sign(&body), &tampered)
                .await
                .is_err()
        );
        let mut invalid_modern = sign(&body);
        invalid_modern.insert(
            "x-twitter-webhooks-signature-oauth2",
            "invalid".parse().unwrap(),
        );
        assert!(
            dispatch_platform_webhook(&state, "x", &invalid_modern, &body)
                .await
                .is_err()
        );
        assert_eq!(
            db.collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        for _ in 0..2 {
            dispatch_platform_webhook(&state, "x", &sign(&body), &body)
                .await
                .unwrap();
        }
        for body in [payload("501", "11", "10"), payload("502", "10", "11")] {
            dispatch_platform_webhook(&state, "x", &sign(&body), &body)
                .await
                .unwrap();
        }
        let mut stale: serde_json::Value =
            serde_json::from_slice(&payload("505", "10", "10")).unwrap();
        stale["data"]["tag"] = serde_json::json!("nyxid:previous-channel");
        let stale = serde_json::to_vec(&stale).unwrap();
        dispatch_platform_webhook(&state, "x", &sign(&stale), &stale)
            .await
            .unwrap();
        assert_eq!(received.lock().await.len(), 1);
        assert!(
            received.lock().await[0]
                .payload
                .to_string()
                .contains("private webhook message")
        );
        let messages =
            db.collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME);
        assert_eq!(messages.count_documents(doc! {}).await.unwrap(), 1);
        let stored = messages.find_one(doc! {}).await.unwrap().unwrap();
        assert!(!stored.to_string().contains("private webhook message"));
        assert!(!stored.contains_key("raw_data"));
        for deleted in [false, true] {
            let keys =
                db.collection::<bson::Document>(crate::models::user_api_key::COLLECTION_NAME);
            if deleted {
                keys.delete_one(doc! {"_id": &connection}).await.unwrap();
            } else {
                keys.update_one(
                    doc! {"_id": &connection},
                    doc! {"$set": {"status": "revoked"}},
                )
                .await
                .unwrap();
            }
            db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
                .update_one(doc! {"_id": &bot_id}, doc! {"$set": {"status": "active"}})
                .await
                .unwrap();
            let body = payload(if deleted { "504" } else { "503" }, "10", "10");
            dispatch_platform_webhook(&state, "x", &sign(&body), &body)
                .await
                .unwrap();
            assert_eq!(
                channel_bot_service::get_bot(&db, &bot_id)
                    .await
                    .unwrap()
                    .status,
                "failed"
            );
        }
        assert_eq!(received.lock().await.len(), 1);
        assert_eq!(messages.count_documents(doc! {}).await.unwrap(), 1);
        let _ = shutdown.send(());
    }

    async fn assert_duplicate_delivery_counts(
        platform: &str,
        expected_count: u64,
        concurrent_first: bool,
        callback_status: &str,
        reject_receipts: bool,
    ) {
        use crate::crypto::hmac_keys::HmacKeyInit;
        use hmac::{Hmac, Mac};
        use sha2::{Digest, Sha256};

        let db = crate::test_utils::connect_transaction_test_database("channel_retry_dedup").await;
        if reject_receipts {
            db.create_collection(crate::models::channel_delivery::COLLECTION_NAME)
                .validator(doc! {"$jsonSchema":{"required":["reject_all_receipts"]}})
                .await
                .unwrap();
        }
        let mut state = crate::test_utils::test_app_state(db.clone());
        state.config.channel_relay_callback_timeout_secs = 1;
        let bot_id = uuid::Uuid::new_v4().to_string();
        let owner_id = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let api_key_id = uuid::Uuid::new_v4().to_string();
        let (callback_url, received, shutdown_tx) =
            spawn_callback_server_with_outcome(callback_status).await;
        BotSecret::AppSecret.insert(
            &db,
            &state.encryption_keys,
            doc! {
                "_id": &bot_id,
                "user_id": &owner_id,
                "platform": platform,
                "label": "Retry test",
                "platform_bot_id": "123456",
                "platform_bot_username": "support",
                "bot_token_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: vec![1] },
                "webhook_secret_hash": hex::encode(Sha256::digest(b"verify-token")),
                "webhook_registered": !concurrent_first,
                "status": if concurrent_first { "pending_webhook" } else { "active" },
                "is_active": true,
                "created_at": bson::DateTime::now(),
                "updated_at": bson::DateTime::now(),
            },
            b"app-secret",
        ).await;
        db.collection::<bson::Document>(API_KEYS)
            .insert_one(doc! {
                "_id": &api_key_id, "user_id": &owner_id, "name": "agent", "key_prefix": "nyxid_ag",
                "key_hash": "deadbeef".repeat(8), "scopes": "read write", "is_active": true,
                "callback_url": callback_url, "created_at": bson::DateTime::now(),
            })
            .await
            .unwrap();
        db.collection::<bson::Document>(crate::models::channel_conversation::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": uuid::Uuid::new_v4().to_string(), "user_id": &owner_id, "channel_bot_id": &bot_id,
                "platform": platform, "platform_conversation_id": "15551234567",
                "platform_conversation_type": "private", "agent_api_key_id": &api_key_id,
                "default_agent": false, "is_active": true,
                "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
            }).await.unwrap();
        let mut payload = if platform == "whatsapp" {
            serde_json::json!({"object": "whatsapp_business_account", "entry": [{"changes": [{
                "field": "messages", "value": {"messaging_product": "whatsapp", "metadata": {"phone_number_id": "123456"},
                "messages": [{"from": "15551234567", "id": "wamid.retry", "type": "text", "text": {"body": "Hello"}}]}
            }]}]})
        } else {
            serde_json::json!({"update_id": 1, "message": {"message_id": 42,
                "chat": {"id": 15551234567_i64, "type": "private"}, "from": {"id": 15551234567_i64}, "text": "Hello"}})
        };
        if reject_receipts {
            payload["entry"][0]["changes"][0]["value"]["statuses"] = serde_json::json!([{
                "id":"wamid.receipt", "recipient_id":"15551234567", "status":"read", "timestamp":Utc::now().timestamp().to_string()
            }]);
        }
        let body = serde_json::to_vec(&payload).unwrap();
        let mut headers = HeaderMap::new();
        if platform == "whatsapp" {
            let mut mac = Hmac::<Sha256>::new_from_slice(b"app-secret").unwrap();
            mac.update(&body);
            headers.insert(
                "x-hub-signature-256",
                format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
                    .parse()
                    .unwrap(),
            );
        } else {
            headers.insert(
                "x-telegram-bot-api-secret-token",
                "verify-token".parse().unwrap(),
            );
        }
        if concurrent_first {
            let mut second = payload.clone();
            second["entry"][0]["changes"][0]["value"]["messages"][0]["id"] =
                serde_json::json!("wamid.second");
            let second_body = serde_json::to_vec(&second).unwrap();
            let mut mac = Hmac::<Sha256>::new_from_slice(b"app-secret").unwrap();
            mac.update(&second_body);
            let mut second_headers = HeaderMap::new();
            second_headers.insert(
                "x-hub-signature-256",
                format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
                    .parse()
                    .unwrap(),
            );
            let (a, b) = tokio::join!(
                handle_webhook_inner_with_deps(
                    WebhookHandlerDeps::from(&state),
                    &bot_id,
                    platform,
                    &headers,
                    &body
                ),
                handle_webhook_inner_with_deps(
                    WebhookHandlerDeps::from(&state),
                    &bot_id,
                    platform,
                    &second_headers,
                    &second_body
                )
            );
            a.unwrap();
            b.unwrap();
            assert_eq!(
                channel_bot_service::get_bot(&db, &bot_id)
                    .await
                    .unwrap()
                    .status,
                "active"
            );
        } else if platform == "x" {
            let bot = channel_bot_service::get_bot(&db, &bot_id).await.unwrap();
            let adapter = crate::services::channel_adapters::resolve_adapter(
                "x",
                &state.token_exchange_cache,
            )
            .unwrap();
            assert!(adapter.dedup_inbound_by_platform_message_id());
            assert!(adapter.atomic_inbound_admission());
            let message = crate::services::channel_platform::InboundMessage {
                embedded_attachments: Vec::new(),
                embedded_attachments_omitted: 0,
                platform_message_id: "500".into(),
                conversation_id: "15551234567".into(),
                conversation_type: "private".into(),
                sender_platform_id: "15551234567".into(),
                sender_display_name: None,
                content_type: "text".into(),
                text: Some("hello".into()),
                attachments: vec![],
                reply_to_platform_message_id: None,
                thread_id: None,
                raw_data: serde_json::Value::Null,
            };
            for _ in 0..2 {
                assert!(
                    crate::services::channel_inbound_service::process_inbound_messages(
                        crate::services::channel_inbound_service::InboundSource::Webhook,
                        crate::services::channel_inbound_service::InboundDeps::from(&state),
                        &bot,
                        adapter.as_ref(),
                        std::slice::from_ref(&message),
                    )
                    .await
                    .unwrap()
                );
            }
        } else if platform == "whatsapp" {
            let (a, b) = tokio::join!(
                handle_webhook_inner_with_deps(
                    WebhookHandlerDeps::from(&state),
                    &bot_id,
                    platform,
                    &headers,
                    &body
                ),
                handle_webhook_inner_with_deps(
                    WebhookHandlerDeps::from(&state),
                    &bot_id,
                    platform,
                    &headers,
                    &body
                )
            );
            a.unwrap();
            b.unwrap();
            // Redelivery after either callback acceptance, failure, or timeout must not dispatch again.
            handle_webhook_inner_with_deps(
                WebhookHandlerDeps::from(&state),
                &bot_id,
                platform,
                &headers,
                &body,
            )
            .await
            .unwrap();
        } else {
            for index in 0..2 {
                let body = if index == 1 {
                    let mut edited = payload.clone();
                    edited["update_id"] = serde_json::json!(2);
                    edited["edited_message"] =
                        edited.as_object_mut().unwrap().remove("message").unwrap();
                    serde_json::to_vec(&edited).unwrap()
                } else {
                    body.clone()
                };
                handle_webhook_inner_with_deps(
                    WebhookHandlerDeps::from(&state),
                    &bot_id,
                    platform,
                    &headers,
                    &body,
                )
                .await
                .unwrap();
            }
        }
        let stored_count = db
            .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
            .count_documents(
                doc! { "channel_bot_id": &bot_id, "platform": platform, "direction": "inbound" },
            )
            .await
            .unwrap();
        assert_eq!(stored_count, expected_count);
        assert_eq!(received.lock().await.len() as u64, expected_count);
        if platform == "whatsapp" && !concurrent_first {
            let row = db
                .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap();
            // The shared relay records transport timeouts as failed callbacks.
            // The delayed server above exercises the timeout itself; admission
            // must stay committed regardless of this display category.
            let expected = if callback_status == "timeout" {
                "failed"
            } else {
                callback_status
            };
            assert_eq!(row.get_str("callback_status").unwrap(), expected);
            if expected == "failed" {
                let bot = channel_bot_service::get_bot(&db, &bot_id).await.unwrap();
                let health = crate::handlers::channel_bots::health_for(&bot, false, true);
                assert_eq!(
                    health.diagnostics.last_inbound_outcome.unwrap().code,
                    "whatsapp_callback_failed"
                );
            }
        }
        if reject_receipts {
            assert_eq!(
                db.collection::<bson::Document>(crate::models::channel_delivery::COLLECTION_NAME)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
        }
        let _ = shutdown_tx.send(());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn duplicate_whatsapp_delivery_stores_and_dispatches_once() {
        assert_duplicate_delivery_counts("whatsapp", 1, false, "delivered", false).await;
    }

    #[tokio::test]
    async fn distinct_whatsapp_first_events_both_reach_the_callback() {
        assert_duplicate_delivery_counts("whatsapp", 2, true, "delivered", false).await;
    }

    #[tokio::test]
    async fn telegram_edit_with_a_new_update_id_stores_and_dispatches_twice() {
        assert_duplicate_delivery_counts("telegram", 2, false, "delivered", false).await;
    }

    #[tokio::test]
    async fn x_atomic_dedup_still_admits_and_dispatches_one_dm() {
        assert_duplicate_delivery_counts("x", 1, false, "delivered", false).await;
    }

    #[tokio::test]
    async fn whatsapp_callback_failure_and_timeout_are_not_redispatched() {
        for status in ["failed", "timeout"] {
            assert_duplicate_delivery_counts("whatsapp", 1, false, status, false).await;
        }
    }

    #[tokio::test]
    async fn whatsapp_mixed_event_receipt_write_failure_still_dispatches_once() {
        assert_duplicate_delivery_counts("whatsapp", 1, false, "delivered", true).await;
    }

    #[tokio::test]
    async fn unknown_and_nonregistrable_webhook_platforms_return_not_found_for_get_and_post() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;

        let router = Router::new()
            .route(
                "/webhooks/channel/{platform}/{bot_id}",
                post(channel_webhook).get(channel_subscription),
            )
            .with_state(crate::test_utils::test_app_state_no_db().await);
        for platform in ["unknown", "openclaw"] {
            for method in ["GET", "POST"] {
                let response = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(format!("/webhooks/channel/{platform}/bot"))
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    response.status(),
                    StatusCode::NOT_FOUND,
                    "{method} {platform}"
                );
            }
        }
    }

    #[tokio::test]
    async fn legacy_post_challenges_ignore_aurinko_query_parameters() {
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use tower::ServiceExt;

        let router = Router::new()
            .route(
                "/webhooks/channel/{platform}/{bot_id}",
                post(channel_webhook),
            )
            .with_state(crate::test_utils::test_app_state_no_db().await);
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/webhooks/channel/slack/bot?validationToken=unrelated&extra=%FF")
                    .body(Body::from(
                        r#"{"type":"url_verification","challenge":"slack-challenge"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            serde_json::json!({"challenge":"slack-challenge"})
        );
    }

    #[tokio::test]
    async fn whatsapp_subscription_http_verifies_token_and_returns_raw_challenge() {
        use axum::body::{Body, to_bytes};
        use axum::http::Request;
        use sha2::{Digest, Sha256};
        use tower::ServiceExt;

        let db = crate::test_utils::connect_transaction_test_database("whatsapp_handshake").await;
        let bot_id = uuid::Uuid::new_v4().to_string();
        db.collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": &bot_id, "user_id": "owner", "platform": "whatsapp", "label": "Support",
                "platform_bot_id": "123456", "platform_bot_username": "+123456",
                "bot_token_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: vec![1] },
                "webhook_secret_hash": hex::encode(Sha256::digest(b"verify-token")),
                "webhook_registered": false, "status": "pending_webhook", "is_active": true,
                "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
            })
            .await.unwrap();
        let router = Router::new()
            .route(
                "/webhooks/channel/{platform}/{bot_id}",
                post(channel_webhook).get(channel_subscription),
            )
            .with_state(crate::test_utils::test_app_state(db));
        for (query, status, expected) in [
            (
                "hub.mode=subscribe&hub.verify_token=verify-token&hub.challenge=000123",
                StatusCode::OK,
                "000123",
            ),
            (
                "hub.mode=subscribe&hub.verify_token=wrong&hub.challenge=000123",
                StatusCode::FORBIDDEN,
                "",
            ),
            (
                "hub.mode=subscribe&hub.verify_token=verify-token",
                StatusCode::FORBIDDEN,
                "",
            ),
            ("", StatusCode::FORBIDDEN, ""),
        ] {
            let response = router
                .clone()
                .oneshot(
                    Request::builder()
                        .uri(format!("/webhooks/channel/whatsapp/{bot_id}?{query}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), status);
            if status == StatusCode::OK {
                assert_eq!(
                    response.headers()["content-type"],
                    "text/plain; charset=utf-8"
                );
            }
            assert_eq!(
                to_bytes(response.into_body(), 1024).await.unwrap(),
                expected
            );
        }
        // Reject a missing signature before parsing the body.
        let response = router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/webhooks/channel/whatsapp/{bot_id}"))
                    .body(Body::from("not-json"))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(
            to_bytes(response.into_body(), 1024)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn channel_empty_ack_preserves_legacy_headers_and_bytes() {
        let cache =
            Arc::new(crate::services::provider_token_exchange_service::TokenExchangeCache::new());
        for platform in ["telegram", "discord", "lark", "feishu", "slack"] {
            let adapter = resolve_adapter(platform, &cache).unwrap();
            let response = webhook_response(None, adapter.registration().empty_ack_is_text);
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(
                response
                    .headers()
                    .get("content-type")
                    .map(|value| value.to_str().unwrap()),
                if platform == "telegram" {
                    None
                } else {
                    Some("text/plain; charset=utf-8")
                }
            );
            assert!(
                axum::body::to_bytes(response.into_body(), 1024)
                    .await
                    .unwrap()
                    .is_empty()
            );
        }
    }

    fn test_config(
        database_url: String,
        key_dir: &std::path::Path,
        encryption_key: &str,
    ) -> crate::config::AppConfig {
        crate::config::AppConfig {
            crash_reporting: Default::default(),
            port: 3001,
            shutdown_drain_timeout_secs: crate::config::DEFAULT_SHUTDOWN_DRAIN_TIMEOUT_SECS,
            admin_setup_secret_hash: None,
            auth_device_eight_char_codes: false,
            resource_request_proof_enabled: false,
            base_url: "http://localhost:3001".to_string(),
            chrono_probe_url: None,
            invocation_diagnostics_enabled: false,
            frontend_url: "http://localhost:3000".to_string(),
            cors_allowed_origins: vec![],
            csrf_trusted_origins: vec![],
            database_url,
            database_max_connections: 10,
            database_stall_restart_enabled: true,
            environment: "development".to_string(),
            jwt_private_key_path: key_dir.join("private.pem").display().to_string(),
            jwt_public_key_path: key_dir.join("public.pem").display().to_string(),
            jwt_retained_public_key_paths: Vec::new(),
            domain_aliases: Default::default(),
            jwt_issuer: "http://localhost:3001".to_string(),
            jwt_access_ttl_secs: 900,
            jwt_relay_reply_ttl_secs: 1800,
            jwt_relay_callback_ttl_secs: 300,
            jwt_relay_access_ttl_secs: 300,
            jwt_assistant_forward_ttl_secs: 300,
            jwt_refresh_ttl_secs: 604800,
            release_integrity_manifest_url: None,
            credential_accept_dist_dir: "frontend/dist/credential-accept".to_string(),
            google_client_id: None,
            google_client_secret: None,
            github_client_id: None,
            github_client_secret: None,
            apple_client_id: None,
            apple_team_id: None,
            apple_key_id: None,
            apple_private_key_path: None,
            smtp_host: None,
            smtp_port: None,
            smtp_username: None,
            smtp_password: None,
            smtp_from_address: None,
            encryption_key: Some(encryption_key.to_string()),
            encryption_key_previous: None,
            allow_legacy_record_reads: true,
            contextual_record_writes: true,
            rate_limit_per_second: 10,
            rate_limit_burst: 30,
            rate_limit_per_ip_per_second: 30,
            cma_creation_outcome_epoch: None,
            platform_service_rate_limit_per_second: 2,
            platform_service_rate_limit_burst: 10,
            trusted_proxy_ips: vec![],
            rate_limit_exempt_ips: vec![],
            mtls_client_cert_header: None,
            broker_require_sender_constraint: false,
            broker_require_admin_capability: false,
            hmac_keyset_path: None,
            cli_pairing_hmac_key: None,
            audit_chain_hmac_key: None,
            billing_ledger_hmac_key: None,
            billing_exact_cutover_drained: false,
            chain_verify_interval_secs: 0,
            sa_token_ttl_secs: 3600,
            cookie_domain: None,
            browser_sso: Default::default(),
            telegram_bot_token: None,
            telegram_webhook_secret: None,
            telegram_webhook_url: None,
            telegram_bot_username: None,
            openai_apps_challenge_token: None,
            approval_expiry_interval_secs: 5,
            connect_link_expiry_sweep_interval_secs: 60,
            agent_key_login_sweep_interval_secs: 60,
            oauth_refresh_sweep_interval_secs: 600,
            oauth_refresh_sweep_window_secs: 900,
            connection_expiry_notifications: true,
            fcm_service_account_path: None,
            fcm_project_id: None,
            apns_key_path: None,
            apns_key_id: None,
            apns_team_id: None,
            apns_topic: None,
            android_app_package: None,
            android_app_sha256_cert_fingerprints: Vec::new(),
            mobile_app_return_schemes: Vec::new(),
            mobile_social_redirect_uris: Vec::new(),
            apns_sandbox: true,
            key_provider: "local".to_string(),
            aws_kms_key_arn: None,
            aws_kms_key_arn_previous: None,
            gcp_kms_key_name: None,
            gcp_kms_key_name_previous: None,
            instance_name: "test-backend".to_string(),
            automation_continuation_v2_enabled: false,
            security_rollout: Default::default(),
            admin_mfa_enforcement: Default::default(),
            auth_verification_legacy_cutoff_at: None,
            internal_bind_addr: "127.0.0.1:3002".to_string(),
            metrics_bind_addr: None,
            internal_advertise_url: "http://127.0.0.1:3002".to_string(),
            internal_dispatch_hmac_key: None,
            internal_auth_max_skew_secs: 30,
            internal_nonce_ttl_secs: 120,
            internal_duplex_handshake_timeout_secs: 5,
            node_owner_lease_ttl_secs: 90,
            node_owner_lease_renew_secs: 30,
            cluster_lease_ttl_secs: 30,
            cluster_lease_renew_secs: 10,
            cluster_slot_ttl_secs: 30,
            cluster_slot_renew_secs: 10,
            mcp_notification_poll_interval_ms: 250,
            mcp_notification_ttl_secs: 86_400,
            node_heartbeat_interval_secs: 30,
            node_heartbeat_timeout_secs: 90,
            node_proxy_timeout_secs: 30,
            node_registration_token_ttl_secs: 3600,
            node_pending_credential_ttl_secs: 86_400,
            node_max_per_user: 10,
            node_max_ws_connections: 100,
            node_max_stream_duration_secs: 300,
            node_hmac_signing_enabled: true,
            zoho_lark_transfer_prerelease_drained: false,
            proxy_max_body_size: 100 * 1024 * 1024,
            llm_max_body_size: 10 * 1024 * 1024,
            proxy_stream_idle_timeout_secs: 60,
            ssh_max_sessions_per_user: 4,
            ssh_connect_timeout_secs: 10,
            ssh_max_tunnel_duration_secs: 3600,
            ws_passthrough_max_connections: 200,
            public_proxy_max_body_size:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_MAX_BODY_SIZE,
            public_proxy_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_PROXY_RATE_LIMIT_PER_MINUTE,
            public_mcp_rate_limit_per_minute:
                crate::services::anonymous_endpoint_service::DEFAULT_PUBLIC_MCP_RATE_LIMIT_PER_MINUTE,
            channel_relay_callback_timeout_secs: 30,
            channel_poll_interval_secs: 30,
            channel_relay_max_bots_per_user: 5,
            channel_relay_message_ttl_days: 30,
            channel_media_max_bytes: 20 * 1024 * 1024,
            channel_relay_edit_rate_limit_per_second: 10,
            channel_relay_edit_rate_limit_burst: 20,
            channel_relay_initiate_rate_limit_per_second: 1,
            channel_relay_initiate_rate_limit_burst: 5,
            channel_event_rate_limit_per_second: 100,
            channel_event_rate_limit_burst: 200,
            channel_event_dedup_ttl_secs: 300,
            trigger_rate_limit_per_second: 10,
            trigger_rate_limit_burst: 20,
            trigger_payload_max_bytes: 256 * 1024,
            trigger_delivery_retention_hours: 72,
            oracle_task_retention_days: 30,
            cloud_response_cache_ttl_secs: 0,
            cloud_response_cache_max_entry_bytes: 1024 * 1024,
            cloud_response_cache_max_entries: 256,
            billing_enabled: false,
            sandbox_usage: Default::default(),
            billing_allocations_enabled: false,
            billing_stripe_purchases: None,
            billing_stripe_checkout_buyer_details: false,
            billing_country_tax: Default::default(),
            lago_api_url: None,
            lago_wallet_transfer_v1: false,
            lago_api_key: None,
            lago_plan_code: "starter".to_string(),
            lago_payment_provider_code: None,
            lago_webhook_secret: None,
            billing_fx_max_age_days: 90,
            billing_sg_gst_tax_codes: vec!["sg_gst_9".into()],
            billing_sg_entity_codes: vec![],
            lago_file_origin_allowlist: vec![],
            billing_reconcile_interval_secs: 300,
            billing_rate_cache_ttl_secs: 900,
            billing_reservation_abandon_secs: 600,
            billing_default_overdraft_cap_credits: 0,
            billing_fail_closed: false,
            billing_resale_enabled: false,
            email_auth_enabled: false,
            auto_verify_email: false,
            telemetry_dsn: None,
            telemetry_host: None,
            share_analytics: false,
        }
    }

    fn lark_event_body(token: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema": "2.0",
            "header": {
                "event_id": "ev_123",
                "event_type": "im.message.receive_v1",
                "create_time": "1700000000",
                "token": token
            },
            "event": {
                "sender": {
                    "sender_id": {
                        "open_id": "ou_user123",
                        "name": "Alice"
                    }
                },
                "message": {
                    "message_id": "om_msg456",
                    "chat_id": "oc_chat789",
                    "chat_type": "p2p",
                    "message_type": "text",
                    "content": "{\"text\":\"Hello bot\"}"
                }
            }
        }))
        .unwrap()
    }

    #[derive(Clone)]
    struct CapturedCallbackRequest {
        headers: HeaderMap,
        body: Bytes,
        payload: serde_json::Value,
    }

    async fn spawn_mock_callback_server() -> (
        String,
        Arc<Mutex<Vec<CapturedCallbackRequest>>>,
        oneshot::Sender<()>,
    ) {
        spawn_callback_server_with_outcome("delivered").await
    }

    async fn spawn_callback_server_with_outcome(
        outcome: &str,
    ) -> (
        String,
        Arc<Mutex<Vec<CapturedCallbackRequest>>>,
        oneshot::Sender<()>,
    ) {
        let fail = outcome == "failed";
        let delay = outcome == "timeout";
        let received_requests = Arc::new(Mutex::new(Vec::new()));
        let route_requests = received_requests.clone();
        let app = Router::new().route(
            "/callback",
            post(move |headers: HeaderMap, body: Bytes| {
                let route_requests = route_requests.clone();
                async move {
                    let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    route_requests.lock().await.push(CapturedCallbackRequest {
                        headers,
                        body,
                        payload: parsed,
                    });
                    if delay {
                        tokio::time::sleep(Duration::from_millis(1200)).await;
                    }
                    if fail {
                        StatusCode::BAD_REQUEST
                    } else {
                        StatusCode::ACCEPTED
                    }
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();

        crate::services::platform_native_reply_service::spawn_in_native_scope(async move {
            let _origin = crate::services::resource_adapter::register_test_origin(&format!(
                "http://{}",
                listener.local_addr().unwrap()
            ));
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = shutdown_rx.await;
                })
                .await
                .unwrap();
        });

        (
            format!("http://{address}/callback"),
            received_requests,
            shutdown_tx,
        )
    }

    /// Which NyxBot channel, if any, the receiving route belongs to.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum NyxbotLink {
        None,
        /// A personal bot routed to its owner's NyxBot.
        Personal,
        /// An organization's bot routed to the NyxBot of the admin who linked it.
        LinkedOrg,
    }

    async fn assert_verified_group_mention_passthrough(platform: &str, sender_is_bot: bool) {
        assert_verified_group_mention_relay(platform, sender_is_bot, NyxbotLink::None).await;
    }

    async fn assert_verified_group_mention_relay(
        platform: &str,
        sender_is_bot: bool,
        nyxbot: NyxbotLink,
    ) {
        use crate::crypto::hmac_keys::HmacKeyInit;
        use hmac::{Hmac, Mac};
        use sha2::{Digest, Sha256};

        let db = crate::test_utils::connect_test_database("channel_webhooks")
            .await
            .expect("verified webhook regression requires MongoDB; set NYXID_TEST_DATABASE_URL");
        let mut headers = HeaderMap::new();
        let raw = if platform == "telegram" {
            headers.insert(
                "x-telegram-bot-api-secret-token",
                "telegram-secret".parse().unwrap(),
            );
            serde_json::json!({
                "update_id": 123,
                "message": {
                    "message_id": 456,
                    "from": {"id": 123, "is_bot": sender_is_bot, "first_name": "Unlinked sender"},
                    "chat": {"id": -100789, "type": "supergroup"},
                    "text": "😀 @HelperBot help",
                    "entities": [{"type": "mention", "offset": 3, "length": 10}],
                    "message_thread_id": 42,
                    "reply_to_message": {"message_id": 17}
                }
            })
        } else {
            let mut raw: serde_json::Value =
                serde_json::from_slice(&lark_event_body("verify_token")).unwrap();
            raw["event"]["sender"]["sender_type"] = serde_json::json!("user");
            let message = &mut raw["event"]["message"];
            message["chat_type"] = serde_json::json!("group");
            message["content"] = serde_json::json!(r#"{"text":"@_user_1 help"}"#);
            message["mentions"] = serde_json::json!([{
                "key": "@_user_1", "id": {"open_id": "ou_helper_bot"}, "name": "Helper"
            }]);
            message["thread_id"] = serde_json::json!("omt_thread42");
            message["parent_id"] = serde_json::json!("om_parent17");
            raw
        };
        let (chat_id, sender_id, thread_id, parent_id) = if platform == "telegram" {
            ("-100789", "123", "42", "17")
        } else {
            ("oc_chat789", "ou_user123", "omt_thread42", "om_parent17")
        };

        let key_dir = tempfile::tempdir().unwrap();
        let config = test_config(
            "mongodb://ignored-for-test".to_string(),
            key_dir.path(),
            &"11".repeat(32),
        );
        // Use the process-wide cached test keypair instead of generating a
        // fresh 4096-bit RSA key per test run.
        let jwt_keys = crate::test_utils::cached_test_jwt_keys();
        let encryption_keys = crate::crypto::aes::EncryptionKeys::from_config(&config);
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let bot_id = uuid::Uuid::new_v4().to_string();
        let api_key_id = uuid::Uuid::new_v4().to_string();
        let conversation_id = uuid::Uuid::new_v4().to_string();
        let (callback_url, received_requests, shutdown_tx) = spawn_mock_callback_server().await;

        let mut bot = crate::models::channel_bot::ChannelBot {
            meta_binding: None,
            manager_instance: None,
            diagnostics: Default::default(),
            x_events: None,
            last_verification: None,
            ownership_version: 0,
            guest_access_v1: false,
            guest_access_v1_revision: 0,
            id: bot_id.clone(),
            user_id: user_id.clone(),
            platform: platform.to_string(),
            label: "Receiving bot".to_string(),
            credential_source: "user".to_string(),
            connection_id: None,
            poll_cursor: None,
            poll_lease_until: None,
            last_polled_at: None,
            poll_backoff_until: None,
            poll_error_count: 0,
            last_poll_notice: None,
            error: None,
            credential_continuity: None,
            secret_context_versions: Default::default(),
            registration_pin_encrypted: None,
            webhook_secret_encrypted: None,
            managed_setup: None,
            bot_token_encrypted: vec![0; 16],
            platform_bot_id: if platform == "telegram" {
                "9001"
            } else {
                "cli_test"
            }
            .into(),
            platform_bot_username: if platform == "telegram" {
                "ReceiverBot"
            } else {
                "lark_bot"
            }
            .into(),
            webhook_registered: false,
            webhook_secret_hash: hex::encode(Sha256::digest(b"telegram-secret")),
            app_id: (platform != "telegram").then(|| "cli_test".into()),
            app_secret_encrypted: None,
            lark_verification_token_encrypted: None,
            lark_encrypt_key_encrypted: None,
            forward_url_encrypted: None,
            forward_origin: None,
            public_key: None,
            status: "pending_webhook".to_string(),
            is_active: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        if platform != "telegram" {
            BotSecret::LarkVerificationToken
                .set(&encryption_keys, &mut bot, b"verify_token")
                .await;
        }

        let api_key = crate::models::api_key::ApiKey {
            permission_policy_id: None,
            id: api_key_id.clone(),
            user_id: user_id.clone(),
            name: "agent".to_string(),
            key_prefix: "nyxid_ag".to_string(),
            key_hash: "deadbeef".repeat(8),
            scopes: "read write".to_string(),
            last_used_at: None,
            expires_at: None,
            is_active: true,
            created_at: Utc::now(),
            rotation_predecessor_id: None,
            client_ownership: None,
            machine_external_grants_present: false,
            state_version: 1,
            updated_at: Some(Utc::now()),
            description: None,
            allowed_service_ids: vec![],
            allowed_platform_service_ids: Vec::new(),
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            allowed_node_ids: vec![],
            allow_all_services: false,
            allow_auto_connected_services: false,
            allow_all_nodes: false,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            platform: Some("codex".to_string()),
            callback_url: Some(callback_url),
            purpose: Default::default(),
            scheduled_write_enabled: false,
        };

        let conversation = crate::models::channel_conversation::ChannelConversation {
            activity_callback: None,
            id: conversation_id.clone(),
            user_id: user_id.clone(),
            channel_bot_id: Some(bot_id.clone()),
            platform: platform.to_string(),
            platform_conversation_id: "*".to_string(),
            platform_conversation_type: "private".to_string(),
            platform_sender_id: None,
            agent_api_key_id: api_key_id.clone(),
            default_agent: true,
            allow_agent_initiated: false,
            is_active: true,
            last_message_at: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        db.collection::<crate::models::channel_bot::ChannelBot>(
            crate::models::channel_bot::COLLECTION_NAME,
        )
        .insert_one(&bot)
        .await
        .unwrap();
        db.collection::<crate::models::api_key::ApiKey>(crate::models::api_key::COLLECTION_NAME)
            .insert_one(&api_key)
            .await
            .unwrap();
        db.collection::<crate::models::channel_conversation::ChannelConversation>(
            crate::models::channel_conversation::COLLECTION_NAME,
        )
        .insert_one(&conversation)
        .await
        .unwrap();

        let mut foreign_key = api_key.clone();
        foreign_key.id = uuid::Uuid::new_v4().to_string();
        foreign_key.user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<ApiKey>(API_KEYS)
            .insert_one(&foreign_key)
            .await
            .unwrap();
        let mut mentioned_bot = bot.clone();
        mentioned_bot.id = uuid::Uuid::new_v4().to_string();
        mentioned_bot.user_id = foreign_key.user_id.clone();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &foreign_key.user_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        mentioned_bot.platform_bot_id = if platform == "telegram" {
            "9876"
        } else {
            "cli_mentioned"
        }
        .into();
        mentioned_bot.platform_bot_username = if platform == "telegram" {
            "HelperBot"
        } else {
            "lark_bot"
        }
        .into();
        mentioned_bot.app_id = (platform != "telegram").then(|| "cli_mentioned".into());
        db.collection::<crate::models::channel_bot::ChannelBot>(
            crate::models::channel_bot::COLLECTION_NAME,
        )
        .insert_one(&mentioned_bot)
        .await
        .unwrap();
        let mut foreign_route = conversation.clone();
        foreign_route.id = uuid::Uuid::new_v4().to_string();
        foreign_route.user_id = foreign_key.user_id.clone();
        foreign_route.channel_bot_id = Some(mentioned_bot.id.clone());
        foreign_route.platform_conversation_id = chat_id.to_string();
        foreign_route.platform_sender_id = Some(sender_id.to_string());
        foreign_route.agent_api_key_id = foreign_key.id.clone();
        foreign_route.default_agent = false;
        db.collection::<crate::models::channel_conversation::ChannelConversation>(
            crate::models::channel_conversation::COLLECTION_NAME,
        )
        .insert_one(&foreign_route)
        .await
        .unwrap();

        // No sender identity, OAuth binding, notification link, or user row
        // exists; the only accounts are the two live bot owners.
        assert_eq!(
            db.collection::<mongodb::bson::Document>(crate::models::user::COLLECTION_NAME)
                .count_documents(doc! {"_id":{"$nin":[&user_id,&foreign_key.user_id]}})
                .await
                .unwrap(),
            0
        );
        for collection in ["oauth_broker_bindings", "notification_channels"] {
            assert_eq!(
                db.collection::<mongodb::bson::Document>(collection)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
        }

        let http_client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(1))
            .timeout(std::time::Duration::from_secs(1))
            .build()
            .unwrap();
        let token_exchange_cache = std::sync::Arc::new(
            crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
        );
        let billing = crate::services::billing::BillingService::new(
            db.clone(),
            std::sync::Arc::new(config.clone()),
        );
        let deps = || WebhookHandlerDeps {
            db: &db,
            config: &config,
            billing: &billing,
            jwt_keys: &jwt_keys,
            http_client: &http_client,
            encryption_keys: &encryption_keys,
            token_exchange_cache: &token_exchange_cache,
            telemetry: None,
        };

        let mut invalid_headers = headers.clone();
        let mut invalid_raw = raw.clone();
        if platform == "telegram" {
            invalid_headers.insert(
                "x-telegram-bot-api-secret-token",
                "wrong-secret".parse().unwrap(),
            );
        } else {
            invalid_raw["header"]["token"] = serde_json::json!("wrong-token");
        }
        assert!(
            handle_webhook_inner_with_deps(
                deps(),
                &bot_id,
                platform,
                &invalid_headers,
                &serde_json::to_vec(&invalid_raw).unwrap(),
            )
            .await
            .is_err()
        );
        assert!(received_requests.lock().await.is_empty());
        assert_eq!(
            db.collection::<mongodb::bson::Document>(
                crate::models::channel_message::COLLECTION_NAME
            )
            .count_documents(doc! {})
            .await
            .unwrap(),
            0
        );

        if nyxbot != NyxbotLink::None {
            let mut row = doc! {
                "_id": uuid::Uuid::new_v4().to_string(),
                "user_id": &user_id,
                "channel_bot_id": &bot_id,
                "platform": platform,
                "transport": "gateway",
                "status": "active",
                "route_api_key_id": &api_key_id,
            };
            if nyxbot == NyxbotLink::LinkedOrg {
                // The linking admin owns the NyxBot channel; the org owns the bot.
                row.insert("user_id", uuid::Uuid::new_v4().to_string());
                row.insert("bot_owner_id", &user_id);
            }
            db.collection::<mongodb::bson::Document>(
                crate::models::nyxbot_channel::COLLECTION_NAME,
            )
            .insert_one(row)
            .await
            .unwrap();
        }

        let mut headers = headers.clone();
        let forward = if platform == "lark" && nyxbot == NyxbotLink::Personal {
            use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
            let server = MockServer::start().await;
            let registration =
                crate::services::resource_adapter::register_test_origin(&server.uri());
            let url = format!("{}/receive", server.uri());
            let cipher = crate::crypto::record_field::encrypt(
                &encryption_keys,
                "channel_bots",
                &bot_id,
                &user_id,
                "forward_url_encrypted",
                url.as_bytes(),
            )
            .await
            .unwrap();
            let mut set = doc! {"forward_url_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:cipher}};
            if encryption_keys.contextual_record_writes() {
                set.insert("secret_context_versions.forward_url_encrypted", 3);
            }
            db.collection::<bson::Document>("channel_bots")
                .update_one(doc! {"_id":&bot_id}, doc! {"$set":set})
                .await
                .unwrap();
            for (key, value) in [
                ("content-type", "application/json; charset=UTF-8"),
                ("x-lark-request-timestamp", "00017"),
                ("x-lark-request-nonce", "n-17"),
                ("x-lark-signature", "test-signature"),
                ("authorization", "local-only"),
            ] {
                headers.insert(key, value.parse().unwrap());
            }
            let challenge = serde_json::json!({"type":"url_verification","challenge":"test","token":raw["header"]["token"]});
            let answer = handle_webhook_inner_with_deps(
                deps(),
                &bot_id,
                platform,
                &headers,
                &serde_json::to_vec(&challenge).unwrap(),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(answer["challenge"], "test");
            assert!(server.received_requests().await.unwrap().is_empty());
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(503))
                .up_to_n_times(1)
                .mount(&server)
                .await;
            let failure = handle_webhook_inner_with_deps(
                deps(),
                &bot_id,
                platform,
                &headers,
                &serde_json::to_vec(&raw).unwrap(),
            )
            .await
            .unwrap_err();
            assert!(failure.is::<crate::services::channel_forwarding::Failed>());
            assert_eq!(received_requests.lock().await.len(), 1);
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(204))
                .mount(&server)
                .await;
            Some((server, registration))
        } else {
            None
        };
        let result = handle_webhook_inner_with_deps(
            deps(),
            &bot_id,
            platform,
            &headers,
            &serde_json::to_vec(&raw).unwrap(),
        )
        .await
        .unwrap();

        assert!(result.is_none());
        if let Some((server, _registration)) = forward {
            let attempts = server.received_requests().await.unwrap();
            assert_eq!(attempts.len(), 2);
            for request in attempts {
                assert_eq!(request.body, serde_json::to_vec(&raw).unwrap());
                for key in [
                    "content-type",
                    "x-lark-request-timestamp",
                    "x-lark-request-nonce",
                    "x-lark-signature",
                ] {
                    assert_eq!(request.headers[key], headers[key]);
                }
                assert!(!request.headers.contains_key("authorization"));
            }
        }

        let updated_bot = db
            .collection::<crate::models::channel_bot::ChannelBot>(
                crate::models::channel_bot::COLLECTION_NAME,
            )
            .find_one(doc! { "_id": &bot_id })
            .await
            .unwrap()
            .unwrap();
        if platform == "lark" && nyxbot == NyxbotLink::Personal {
            assert_eq!(updated_bot.diagnostics.forward_consecutive_failures, 0);
            assert_eq!(
                updated_bot.diagnostics.forward_last_failure.as_deref(),
                Some("http_error")
            );
            assert!(updated_bot.diagnostics.forward_last_success_at.is_some());
            let mut display = updated_bot.clone();
            display.forward_origin =
                Some("https://hooks.example.org:8443/secret?token=secret".into());
            assert_eq!(
                crate::services::channel_forwarding::display(&display).as_deref(),
                Some("https://hooks.example.org:8443/…")
            );
        }
        assert_eq!(updated_bot.status, "active");
        assert!(updated_bot.webhook_registered);
        assert_eq!(
            updated_bot.diagnostics.last_inbound_source.as_deref(),
            Some("webhook")
        );
        assert_eq!(
            updated_bot.diagnostics.last_route_result.as_deref(),
            Some("matched")
        );

        let stored_count = db
            .collection::<crate::models::channel_message::ChannelMessage>(
                crate::models::channel_message::COLLECTION_NAME,
            )
            .count_documents(doc! { "channel_bot_id": &bot_id, "direction": "inbound" })
            .await
            .unwrap();
        assert_eq!(stored_count, 1);

        // The handler awaits the callback's 202, so the capture is already complete.
        let delivered = received_requests.lock().await.clone();
        assert_eq!(delivered.len(), 1);
        let request = &delivered[0];
        let payload = &request.payload;
        assert_eq!(payload["agent"]["api_key_id"], api_key_id);
        assert_ne!(payload["agent"]["api_key_id"], foreign_key.id);
        assert_eq!(payload["conversation"]["id"], conversation_id);
        assert_eq!(payload["conversation"]["platform_id"], chat_id);
        assert_eq!(payload["conversation"]["type"], "group");
        assert_eq!(payload["sender"]["platform_id"], sender_id);
        assert_eq!(payload["thread_id"], thread_id);
        assert_eq!(payload["reply_to_platform_message_id"], parent_id);
        assert_eq!(payload["raw_platform_data"], raw);
        if platform == "telegram" {
            assert_eq!(
                payload["raw_platform_data"]["message"]["entities"],
                raw["message"]["entities"]
            );
        } else {
            assert_eq!(
                payload["raw_platform_data"]["event"]["message"]["mentions"][0]["id"]["open_id"],
                "ou_helper_bot"
            );
        }

        let callback_token = request.headers["X-NyxID-Callback-Token"].to_str().unwrap();
        let callback_claims =
            crate::crypto::jwt::validate_relay_callback_token(&jwt_keys, &config, callback_token)
                .unwrap();
        assert_eq!(
            callback_claims.body_sha256,
            hex::encode(Sha256::digest(&request.body))
        );
        assert_eq!(callback_claims.api_key_id, api_key_id);
        assert_eq!(callback_claims.message_id, payload["message_id"]);
        assert_eq!(callback_claims.jti, payload["correlation_id"]);
        let mut hmac = Hmac::<Sha256>::new_from_slice(api_key.key_hash.as_bytes()).unwrap();
        hmac.update(&request.body);
        hmac.verify_slice(
            &hex::decode(request.headers["X-NyxID-Signature"].to_str().unwrap()).unwrap(),
        )
        .unwrap();

        if nyxbot == NyxbotLink::LinkedOrg {
            // The gateway binds this token to the linking admin and would
            // refuse the org-subject token with HTTP 401.
            assert!(!request.headers.contains_key("X-NyxID-User-Token"));
        } else {
            let owner_claims = crate::crypto::jwt::verify_token(
                &jwt_keys,
                &config,
                request.headers["X-NyxID-User-Token"].to_str().unwrap(),
            )
            .unwrap();
            assert_eq!(owner_claims.sub, user_id);
            assert_eq!(owner_claims.relay, Some(true));
            assert_eq!(
                owner_claims.relay_api_key_id.as_deref(),
                Some(api_key_id.as_str())
            );
            assert_eq!(owner_claims.relay_allow_all_services, Some(false));
            assert_eq!(owner_claims.relay_allow_all_nodes, Some(false));
            assert_eq!(owner_claims.relay_allowed_service_ids, Some(vec![]));
            assert_eq!(owner_claims.relay_allowed_node_ids, Some(vec![]));
        }

        let stored = db
            .collection::<mongodb::bson::Document>(crate::models::channel_message::COLLECTION_NAME)
            .find_one(doc! {"_id": payload["message_id"].as_str().unwrap()})
            .await
            .unwrap()
            .unwrap();
        for content_field in ["text", "raw_platform_data", "mentions"] {
            assert!(!stored.contains_key(content_field));
        }
        // Current-main retains attachment routing metadata, never content.
        assert!(stored.get_array("attachments").unwrap().is_empty());
        assert_eq!(stored.get_str("agent_api_key_id").unwrap(), api_key_id);
        assert_eq!(stored.get_str("callback_status").unwrap(), "delivered");
        let reply_token = payload
            .get("reply_token")
            .and_then(|value| value.as_str())
            .expect("callback payload should include reply_token");
        let claims =
            crate::crypto::jwt::validate_relay_reply_token(&jwt_keys, &config, reply_token)
                .expect("reply_token should validate");
        assert_eq!(claims.api_key_id, api_key_id);
        assert_eq!(claims.conversation_id, conversation_id);
        assert_eq!(
            claims.inbound_message_id,
            payload["message_id"].as_str().expect("payload message id")
        );
        assert_eq!(claims.platform, platform);
        let current = channel_bot_service::get_bot(&db, &bot_id).await.unwrap();
        crate::services::channel_bot_health::assert_healthy_handoff(
            &db,
            &current,
            crate::models::channel_message::COLLECTION_NAME,
        )
        .await;

        let _ = shutdown_tx.send(());

        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn valid_lark_group_mentions_reach_receiving_bot_without_sender_binding() {
        assert_verified_group_mention_passthrough("lark", false).await;
    }

    #[tokio::test]
    async fn valid_telegram_group_mentions_reach_receiving_bot_without_sender_binding() {
        assert_verified_group_mention_passthrough("telegram", false).await;
    }

    #[tokio::test]
    async fn delivered_telegram_bot_message_preserves_group_mentions() {
        // A delivered-update fixture cannot prove that Telegram delivers a bot's message live.
        assert_verified_group_mention_passthrough("telegram", true).await;
    }

    #[tokio::test]
    async fn org_bot_linked_to_nyxbot_relays_without_user_token() {
        for platform in ["lark", "telegram"] {
            assert_verified_group_mention_relay(platform, false, NyxbotLink::LinkedOrg).await;
        }
    }

    #[tokio::test]
    async fn lark_forward_retry_preserves_original_request_and_personal_callback_token() {
        assert_verified_group_mention_relay("lark", false, NyxbotLink::Personal).await;
    }

    // ── lark_event_body helper tests ────────────────────────────────────

    #[test]
    fn lark_event_body_produces_valid_json() {
        let body = lark_event_body("my_token");
        let parsed: serde_json::Value =
            serde_json::from_slice(&body).expect("lark_event_body should produce valid JSON");
        assert_eq!(parsed["schema"], "2.0");
        assert_eq!(parsed["header"]["token"], "my_token");
        assert_eq!(parsed["header"]["event_type"], "im.message.receive_v1");
    }

    #[test]
    fn lark_event_body_contains_expected_message_fields() {
        let body = lark_event_body("tok");
        let parsed: serde_json::Value = serde_json::from_slice(&body).unwrap();

        let sender = &parsed["event"]["sender"]["sender_id"];
        assert_eq!(sender["open_id"], "ou_user123");

        let message = &parsed["event"]["message"];
        assert_eq!(message["message_id"], "om_msg456");
        assert_eq!(message["chat_id"], "oc_chat789");
        assert_eq!(message["chat_type"], "p2p");
        assert_eq!(message["message_type"], "text");
        assert_eq!(message["content"], r#"{"text":"Hello bot"}"#);
    }

    #[test]
    fn lark_event_body_token_is_parameterized() {
        let body_a = lark_event_body("token_a");
        let body_b = lark_event_body("token_b");
        let parsed_a: serde_json::Value = serde_json::from_slice(&body_a).unwrap();
        let parsed_b: serde_json::Value = serde_json::from_slice(&body_b).unwrap();
        assert_eq!(parsed_a["header"]["token"], "token_a");
        assert_eq!(parsed_b["header"]["token"], "token_b");
        assert_ne!(body_a, body_b);
    }

    // ── PlatformVerifySecrets default ───────────────────────────────────

    #[test]
    fn platform_verify_secrets_default_is_all_none() {
        let secrets = crate::services::channel_platform::PlatformVerifySecrets::default();
        assert!(secrets.get("app_secret").is_none());
        assert!(secrets.get("verification_token").is_none());
        assert!(secrets.get("encrypt_key").is_none());
    }

    // ── WebhookHandlerDeps lifetime wiring ──────────────────────────────

    #[test]
    fn test_config_produces_expected_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(
            "mongodb://localhost:27017/test".to_string(),
            dir.path(),
            &"ab".repeat(32),
        );
        assert_eq!(config.port, 3001);
        assert_eq!(config.base_url, "http://localhost:3001");
        assert_eq!(config.frontend_url, "http://localhost:3000");
        assert_eq!(config.jwt_access_ttl_secs, 900);
        assert_eq!(config.jwt_refresh_ttl_secs, 604800);
        assert_eq!(config.jwt_relay_reply_ttl_secs, 1800);
        assert_eq!(config.jwt_relay_callback_ttl_secs, 300);
        assert_eq!(config.rate_limit_per_second, 10);
        assert_eq!(config.rate_limit_burst, 30);
        assert_eq!(config.channel_relay_callback_timeout_secs, 30);
        assert_eq!(config.channel_relay_max_bots_per_user, 5);
        assert_eq!(config.channel_relay_message_ttl_days, 30);
        assert_eq!(config.channel_event_rate_limit_per_second, 100);
        assert_eq!(config.channel_event_dedup_ttl_secs, 300);
        assert!(!config.auto_verify_email);
    }

    // ── hash_conversation_id determinism and format ─────────────────────

    #[test]
    fn hash_conversation_id_is_deterministic() {
        let a = crate::handlers::channel_bots::hash_conversation_id("oc_chat789");
        let b = crate::handlers::channel_bots::hash_conversation_id("oc_chat789");
        assert_eq!(a, b);
    }

    #[test]
    fn hash_conversation_id_produces_hex_string() {
        let hash = crate::handlers::channel_bots::hash_conversation_id("test-conv-id");
        // SHA-256 truncated to 8 bytes => 16 hex chars
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn hash_conversation_id_different_inputs_produce_different_hashes() {
        let a = crate::handlers::channel_bots::hash_conversation_id("conv-a");
        let b = crate::handlers::channel_bots::hash_conversation_id("conv-b");
        assert_ne!(a, b);
    }

    #[test]
    fn hash_conversation_id_empty_string() {
        let hash = crate::handlers::channel_bots::hash_conversation_id("");
        assert_eq!(hash.len(), 16);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    // ── should_sample_event determinism ─────────────────────────────────

    #[test]
    fn should_sample_event_is_deterministic() {
        use crate::telemetry::should_sample_event;
        let a = should_sample_event("channel.message_received", "conv-hash-abc", 10);
        let b = should_sample_event("channel.message_received", "conv-hash-abc", 10);
        assert_eq!(a, b);
    }

    #[test]
    fn should_sample_event_100_percent_always_true() {
        use crate::telemetry::should_sample_event;
        assert!(should_sample_event("any_event", "any_id", 100));
    }

    #[test]
    fn should_sample_event_0_percent_always_false() {
        use crate::telemetry::should_sample_event;
        assert!(!should_sample_event("any_event", "any_id", 0));
    }

    // ── Discord interaction type detection (inline logic test) ──────────

    #[test]
    fn discord_interaction_type_detection() {
        // The handler checks if type == 2 or type == 4 for interactions.
        let command_body = serde_json::json!({"type": 2, "data": {}});
        let component_body = serde_json::json!({"type": 4, "data": {}});
        let message_body = serde_json::json!({"type": 0, "content": "hello"});
        let ping_body = serde_json::json!({"type": 1});

        let is_interaction = |v: &serde_json::Value| -> bool {
            v.get("type")
                .and_then(|t| t.as_u64())
                .is_some_and(|t| t == 2 || t == 4)
        };

        assert!(is_interaction(&command_body));
        assert!(is_interaction(&component_body));
        assert!(!is_interaction(&message_body));
        assert!(!is_interaction(&ping_body));
    }

    // ── Mock callback server spawn test ─────────────────────────────────

    #[tokio::test]
    async fn mock_callback_server_accepts_post() {
        let (url, received, shutdown_tx) = spawn_mock_callback_server().await;

        let client = reqwest::Client::new();
        let response = client
            .post(&url)
            .json(&serde_json::json!({"test": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 202);

        let snapshot = received.lock().await;
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0].payload["test"], true);

        let _ = shutdown_tx.send(());
    }
}

#[cfg(test)]
mod whatsapp_activation_tests {
    use super::*;
    use crate::crypto::hmac_keys::HmacKeyInit;
    use crate::handlers::credential_record_fixtures::BotSecret;
    use hmac::{Hmac, Mac};
    use serde_json::json;
    use sha2::Sha256;

    async fn whatsapp_phone() -> (AppState, String, serde_json::Value) {
        let db = crate::test_utils::connect_transaction_test_database("wa_activation_shapes").await;
        let state = crate::test_utils::test_app_state(db.clone());
        let id = uuid::Uuid::new_v4().to_string();
        BotSecret::AppSecret.insert(
            &db,
            &state.encryption_keys,
            doc! {
                "_id": &id,
                "user_id": uuid::Uuid::new_v4().to_string(),
                "platform": "whatsapp",
                "label": "test",
                "platform_bot_id": "123",
                "platform_bot_username": "+123",
                "app_id": "456",
                "bot_token_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: vec![1] },
                "webhook_secret_hash": "unused",
                "webhook_registered": false,
                "status": "pending_webhook",
                "is_active": true,
                "created_at": bson::DateTime::now(),
                "updated_at": bson::DateTime::now(),
            },
            b"test-app-secret",
        ).await;
        let valid = json!({"object":"whatsapp_business_account","entry":[{"id":"456","changes":[{"field":"messages","value":{
            "messaging_product":"whatsapp","metadata":{"phone_number_id":"123"},
            "messages":[{"id":"wamid.1","from":"789","type":"text","text":{"body":"hello"}}]
        }}]}]});
        (state, id, valid)
    }

    #[tokio::test]
    async fn signed_unrelated_or_empty_payloads_do_not_activate_a_phone() {
        let (state, id, valid) = whatsapp_phone().await;
        let db = &state.db;
        for (pointer, value) in [
            ("/object", json!("other")),
            ("/entry/0/id", json!("other")),
            ("/entry/0/id", json!(null)),
            ("/entry/0/changes/0/field", json!("other")),
            ("/entry/0/changes/0/value/messaging_product", json!("other")),
            (
                "/entry/0/changes/0/value/metadata/phone_number_id",
                json!("999"),
            ),
            ("/entry/0/changes/0/value/messages", json!([])),
            ("/entry/0/changes/0/value/messages/0/id", json!("")),
            ("/entry/0/changes/0/value/messages/0/from", json!("")),
        ] {
            let mut invalid = valid.clone();
            *invalid.pointer_mut(pointer).unwrap() = value;
            deliver(&state, &id, &invalid).await;
            let bot = channel_bot_service::get_bot(db, &id).await.unwrap();
            assert_eq!(
                bot.status, "pending_webhook",
                "activated for invalid {pointer}"
            );
            assert!(!bot.webhook_registered);
        }
        let valid_status = json!({"id":"wamid.status", "recipient_id":"789", "status":"read", "timestamp":chrono::Utc::now().timestamp().to_string()});
        for (field, value) in [
            ("id", json!("")),
            ("id", json!("x".repeat(513))),
            ("timestamp", json!(i64::MAX.to_string())),
            ("timestamp", json!("-1")),
            ("recipient_id", json!("")),
            ("recipient_id", json!("1".repeat(33))),
            ("recipient_type", json!("group")),
            ("recipient_participant_id", json!("789")),
        ] {
            let mut status = valid_status.clone();
            status[field] = value;
            let mut payload = valid.clone();
            let value = &mut payload["entry"][0]["changes"][0]["value"];
            value["messages"] = json!([]);
            value["statuses"] = json!([status]);
            deliver(&state, &id, &payload).await;
            assert_eq!(
                channel_bot_service::get_bot(db, &id).await.unwrap().status,
                "pending_webhook",
                "invalid status {field}"
            );
            assert_eq!(
                db.collection::<bson::Document>(crate::models::channel_delivery::COLLECTION_NAME)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
        }
        // A signed, matching status-only event both activates and records metadata.
        let mut status_payload = valid.clone();
        status_payload["entry"][0]["changes"][0]["value"]["messages"] = json!([]);
        status_payload["entry"][0]["changes"][0]["value"]["statuses"] = json!([valid_status]);
        deliver(&state, &id, &status_payload).await;
        assert_eq!(
            channel_bot_service::get_bot(db, &id).await.unwrap().status,
            "active"
        );
        let receipt = db
            .collection::<crate::models::channel_delivery::DeliveryReceipt>(
                crate::models::channel_delivery::COLLECTION_NAME,
            )
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.bot_id, id);
        assert_eq!(receipt.phone_number_id, "123");
        assert_eq!(receipt.waba_id.as_deref(), Some("456"));
        assert_eq!(receipt.recipient_id, "789");
        assert!(receipt.times.read_at.is_some());
        for (pointer, replacement) in [
            ("/object", "other"),
            ("/entry/0/id", "999"),
            ("/entry/0/changes/0/field", "other"),
            ("/entry/0/changes/0/value/messaging_product", "other"),
            ("/entry/0/changes/0/value/metadata/phone_number_id", "999"),
        ] {
            let mut wrong = status_payload.clone();
            *wrong.pointer_mut(pointer).unwrap() = json!(replacement);
            wrong["entry"][0]["changes"][0]["value"]["statuses"][0]["id"] =
                json!("wamid.unrelated");
            deliver(&state, &id, &wrong).await;
        }
        assert!(
            handle_webhook_inner(
                &state,
                &id,
                "whatsapp",
                &HeaderMap::new(),
                &serde_json::to_vec(&status_payload).unwrap()
            )
            .await
            .is_err()
        );
        assert_eq!(
            db.collection::<bson::Document>(crate::models::channel_delivery::COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn whatsapp_gateway_owned_relay_messages_report_conflict_in_health() {
        let (state, id, mut payload) = whatsapp_phone().await;
        let bot = channel_bot_service::get_bot(&state.db, &id).await.unwrap();
        state
            .db
            .collection::<bson::Document>(crate::models::channel_whatsapp_native::COLLECTION_NAME)
            .insert_one(
                doc! {"_id":&id,"owner_id":&bot.user_id,"ownership_version":bot.ownership_version,
                "meta_app_id":"111","waba_id":"456","phone_number_id":"123","dedicated_app":true,
                "updated_at":bson::DateTime::now(),"callback":{"phase":"gateway"}},
            )
            .await
            .unwrap();
        let message = &mut payload["entry"][0]["changes"][0]["value"]["messages"][0];
        *message = json!({"id":"wamid.image","from":"789","timestamp":"1794558120",
            "type":"image","image":{"id":"555","mime_type":"image/jpeg"}});
        deliver(&state, &id, &payload).await;
        let bot = channel_bot_service::get_bot(&state.db, &id).await.unwrap();
        let health = crate::handlers::channel_bots::health_for(&bot, true, true);
        assert_eq!(
            health.diagnostics.failure_reason.as_deref(),
            Some("native_gateway_relay_conflict")
        );
        assert!(health.diagnostics.last_webhook_at.is_some());
        assert!(health.diagnostics.last_route_at.is_none());
        assert!(health.diagnostics.last_inbound_at.is_none());
        assert_eq!(health.recommended_action, "verify");
        state.db.drop().await.unwrap();
    }

    async fn deliver(state: &AppState, id: &str, payload: &serde_json::Value) {
        let body = serde_json::to_vec(payload).unwrap();
        let mut mac = Hmac::<Sha256>::new_from_slice(b"test-app-secret").unwrap();
        mac.update(&body);
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-hub-signature-256",
            format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
                .parse()
                .unwrap(),
        );
        handle_webhook_inner(state, id, "whatsapp", &headers, &body)
            .await
            .unwrap();
    }
}

#[cfg(test)]
#[path = "channel_webhook_diagnostics_tests.rs"]
mod diagnostics_tests;

#[cfg(test)]
#[path = "channel_webhook_admission_tests.rs"]
mod admission_tests;

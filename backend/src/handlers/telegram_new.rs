use axum::{
    Extension, Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
};
use serde::{Deserialize, Serialize};
use tokio::sync::Semaphore;
use zeroize::Zeroizing;

use crate::models::telegram_bot_request::{TelegramBotRequest, TelegramRequestStatus as Status};
use crate::services::{
    audit_service, telegram_new_api::TelegramApi, telegram_new_service::TelegramNewService,
};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::{AuthMethod, AuthUser},
};

// Chat delivery must not occupy Telegram's single manager webhook connection.
pub(crate) static MANAGER_CHANNEL_DELIVERIES: Semaphore = Semaphore::const_new(32);

pub(crate) fn service(state: &AppState) -> TelegramNewService<'_> {
    TelegramNewService {
        manager_id: None,
        db: &state.db,
        keys: &state.encryption_keys,
        config: &state.config,
        api: TelegramApi::new(&state.http_client),
    }
}

fn human(auth: &AuthUser) -> AppResult<String> {
    if !matches!(
        auth.auth_method,
        AuthMethod::Session | AuthMethod::AccessToken
    ) || auth.acting_client_id.is_some()
    {
        return Err(AppError::Forbidden(
            "Telegram creation requires a human account".into(),
        ));
    }
    Ok(auth.user_id.to_string())
}

async fn limit(state: &AppState, actor: &str) -> AppResult<()> {
    limit_bucket(state, actor, "telegram_new_creation", 5).await
}

async fn limit_bucket(state: &AppState, actor: &str, bucket: &str, requests: u32) -> AppResult<()> {
    if !crate::mw::rate_limit::PerKeyRateLimiter::with_db(state.db.clone(), bucket, requests, 60)
        .check_shared(actor)
        .await?
    {
        return Err(AppError::RateLimited);
    }
    Ok(())
}

fn private_headers() -> HeaderMap {
    HeaderMap::from_iter([
        (header::CACHE_CONTROL, "no-store".parse().unwrap()),
        (header::REFERRER_POLICY, "no-referrer".parse().unwrap()),
    ])
}

#[derive(Serialize)]
pub struct RequestResponse {
    pub id: String,
    pub status: Status,
    pub revision: i64,
    pub label: String,
    pub owner_user_id: String,
    pub expires_at: String,
    pub telegram_bot_id: Option<String>,
    pub bot_username: Option<String>,
    pub channel_bot_id: Option<String>,
    pub auto_connect: bool,
    pub connection_error: Option<String>,
    pub prompt_delivery: Option<PromptDeliveryResponse>,
    pub can_open_creation_form: bool,
    pub setup_notice: Option<SetupNoticeResponse>,
    pub username_suggestions: Vec<String>,
}

#[derive(Serialize)]
pub struct SetupNoticeResponse {
    pub reason: &'static str,
    pub message: &'static str,
    pub status_url: String,
    pub new_setup_url: String,
    pub agent_url: Option<String>,
}

impl From<crate::services::telegram_new_service::SetupNotice> for SetupNoticeResponse {
    fn from(notice: crate::services::telegram_new_service::SetupNotice) -> Self {
        Self {
            reason: notice.reason,
            message: notice.message,
            status_url: notice.status_url,
            new_setup_url: notice.new_setup_url,
            agent_url: notice.agent_url,
        }
    }
}

#[derive(Serialize)]
pub struct PromptDeliveryResponse {
    pub attempt_id: String,
    pub phase: crate::models::telegram_bot_request::PromptPhase,
    pub outcome: crate::models::telegram_bot_request::PromptOutcome,
    pub attempted_at: String,
    pub completed_at: Option<String>,
    pub failure: Option<crate::models::telegram_bot_request::TelegramFailure>,
    pub reason: Option<crate::models::telegram_bot_request::TelegramReason>,
    pub http_status: Option<u16>,
    pub error_code: Option<i32>,
    pub retry_after: Option<u32>,
}

impl From<TelegramBotRequest> for RequestResponse {
    fn from(request: TelegramBotRequest) -> Self {
        let username_suggestions =
            crate::services::telegram_new_service::username_suggestions(&request);
        let approved = matches!(
            request.status,
            Status::Ready | Status::Provisioning | Status::Connected | Status::Suspended
        );
        // Live hosted context cannot be established by a request-only conversion.
        // HTTP responses opt in through projected_request below.
        let can_open_creation_form = false;
        let prompt_delivery = request.prompt_delivery.map(|prompt| {
            use crate::models::telegram_bot_request::PromptOutcome;
            let outcome = if prompt.outcome == PromptOutcome::Sending
                && prompt.attempted_at
                    + chrono::Duration::seconds(
                        crate::services::telegram_new_service::PROMPT_HORIZON_SECS,
                    )
                    <= chrono::Utc::now()
            {
                PromptOutcome::Unknown
            } else {
                prompt.outcome
            };
            PromptDeliveryResponse {
                attempt_id: prompt.attempt_id,
                phase: prompt.phase,
                outcome,
                attempted_at: prompt.attempted_at.to_rfc3339(),
                completed_at: prompt.completed_at.map(|time| time.to_rfc3339()),
                failure: prompt.diagnostic.as_ref().map(|d| d.failure),
                reason: prompt.diagnostic.as_ref().map(|d| d.reason),
                http_status: prompt.diagnostic.as_ref().and_then(|d| d.http_status),
                error_code: prompt.diagnostic.as_ref().and_then(|d| d.error_code),
                retry_after: prompt.diagnostic.as_ref().and_then(|d| d.retry_after),
            }
        });
        Self {
            username_suggestions,
            setup_notice: None,
            prompt_delivery,
            can_open_creation_form,
            auto_connect: request.auto_connect,
            connection_error: request.connection_error,
            channel_bot_id: matches!(
                request.status,
                Status::Provisioning | Status::Connected | Status::Suspended
            )
            .then(|| request.id.clone()),
            id: request.id,
            status: request.status,
            revision: request.revision,
            label: request.label,
            owner_user_id: request.owner_user_id,
            expires_at: request.expires_at.to_rfc3339(),
            telegram_bot_id: request
                .telegram_bot_id
                .filter(|_| approved)
                .map(|id| id.to_string()),
            bot_username: request.bot_username.filter(|_| approved),
        }
    }
}

pub(crate) async fn projected_request(
    state: &AppState,
    request: TelegramBotRequest,
) -> AppResult<RequestResponse> {
    let eligible = service(state).can_open_creation_form(&request).await?;
    let notice = service(state).setup_notice(&request).await?;
    let mut response = RequestResponse::from(request);
    response.can_open_creation_form = eligible && notice.is_none();
    response.setup_notice = notice.map(Into::into);
    Ok(response)
}

#[derive(Serialize)]
pub struct ConfigurationResponse {
    pub available: bool,
    pub manager_username: Option<String>,
    pub request: Option<RequestResponse>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BeginRequest {
    pub label: String,
    pub target_org_id: Option<String>,
    #[serde(default)]
    pub auto_connect: bool,
}

#[derive(Deserialize)]
pub struct ConfigurationQuery {
    pub request_id: Option<uuid::Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmRequest {
    pub telegram_bot_id: String,
    pub revision: i64,
}

#[derive(Serialize)]
pub struct LaunchResponse {
    pub request: RequestResponse,
    pub launch_url: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimCodeRequest {
    pub code: Zeroizing<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedeemClaimRequest {
    pub code: Zeroizing<String>,
    pub label: String,
    pub target_org_id: Option<String>,
}

#[derive(Serialize)]
pub struct ClaimPreviewResponse {
    pub bot_username: String,
    pub expires_at: String,
}

pub async fn preview_claim(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<ClaimCodeRequest>,
) -> AppResult<(HeaderMap, Json<ClaimPreviewResponse>)> {
    let actor = human(&auth)?;
    limit_bucket(&state, &actor, "telegram_new_claim_preview", 30).await?;
    let claim = service(&state).preview_claim(&actor, &body.code).await?;
    Ok((
        private_headers(),
        Json(ClaimPreviewResponse {
            bot_username: claim.bot_username,
            expires_at: claim.expires_at.to_rfc3339(),
        }),
    ))
}

pub async fn redeem_claim(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<RedeemClaimRequest>,
) -> AppResult<(StatusCode, HeaderMap, Json<RequestResponse>)> {
    let actor = human(&auth)?;
    limit(&state, &actor).await?;
    let owner =
        super::channel_bots::resolve_create_owner(&state, &actor, body.target_org_id.as_deref())
            .await?;
    let request = service(&state)
        .redeem_claim(&actor, &owner, &body.code, &body.label)
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        private_headers(),
        Json(projected_request(&state, request).await?),
    ))
}

pub async fn configuration(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ConfigurationQuery>,
) -> AppResult<(HeaderMap, Json<ConfigurationResponse>)> {
    let actor = human(&auth)?;
    let request = match query.request_id {
        Some(id) => Some(service(&state).get(&actor, &id.to_string()).await?),
        None => service(&state).current(&actor).await?,
    };
    let manager = request
        .as_ref()
        .map(|request| request.manager_bot_id.to_string());
    let row =
        crate::services::telegram_manager_registry::load(&state.db, manager.as_deref()).await?;
    let available = row.as_ref().is_some_and(|row| {
        row.fields.get("webhook_ready").is_some_and(|v| v == "true")
            && row.secrets.contains_key("manager_bot_token")
    });
    Ok((
        private_headers(),
        Json(ConfigurationResponse {
            available,
            manager_username: row.and_then(|row| row.fields.get("manager_username").cloned()),
            request: match request {
                Some(request) => Some(projected_request(&state, request).await?),
                None => None,
            },
        }),
    ))
}

pub async fn begin(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<BeginRequest>,
) -> AppResult<(HeaderMap, Json<LaunchResponse>)> {
    let actor = human(&auth)?;
    limit(&state, &actor).await?;
    let owner =
        super::channel_bots::resolve_create_owner(&state, &actor, body.target_org_id.as_deref())
            .await?;
    let (request, launch_url) = service(&state)
        .begin(&actor, &owner, &body.label, body.auto_connect)
        .await?;
    audit_service::log_for_user(
        state.db.clone(),
        &auth,
        "telegram_bot_creation_started",
        Some(serde_json::json!({"request_id": request.id, "owner_user_id": owner})),
    );
    Ok((
        private_headers(),
        Json(LaunchResponse {
            request: projected_request(&state, request).await?,
            launch_url,
        }),
    ))
}

pub async fn get(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<(HeaderMap, Json<RequestResponse>)> {
    let actor = human(&auth)?;
    Ok((
        private_headers(),
        Json(projected_request(&state, service(&state).get(&actor, &id).await?).await?),
    ))
}

pub async fn launch(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<(HeaderMap, Json<LaunchResponse>)> {
    let actor = human(&auth)?;
    limit(&state, &actor).await?;
    let launch_url = service(&state).launch(&actor, &id).await?;
    Ok((
        private_headers(),
        Json(LaunchResponse {
            request: projected_request(&state, service(&state).get(&actor, &id).await?).await?,
            launch_url,
        }),
    ))
}

#[derive(Serialize)]
pub struct CreationLinkResponse {
    pub request: RequestResponse,
    pub creation_url: String,
    pub username_suggestions: Vec<UsernameSuggestionResponse>,
}

#[derive(Serialize)]
pub struct UsernameSuggestionResponse {
    pub username: String,
    pub creation_url: String,
}

pub async fn creation_link(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: Bytes,
) -> AppResult<(HeaderMap, Json<CreationLinkResponse>)> {
    let actor = human(&auth)?;
    limit(&state, &actor).await?;
    if !body.is_empty() {
        return Err(AppError::BadRequest(
            "This action accepts no parameters".into(),
        ));
    }
    let (request, creation_url) = service(&state).creation_link(&actor, &id).await?;
    let username_suggestions =
        crate::services::telegram_new_service::creation_suggestions(&request, &creation_url)?
            .into_iter()
            .map(|(username, creation_url)| UsernameSuggestionResponse {
                username,
                creation_url,
            })
            .collect();
    Ok((
        private_headers(),
        Json(CreationLinkResponse {
            request: projected_request(&state, request).await?,
            creation_url,
            username_suggestions,
        }),
    ))
}

pub async fn regenerate_username(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    body: Bytes,
) -> AppResult<(HeaderMap, Json<RequestResponse>)> {
    let actor = human(&auth)?;
    limit(&state, &actor).await?;
    if !body.is_empty() {
        return Err(AppError::BadRequest(
            "This action accepts no parameters".into(),
        ));
    }
    let request = service(&state).regenerate_username(&actor, &id).await?;
    Ok((
        private_headers(),
        Json(projected_request(&state, request).await?),
    ))
}

pub async fn cancel(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    service(&state).cancel(&human(&auth)?, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn connect(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<ConfirmRequest>,
) -> AppResult<(HeaderMap, Json<RequestResponse>)> {
    let actor = human(&auth)?;
    limit(&state, &actor).await?;
    let bot_id = body
        .telegram_bot_id
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| AppError::ValidationError("Invalid Telegram bot ID".into()))?;
    let bot = service(&state)
        .connect(&actor, &id, bot_id, body.revision)
        .await?;
    let request = service(&state).get(&actor, &id).await?;
    if !request.auto_connect {
        audit_service::log_for_user(
            state.db.clone(),
            &auth,
            "channel_bot_created",
            Some(
                serde_json::json!({"bot_id": bot.id, "platform": bot.platform, "owner_user_id": bot.user_id}),
            ),
        );
    }
    Ok((
        private_headers(),
        Json(projected_request(&state, request).await?),
    ))
}

pub async fn webhook(
    State(state): State<AppState>,
    headers: HeaderMap,
    producers: Option<
        Extension<
            std::sync::Arc<crate::services::platform_manager_contract::PlatformManagerProducers>,
        >,
    >,
    body: Bytes,
) -> AppResult<StatusCode> {
    webhook_with_producers(
        &state,
        &service(&state),
        &headers,
        &body,
        producers.map(|Extension(value)| value),
    )
    .await
}

#[cfg(test)]
pub(crate) async fn webhook_with_service(
    state: &AppState,
    service: &TelegramNewService<'_>,
    headers: &HeaderMap,
    body: &[u8],
) -> AppResult<StatusCode> {
    webhook_with_producers(state, service, headers, body, None).await
}

pub(crate) async fn webhook_with_producers(
    state: &AppState,
    service: &TelegramNewService<'_>,
    headers: &HeaderMap,
    body: &[u8],
    producers: Option<
        std::sync::Arc<crate::services::platform_manager_contract::PlatformManagerProducers>,
    >,
) -> AppResult<StatusCode> {
    let admission_deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    if let Some((bot, update)) = service.webhook(headers, body).await? {
        match crate::services::platform_manager_transport::dispatch_update(
            state, producers, &bot, &update, service,
        )
        .await
        {
            Ok(crate::services::platform_manager_transport::ManagerDispatch::Handled) => {
                return Ok(StatusCode::OK);
            }
            Ok(
                crate::services::platform_manager_transport::ManagerDispatch::LegacyConfirmation,
            ) => {
                // This explicit compatibility handoff never falls through to guide/owner routing.
                return match super::platform_binding::handle_command(state, &bot, &update, service)
                    .await
                {
                    Ok(_) => Ok(StatusCode::OK),
                    Err(error) => Ok(native_dispatch_status(&error)),
                };
            }
            Ok(crate::services::platform_manager_transport::ManagerDispatch::NotOptedIn) => {}
            Err(error) => {
                tracing::warn!(bot_id=%bot.id, error_code=error.error_code(), "Personal manager dispatch refused");
                return Ok(native_dispatch_status(&error));
            }
        }
        let legacy_update = legacy_setup_update(&update);
        let legacy = legacy_update.as_ref().unwrap_or(&update);
        match super::platform_binding::handle_command(state, &bot, legacy, service).await {
            Ok(true) => return Ok(StatusCode::OK),
            Ok(false) if legacy_update.is_some() => return Ok(StatusCode::OK),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(bot_id = %bot.id, error_code = error.error_code(), "Platform binding command refused");
                return Ok(native_dispatch_status(&error));
            }
        }
        if update["message"]["text"]
            .as_str()
            .and_then(|s| s.split_whitespace().next())
            .and_then(|s| s.split('@').next())
            .is_some_and(|s| {
                s.eq_ignore_ascii_case("/confirm") || s.eq_ignore_ascii_case("confirm")
            })
        {
            return Ok(StatusCode::OK);
        }
        match crate::services::platform_guide_service::dispatch(state, &bot, &update, service).await
        {
            Ok(true) => return Ok(StatusCode::OK),
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(bot_id = %bot.id, error_code = error.error_code(), "Platform guide reply refused");
                return Ok(native_dispatch_status(&error));
            }
        }
        return Ok(relay_manager_channel(state.clone(), bot, update, admission_deadline).await);
    }
    Ok(StatusCode::OK)
}

fn legacy_setup_update(update: &serde_json::Value) -> Option<serde_json::Value> {
    let text = update["message"]["text"].as_str()?;
    let word = text.split_whitespace().next()?;
    if word.split('@').next()? != "/onboarding" {
        return None;
    }
    let mut legacy = update.clone();
    legacy["message"]["text"] = serde_json::json!(text.replacen("/onboarding", "/link", 1));
    Some(legacy)
}

/// Intentional closed/invalid/admission outcomes are ACKs; infrastructure failures
/// before durable admission must let Telegram retry. Receipt dedup prevents replay.
pub(crate) fn native_dispatch_status(error: &AppError) -> StatusCode {
    match error {
        AppError::Conflict(_)
        | AppError::Forbidden(_)
        | AppError::NotFound(_)
        | AppError::ValidationError(_)
        | AppError::BadRequest(_)
        | AppError::RateLimited
        | AppError::ServiceConcurrencyLimited
        | AppError::ChannelBotNotFound(_)
        | AppError::ChannelBotInactive(_) => StatusCode::OK,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

async fn relay_manager_channel(
    state: AppState,
    bot: crate::models::channel_bot::ChannelBot,
    update: serde_json::Value,
    admission_deadline: tokio::time::Instant,
) -> StatusCode {
    use crate::services::channel_inbound_service::{
        ManagerDelivery, admit_manager_message, manager_retryable,
    };
    if crate::services::channel_relay_service::native_event_id(&bot.platform, &update).is_none() {
        tracing::warn!(bot_id = %bot.id, "Telegram manager update missing identity");
        return StatusCode::OK;
    }
    let Ok(permit) = MANAGER_CHANNEL_DELIVERIES.try_acquire() else {
        return StatusCode::SERVICE_UNAVAILABLE;
    };
    let deadline = std::time::Duration::from_secs(
        u64::from(state.config.channel_relay_callback_timeout_secs) + 10,
    );
    let bot_id = bot.id.clone();
    // The HTTP deadline bounds only the wait for admission. Losing the waiter
    // must never cancel a transaction or strand its single callback.
    let (ack, response) = tokio::sync::oneshot::channel();
    let work = async move {
        let _permit = permit;
        let status = match admit_manager_message(state, bot, update).await {
            Ok(ManagerDelivery::Pending) => StatusCode::SERVICE_UNAVAILABLE,
            Ok(ManagerDelivery::Complete) => StatusCode::OK,
            Ok(ManagerDelivery::Admitted(dispatch)) => {
                let _ = ack.send(StatusCode::OK);
                if tokio::time::timeout(deadline, dispatch).await.is_err() {
                    tracing::warn!(bot_id = %bot_id, "Telegram manager callback deadline exceeded");
                }
                return;
            }
            Err(error) => {
                tracing::warn!(
                    code = error.error_code(),
                    "Telegram manager admission failed"
                );
                if manager_retryable(&error) {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::OK
                }
            }
        };
        let _ = ack.send(status);
    };
    #[cfg(test)]
    let work = {
        use crate::services::channel_inbound_service::MANAGER_TEST;
        let fault = MANAGER_TEST.try_with(Clone::clone).ok();
        async move {
            match fault {
                Some(fault) => MANAGER_TEST.scope(fault, work).await,
                None => work.await,
            }
        }
    };
    crate::services::shutdown::process().spawn(work);
    match tokio::time::timeout_at(admission_deadline, response).await {
        Ok(Ok(status)) => status,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    }
}

/// Scoped URL selects exactly one additional manager; its secret is still
/// verified before parsing any provider content.
pub async fn scoped_webhook(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    producers: Option<
        Extension<
            std::sync::Arc<crate::services::platform_manager_contract::PlatformManagerProducers>,
        >,
    >,
    body: Bytes,
) -> AppResult<StatusCode> {
    if id <= 0 {
        return Err(AppError::ChannelWebhookVerificationFailed(
            "Invalid manager".into(),
        ));
    }
    let selected = service(&state).for_manager(id).await?;
    if selected.manager_id != Some(id) {
        return Err(AppError::ChannelWebhookVerificationFailed(
            "Invalid manager route".into(),
        ));
    }
    webhook_with_producers(
        &state,
        &selected,
        &headers,
        &body,
        producers.map(|Extension(v)| v),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_new_requires_a_person_session_or_access_token() {
        let mut auth = crate::test_utils::test_auth_user(&uuid::Uuid::new_v4().to_string());
        for allowed in [AuthMethod::Session, AuthMethod::AccessToken] {
            auth.auth_method = allowed;
            assert!(human(&auth).is_ok());
        }
        for rejected in [
            AuthMethod::ApiKey,
            AuthMethod::ServiceAccount,
            AuthMethod::Delegated,
            AuthMethod::Relay,
        ] {
            auth.auth_method = rejected;
            assert!(human(&auth).is_err());
        }
        auth.auth_method = AuthMethod::AccessToken;
        auth.acting_client_id = Some("delegating-client".into());
        assert!(human(&auth).is_err());
    }
}

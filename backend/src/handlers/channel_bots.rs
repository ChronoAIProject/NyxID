use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::mw::auth::AuthUser;
pub use crate::services::channel_adapters::resolve_adapter;
use crate::services::channel_platform::{BotCredentials, PlatformAdapter, RegistrationValues};
use crate::services::{audit_service, channel_bot_service, lark_permission, org_service};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};

// ---------------------------------------------------------------------------
// Request types
// ---------------------------------------------------------------------------

#[derive(Deserialize, utoipa::ToSchema)]
pub struct CreateChannelBotRequest {
    pub platform: String,
    #[serde(default)]
    pub bot_token: String,
    /// Required except for Telegram bot tokens, where a blank label uses the
    /// bot's Telegram name.
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub app_secret: Option<String>,
    #[serde(default)]
    pub verification_token: Option<String>,
    #[serde(default)]
    pub encrypt_key: Option<String>,
    #[serde(default)]
    pub public_key: Option<String>,
    #[serde(default)]
    pub phone_number_id: Option<String>,
    #[serde(default)]
    pub waba_id: Option<String>,
    /// When set, create this channel bot under the given org. The
    /// resulting `ChannelBot.user_id` is the org's user id, making
    /// it visible to every org admin and to the org-delete blocker.
    /// Caller must be an admin of the target org.
    #[serde(default)]
    pub target_org_id: Option<String>,
}

#[derive(Deserialize, utoipa::ToSchema)]
pub struct UpdateChannelBotRequest {
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub forward_url: Option<Zeroizing<String>>,
    #[serde(default)]
    pub x_events: Option<Vec<crate::models::channel_bot::XChannelEvent>>,
    #[serde(default)]
    pub bot_token: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub verification_token: Option<String>,
    #[serde(default)]
    pub encrypt_key: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    #[serde(default)]
    pub app_secret: Option<String>,
}

/// Body for `POST /api/v1/channel-bots/telegram/profile`.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct TelegramBotProfileRequest {
    #[schema(value_type = String)]
    pub bot_token: Zeroizing<String>,
}

impl std::fmt::Debug for TelegramBotProfileRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TelegramBotProfileRequest([REDACTED])")
    }
}

/// Public Telegram identity for a bot token. `label` is the name NyxID uses
/// when a Telegram bot is created without one.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct TelegramBotProfileResponse {
    pub username: String,
    #[schema(required)]
    pub display_name: Option<String>,
    #[schema(required)]
    pub label: Option<String>,
}

/// Query parameters for `GET /api/v1/channel-bots`. Pass `org_id` to
/// list bots owned by an org (caller must be admin of the target org);
/// use `scope=user` or omit both for personal bots. `scope=all` includes personal bots
/// and bots owned by every org the caller administers.
#[derive(Debug, Deserialize, Default, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ChannelBotListQuery {
    #[serde(default)]
    pub org_id: Option<String>,
    pub scope: Option<ChannelBotListScope>,
}

#[derive(Debug, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ChannelBotListScope {
    All,
    User,
}

impl std::fmt::Debug for CreateChannelBotRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateChannelBotRequest")
            .field("platform", &self.platform)
            .field("bot_token", &"[REDACTED]")
            .field("label", &self.label)
            .field("app_id", &self.app_id)
            .field(
                "app_secret",
                &self.app_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "verification_token",
                &self.verification_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "encrypt_key",
                &self.encrypt_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("public_key", &self.public_key)
            .field("phone_number_id", &self.phone_number_id)
            .field("waba_id", &self.waba_id)
            .field("target_org_id", &self.target_org_id)
            .finish()
    }
}

impl std::fmt::Display for CreateChannelBotRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

impl std::fmt::Debug for UpdateChannelBotRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpdateChannelBotRequest")
            .field("bot_token", &self.bot_token.as_ref().map(|_| "[REDACTED]"))
            .field("label", &self.label)
            .field(
                "verification_token",
                &self.verification_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "encrypt_key",
                &self.encrypt_key.as_ref().map(|_| "[REDACTED]"),
            )
            .field("app_id", &self.app_id)
            .field(
                "app_secret",
                &self.app_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl std::fmt::Display for UpdateChannelBotRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self, f)
    }
}

fn normalize_optional_field(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

pub(crate) use crate::services::channel_inbound_service::hash_conversation_id;

fn ensure_verify_material_present(
    bot: &crate::models::channel_bot::ChannelBot,
    adapter: &dyn PlatformAdapter,
) -> AppResult<()> {
    adapter.validate_stored_verification(bot)
}

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelBotItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub credential_source: Option<String>,
    pub id: String,
    pub platform: String,
    pub label: String,
    pub platform_bot_username: String,
    pub webhook_registered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub gateway_state: Option<String>,
    pub status: String,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
    /// Effective owner user_id. For personal bots this is the caller's
    /// user id; for org-owned bots this is the org's user id, which also
    /// doubles as the org id clients use in `target_org_id` / `?org_id=`.
    pub user_id: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelBotListResponse {
    pub bots: Vec<ChannelBotItem>,
    pub total: u64,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelBotDetailResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub forward_url: Option<String>,
    #[schema(required)]
    pub last_verification: Option<BotVerificationResponse>,
    #[serde(flatten)]
    pub connection: ChannelConnectionState,
    pub credential_source: String,
    #[schema(required)]
    pub managed_setup: Option<ManagedSetupResponse>,
    #[serde(flatten)]
    pub platform_config: std::collections::BTreeMap<String, String>,
    pub webhook_url: String,
    #[schema(required)]
    pub webhook_secret_label: Option<&'static str>,
    pub setup_instructions: &'static [&'static str],
    pub id: String,
    pub platform: String,
    pub label: String,
    pub platform_bot_id: String,
    pub platform_bot_username: String,
    pub webhook_registered: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub gateway_state: Option<String>,
    pub status: String,
    pub is_active: bool,
    pub app_secret_configured: bool,
    pub lark_verification_token_configured: bool,
    pub lark_encrypt_key_configured: bool,
    pub conversations_count: u64,
    pub created_at: String,
    pub updated_at: String,
    /// Effective owner user_id (see `ChannelBotItem::user_id`).
    pub user_id: String,
    /// Lark/Feishu only: deep link to the developer console permissions
    /// page with the scopes NyxID's adapter needs already pre-selected.
    /// `None` for non-Lark platforms or when the bot has no `app_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub permission_setup_url: Option<String>,
    /// Lark/Feishu only: the scope keys encoded in `permission_setup_url`,
    /// echoed back so the UI can render the list under the link.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub permission_setup_scopes: Option<Vec<String>>,
}

/// Non-admin reads are an allowlist. New management fields cannot accidentally
/// enter this projection through the full response's flattened provider maps.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelBotMemberResponse {
    pub id: String,
    pub platform: String,
    pub label: String,
    pub platform_bot_username: String,
    pub status: String,
    pub is_active: bool,
    pub webhook_registered: bool,
    pub user_id: String,
    pub created_at: String,
    pub updated_at: String,
    pub can_manage: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(untagged)]
pub enum ChannelBotReadResponse {
    Management(Box<ChannelBotDetailResponse>),
    Member(ChannelBotMemberResponse),
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct CreateChannelBotResponse {
    pub webhook_ingestion: bool,
    #[schema(required)]
    pub connection_id: Option<String>,
    pub credential_source: String,
    #[schema(required)]
    pub managed_setup: Option<ManagedSetupResponse>,
    #[serde(flatten)]
    pub platform_config: std::collections::BTreeMap<String, String>,
    pub webhook_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub webhook_secret: Option<String>,
    #[schema(required)]
    pub webhook_secret_label: Option<&'static str>,
    pub setup_instructions: &'static [&'static str],
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub setup_warning: Option<String>,
    pub id: String,
    pub platform: String,
    pub label: String,
    pub platform_bot_username: String,
    pub status: String,
    /// Lark/Feishu only: deep link to the developer console permissions
    /// page (see `ChannelBotDetailResponse::permission_setup_url`).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub permission_setup_url: Option<String>,
    /// Lark/Feishu only: scopes pre-selected in `permission_setup_url`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub permission_setup_scopes: Option<Vec<String>>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct VerifyBotResponse {
    verification_scope: VerificationScope,
    #[schema(required)]
    pub last_verification: Option<BotVerificationResponse>,
    pub id: String,
    pub status: String,
    pub webhook_registered: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
enum VerificationScope {
    Credentials,
    CredentialsAndWebhook,
    StoredCredentials,
}

impl VerifyBotResponse {
    fn from_bot(
        bot: crate::models::channel_bot::ChannelBot,
        verification_scope: VerificationScope,
        last_verification: Option<BotVerificationResponse>,
    ) -> Self {
        Self {
            id: bot.id,
            status: bot.status,
            webhook_registered: bot.webhook_registered,
            verification_scope,
            last_verification,
        }
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelBotErrorResponse {
    pub code: String,
    /// Stable failure code; `None` on rows written before codes existed.
    #[schema(required)]
    pub reason: Option<String>,
    pub at: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelBotSubscriptionResponse {
    pub registered: bool,
    pub checked_at: String,
    #[schema(required)]
    pub last_error: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DiscordGatewayStatusResponse {
    pub state: String,
    #[schema(required)]
    pub reason: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelInboundOutcomeResponse {
    pub code: String,
    pub at: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelInboundCounterResponse {
    pub count: i64,
    pub at: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelBotDiagnosticsResponse {
    #[schema(required)]
    pub forward_last_success_at: Option<String>,
    #[schema(required)]
    pub forward_last_failure: Option<String>,
    pub forward_consecutive_failures: i64,
    #[schema(required)]
    pub last_inbound_outcome: Option<ChannelInboundOutcomeResponse>,
    pub inbound_outcomes: std::collections::BTreeMap<String, ChannelInboundCounterResponse>,
    #[schema(required)]
    pub last_callback_challenge_at: Option<String>,
    #[schema(required)]
    pub last_route_at: Option<String>,
    #[schema(required)]
    pub last_route_result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub discord_gateway: Option<DiscordGatewayStatusResponse>,
    #[schema(required)]
    pub last_inbound_at: Option<String>,
    #[schema(required)]
    pub last_inbound_source: Option<String>,
    #[schema(required)]
    pub last_outbound_at: Option<String>,
    #[schema(required)]
    pub last_outbound_error: Option<ChannelBotErrorResponse>,
    #[schema(required)]
    pub last_outbound_notice: Option<ChannelBotErrorResponse>,
    #[schema(required)]
    pub last_webhook_at: Option<String>,
    #[schema(required)]
    pub last_webhook_error: Option<ChannelBotErrorResponse>,
    #[schema(required)]
    pub subscription_state: Option<ChannelBotSubscriptionResponse>,
    pub consecutive_errors: u32,
    #[schema(required)]
    pub failure_reason: Option<String>,
}

#[derive(Debug, utoipa::ToSchema)]
pub struct ChannelBotHealthResponse {
    /// Wire visibility is independent of permission to run owner recovery actions.
    #[schema(ignore)]
    include_diagnostics: bool,
    #[schema(nullable = false)]
    pub answer_delivery: Option<crate::services::channel_bot_health::answer::Delivery>,
    #[schema(nullable = false)]
    pub discord_intake: Option<crate::services::channel_bot_health::discord::Intake>,
    #[schema(required = false)]
    pub diagnostics: ChannelBotDiagnosticsResponse,
    pub id: String,
    pub platform: String,
    pub label: String,
    pub platform_bot_username: String,
    pub user_id: String,
    pub mode: &'static str,
    pub status: String,
    pub webhook_registered: bool,
    #[schema(required = false)]
    pub poll_error_count: u32,
    pub last_polled_at: Option<String>,
    pub next_poll_at: Option<String>,
    pub error: Option<String>,
    #[schema(required = false)]
    pub recommended_action: &'static str,
    #[schema(required = false)]
    pub recommended_action_text: String,
    #[schema(nullable = false)]
    pub recommendation_cause: Option<String>,
    /// Whether the caller may run the recovery action (owner write access).
    pub can_write: bool,
    #[schema(nullable = false)]
    pub nyxbot_status: Option<String>,
    #[schema(nullable = false)]
    pub nyxbot_setup_diagnostic:
        Option<crate::services::channel_bot_health::nyxbot::SetupDiagnostic>,
    #[schema(nullable = false)]
    pub nyxbot_last_error: Option<String>,
    #[schema(nullable = false)]
    pub nyxbot_restore_state: Option<String>,
}

impl serde::Serialize for ChannelBotHealthResponse {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut response = serializer.serialize_struct(
            "ChannelBotHealthResponse",
            if self.include_diagnostics { 23 } else { 9 },
        )?;
        response.serialize_field("id", &self.id)?;
        response.serialize_field("platform", &self.platform)?;
        response.serialize_field("label", &self.label)?;
        response.serialize_field("platform_bot_username", &self.platform_bot_username)?;
        response.serialize_field("user_id", &self.user_id)?;
        response.serialize_field("mode", &self.mode)?;
        response.serialize_field("status", &self.status)?;
        response.serialize_field("webhook_registered", &self.webhook_registered)?;
        response.serialize_field("can_write", &self.can_write)?;
        if self.include_diagnostics {
            if let Some(value) = &self.answer_delivery {
                response.serialize_field("answer_delivery", value)?;
            }
            if let Some(value) = &self.discord_intake {
                response.serialize_field("discord_intake", value)?;
            }
            response.serialize_field("diagnostics", &self.diagnostics)?;
            response.serialize_field("poll_error_count", &self.poll_error_count)?;
            response.serialize_field("last_polled_at", &self.last_polled_at)?;
            response.serialize_field("next_poll_at", &self.next_poll_at)?;
            response.serialize_field("error", &self.error)?;
            response.serialize_field("recommended_action", &self.recommended_action)?;
            response.serialize_field("recommended_action_text", &self.recommended_action_text)?;
            if let Some(value) = &self.recommendation_cause {
                response.serialize_field("recommendation_cause", value)?;
            }
            if let Some(value) = &self.nyxbot_status {
                response.serialize_field("nyxbot_status", value)?;
            }
            if let Some(value) = &self.nyxbot_setup_diagnostic {
                response.serialize_field("nyxbot_setup_diagnostic", value)?;
            }
            if let Some(value) = &self.nyxbot_last_error {
                response.serialize_field("nyxbot_last_error", value)?;
            }
            if let Some(value) = &self.nyxbot_restore_state {
                response.serialize_field("nyxbot_restore_state", value)?;
            }
        }
        response.end()
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct AdminChannelBotQuery {
    pub platform: Option<String>,
    pub status: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// GET /api/v1/admin/channel-bots
pub async fn admin_list(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<AdminChannelBotQuery>,
) -> AppResult<Json<Vec<ChannelBotHealthResponse>>> {
    crate::handlers::admin_helpers::require_admin(&state, &auth_user).await?;
    let bots = channel_bot_service::list_all_filtered(
        &state.db,
        query.platform.as_deref(),
        query.status.as_deref(),
        query.limit.unwrap_or(100).clamp(1, 500),
        query.offset.unwrap_or(0).max(0),
    )
    .await?;
    let ids: Vec<String> = bots.iter().map(|bot| bot.id.clone()).collect();
    let gateway = channel_bot_service::gateway_linked_ids(&state.db, &ids).await?;
    let intake = crate::services::channel_bot_health::discord::load(&state.db, &bots).await?;
    let nyxbot_rows = latest_nyxbot_rows(&state.db, &bots).await?;
    let billing = org_guest_billing_for_rows(&state.db, &bots, &nyxbot_rows).await?;
    let pending = crate::services::channel_bot_health::unconfirmed_handoffs(
        &state.db,
        &bots,
        state.config.channel_relay_callback_timeout_secs,
    )
    .await?;
    let mut nyxbot_states = std::collections::HashMap::new();
    for row in nyxbot_rows.values() {
        if let Some(code) = nyxbot_health_state(&state, row).await {
            nyxbot_states.insert(row.channel_bot_id.clone(), code);
        }
    }
    Ok(Json(
        bots.iter()
            .map(|bot| {
                let mut response = health_with_nyxbot(
                    bot,
                    gateway.contains(&bot.id),
                    false,
                    intake.get(&bot.id).cloned(),
                    nyxbot_rows.get(&bot.id),
                    nyxbot_states.get(&bot.id).map(String::as_str),
                    billing.get(&bot.id).copied(),
                );
                if let Some(&time) = pending.get(&bot.id) {
                    show_unconfirmed(&mut response, time);
                }
                response
            })
            .collect(),
    ))
}

/// GET /api/v1/admin/channel-bots/{id}/health
pub async fn admin_health(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(bot_id): Path<String>,
) -> AppResult<Json<ChannelBotHealthResponse>> {
    crate::handlers::admin_helpers::require_admin(&state, &auth_user).await?;
    let bot = channel_bot_service::get_bot(&state.db, &bot_id).await?;
    let gateway = channel_bot_service::gateway_linked(&state.db, &bot.id).await?;
    Ok(Json(health_loaded(&state, &bot, gateway, false).await?))
}

/// GET /api/v1/admin/channel-bots/webhook-rejections
///
/// Per-platform counters of webhook deliveries refused before a bot was
/// authenticated (signature or target failures). Counters only; no bot ids.
pub async fn admin_webhook_rejections(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<Vec<crate::services::channel_bot_health::WebhookRejectionCounter>>> {
    crate::handlers::admin_helpers::require_admin(&state, &auth_user).await?;
    Ok(Json(
        crate::services::channel_bot_health::list_webhook_rejections(&state.db).await?,
    ))
}

fn diagnostics_response(
    d: &crate::models::channel_bot::ChannelBotDiagnostics,
) -> ChannelBotDiagnosticsResponse {
    let error = |e: &crate::models::channel_bot::ChannelBotError| ChannelBotErrorResponse {
        code: e.code.clone(),
        reason: e.reason.clone(),
        at: e.at.to_rfc3339(),
    };
    ChannelBotDiagnosticsResponse {
        forward_last_success_at: d.forward_last_success_at.map(|v| v.to_rfc3339()),
        forward_last_failure: d.forward_last_failure.clone(),
        forward_consecutive_failures: d.forward_consecutive_failures,
        last_inbound_outcome: d.last_inbound_outcome.as_ref().map(|o| {
            ChannelInboundOutcomeResponse {
                code: o.code.clone(),
                at: o.at.to_rfc3339(),
            }
        }),
        inbound_outcomes: d
            .inbound_outcomes
            .iter()
            .map(|(code, c)| {
                (
                    code.clone(),
                    ChannelInboundCounterResponse {
                        count: c.count,
                        at: c.at.to_rfc3339(),
                    },
                )
            })
            .collect(),
        last_callback_challenge_at: d.last_callback_challenge_at.map(|v| v.to_rfc3339()),
        last_route_at: d.last_route_at.map(|v| v.to_rfc3339()),
        last_route_result: d.last_route_result.clone(),
        discord_gateway: d
            .discord_gateway
            .as_ref()
            .map(|gateway| DiscordGatewayStatusResponse {
                state: gateway.state.clone(),
                reason: gateway.reason.clone(),
                updated_at: gateway.updated_at.to_rfc3339(),
            }),
        last_inbound_at: d.last_inbound_at.map(|v| v.to_rfc3339()),
        last_inbound_source: d.last_inbound_source.clone(),
        last_outbound_at: d.last_outbound_at.map(|v| v.to_rfc3339()),
        last_outbound_error: d.last_outbound_error.as_ref().map(error),
        last_outbound_notice: d.last_outbound_notice.as_ref().map(error),
        last_webhook_at: d.last_webhook_at.map(|v| v.to_rfc3339()),
        last_webhook_error: d.last_webhook_error.as_ref().map(error),
        subscription_state: d
            .subscription_state
            .as_ref()
            .map(|v| ChannelBotSubscriptionResponse {
                registered: v.registered,
                checked_at: v.checked_at.to_rfc3339(),
                last_error: v.last_error.clone(),
            }),
        consecutive_errors: d.consecutive_errors,
        failure_reason: d.failure_reason.clone(),
    }
}

#[cfg(test)]
pub(crate) fn health_for(
    bot: &crate::models::channel_bot::ChannelBot,
    gateway: bool,
    can_write: bool,
) -> ChannelBotHealthResponse {
    health_with_intake(bot, gateway, can_write, None)
}

pub(crate) async fn health_loaded(
    state: &AppState,
    bot: &crate::models::channel_bot::ChannelBot,
    gateway: bool,
    can_write: bool,
) -> AppResult<ChannelBotHealthResponse> {
    let mut intake =
        crate::services::channel_bot_health::discord::load(&state.db, std::slice::from_ref(bot))
            .await?;
    let nyxbot_rows = latest_nyxbot_rows(&state.db, std::slice::from_ref(bot)).await?;
    let billing =
        org_guest_billing_for_rows(&state.db, std::slice::from_ref(bot), &nyxbot_rows).await?;
    let nyxbot_state = if let Some(row) = nyxbot_rows.get(&bot.id) {
        nyxbot_health_state(state, row).await
    } else {
        None
    };
    let mut response = health_with_nyxbot(
        bot,
        gateway,
        can_write,
        intake.remove(&bot.id),
        nyxbot_rows.get(&bot.id),
        nyxbot_state.as_deref(),
        billing.get(&bot.id).copied(),
    );
    if let Some(&time) = crate::services::channel_bot_health::unconfirmed_handoffs(
        &state.db,
        std::slice::from_ref(bot),
        state.config.channel_relay_callback_timeout_secs,
    )
    .await?
    .get(&bot.id)
    {
        show_unconfirmed(&mut response, time);
    }
    Ok(response)
}

fn show_unconfirmed(response: &mut ChannelBotHealthResponse, time: chrono::DateTime<chrono::Utc>) {
    let code = crate::services::channel_bot_health::HANDOFF_PENDING;
    response
        .diagnostics
        .failure_reason
        .get_or_insert_with(|| code.into());
    let text = format!(
        "Delivery to the agent is unconfirmed. The most recent affected message was recorded at {}. NyxID will not resend it. Check the original chat before taking action.",
        time.format("%Y-%m-%d %H:%M:%S UTC")
    );
    if response.recommended_action == "none" {
        response.recommendation_cause = Some(code.into());
        response.recommended_action_text = text;
    } else {
        response.recommended_action_text.push(' ');
        response.recommended_action_text.push_str(&text);
    }
}

use crate::services::channel_bot_health::nyxbot::{NyxbotHealthRow, latest_nyxbot_rows};

async fn org_guest_billing_for_rows(
    db: &mongodb::Database,
    bots: &[crate::models::channel_bot::ChannelBot],
    rows: &std::collections::HashMap<String, NyxbotHealthRow>,
) -> AppResult<std::collections::BTreeMap<String, &'static str>> {
    let bindings: Vec<_> = bots
        .iter()
        .filter_map(|bot| {
            let row = rows.get(&bot.id)?;
            let binding = row.org_specialist.as_ref()?;
            (matches!(row.status.as_str(), "active" | "pending")
                && binding.version == 1
                && binding.guests.enabled
                && binding.org_id == bot.user_id)
                .then(|| (bot.id.clone(), binding.org_id.clone()))
        })
        .collect();
    crate::services::channel_bot_health::load_org_guest_billing_many(db, &bindings).await
}

fn health_with_intake(
    bot: &crate::models::channel_bot::ChannelBot,
    gateway: bool,
    can_write: bool,
    intake: Option<crate::services::channel_bot_health::discord::Intake>,
) -> ChannelBotHealthResponse {
    let mut facts =
        crate::services::channel_bot_health::HealthFacts::for_bot(bot, chrono::Utc::now(), gateway);
    if intake.is_some() {
        facts.discord_intake = intake;
    }
    let recommendation = crate::services::channel_bot_health::recommend(&facts);
    let mut diagnostics = diagnostics_response(&bot.diagnostics);
    if crate::services::channel_bot_health::is_stale_native_discord_relay_failure(&facts) {
        diagnostics.failure_reason = None;
    }
    ChannelBotHealthResponse {
        include_diagnostics: true,
        answer_delivery: facts.answer_delivery,
        discord_intake: facts.discord_intake.clone(),
        id: bot.id.clone(),
        platform: bot.platform.clone(),
        label: bot.label.clone(),
        platform_bot_username: bot.platform_bot_username.clone(),
        user_id: bot.user_id.clone(),
        diagnostics,
        mode: facts.mode(),
        status: bot.status.clone(),
        webhook_registered: bot.webhook_registered,
        poll_error_count: bot.poll_error_count,
        last_polled_at: bot.last_polled_at.map(|v| v.to_rfc3339()),
        next_poll_at: bot.poll_backoff_until.map(|v| v.to_rfc3339()),
        error: bot.error.clone(),
        recommended_action: recommendation.action,
        recommended_action_text: recommendation.text,
        recommendation_cause: recommendation.cause,
        can_write,
        nyxbot_status: None,
        nyxbot_setup_diagnostic: None,
        nyxbot_last_error: None,
        nyxbot_restore_state: None,
    }
}

fn health_with_nyxbot(
    bot: &crate::models::channel_bot::ChannelBot,
    gateway: bool,
    can_write: bool,
    intake: Option<crate::services::channel_bot_health::discord::Intake>,
    nyxbot: Option<&NyxbotHealthRow>,
    nyxbot_state: Option<&str>,
    org_guest_billing: Option<&str>,
) -> ChannelBotHealthResponse {
    let gateway =
        crate::services::channel_bot_health::nyxbot::current_gateway(bot, nyxbot, gateway);
    let mut facts =
        crate::services::channel_bot_health::HealthFacts::for_bot(bot, chrono::Utc::now(), gateway);
    facts.org_guest_billing = org_guest_billing;
    if intake.is_some() {
        facts.discord_intake = intake;
    }
    let mut response = health_with_intake(bot, gateway, can_write, facts.discord_intake.clone());
    if let Some(row) = nyxbot {
        facts.gateway_not_received = row.gateway_not_received;
        crate::services::channel_bot_health::answer::apply_latest(
            &mut facts,
            row.answer_events.first(),
            row.answer_responses.first(),
            bot.diagnostics.last_outbound_error.as_ref(),
        );
        response.answer_delivery = facts.answer_delivery;
        if row.native_intake_refused
            && crate::services::channel_bot_health::effective_failure_reason(&facts).is_none()
        {
            facts.failure_reason =
                Some(crate::services::channel_bot_health::codes::GATEWAY_INTAKE_REFUSED);
        }
        if row.status == "failed" && row.last_error.as_deref() == Some("org_access_lost") {
            facts.failure_reason = nyxbot_state.or(Some(
                crate::services::channel_bot_health::codes::NYXBOT_ORG_ACCESS_LOST,
            ));
        }
        response.nyxbot_status = Some(row.status.clone());
        if crate::services::channel_bot_health::nyxbot::gateway_failure(bot, row).is_some() {
            response.nyxbot_setup_diagnostic = row.setup_diagnostic.as_ref().and_then(
                crate::services::channel_bot_health::nyxbot::SetupDiagnostic::from_document,
            );
        }
        response.nyxbot_last_error = row.last_error.clone();
        response.nyxbot_restore_state = row
            .org_restore_claim_id
            .as_ref()
            .map(|_| "in_flight".to_owned())
            .or_else(|| row.org_restore_last_reason.clone());
    }
    let recommendation = crate::services::channel_bot_health::recommend_with_gateway_failure(
        &facts,
        nyxbot
            .and_then(|row| crate::services::channel_bot_health::nyxbot::gateway_failure(bot, row)),
    );
    response.recommended_action = recommendation.action;
    response.recommended_action_text = recommendation.text;
    response.recommendation_cause = recommendation.cause;
    response
}

async fn nyxbot_health_state_for_db(
    db: &mongodb::Database,
    row: &NyxbotHealthRow,
) -> Option<String> {
    if row.status != "failed" || row.last_error.as_deref() != Some("org_access_lost") {
        return None;
    }
    if !crate::services::nyxbot_gateway_release_service::has_old_org_restore_proof(db, &row.id)
        .await
        .ok()?
    {
        return Some(crate::services::channel_bot_health::codes::NYXBOT_ORG_ACCESS_LOST.to_owned());
    }
    let code = match row.org_restore_last_reason.as_deref() {
        Some("readiness_unavailable") => {
            crate::services::channel_bot_health::codes::NYXBOT_ORG_RESTORATION_WAITING_READINESS
        }
        Some(_)
            if row
                .org_restore_next_attempt_at
                .is_some_and(|next| next > chrono::Utc::now()) =>
        {
            crate::services::channel_bot_health::codes::NYXBOT_ORG_RESTORATION_RETRYING_GATEWAY
        }
        Some(reason) if reason != "readiness_unavailable" && reason != "restored" => {
            crate::services::channel_bot_health::codes::NYXBOT_ORG_RESTORATION_RETRYING_GATEWAY
        }
        Some("restored") => crate::services::channel_bot_health::codes::NYXBOT_ORG_ACCESS_LOST,
        None if row.org_restore_attempts == 0
            && row
                .org_restore_next_attempt_at
                .is_none_or(|next| next <= chrono::Utc::now()) =>
        {
            crate::services::channel_bot_health::codes::NYXBOT_ORG_RESTORATION_PENDING
        }
        _ => crate::services::channel_bot_health::codes::NYXBOT_ORG_RESTORATION_RETRYING_GATEWAY,
    };
    Some(code.to_owned())
}

async fn nyxbot_health_state(state: &AppState, row: &NyxbotHealthRow) -> Option<String> {
    let proof = nyxbot_health_state_for_db(&state.db, row).await?;
    if proof == crate::services::channel_bot_health::codes::NYXBOT_ORG_ACCESS_LOST {
        return Some(proof);
    }
    match nyxbot_health_org_access(state, row).await.ok()? {
        crate::services::org_channel_service::OrgAccess::Holds => Some(proof),
        crate::services::org_channel_service::OrgAccess::Unavailable => Some(
            crate::services::channel_bot_health::codes::NYXBOT_ORG_RESTORATION_WAITING_READINESS
                .to_owned(),
        ),
        crate::services::org_channel_service::OrgAccess::Lost => {
            Some(crate::services::channel_bot_health::codes::NYXBOT_ORG_ACCESS_LOST.to_owned())
        }
    }
}

async fn nyxbot_health_org_access(
    state: &AppState,
    row: &NyxbotHealthRow,
) -> AppResult<crate::services::org_channel_service::OrgAccess> {
    if !crate::services::platform_bot_authority::permits_personal_routes(
        &state.db,
        &row.channel_bot_id,
    )
    .await?
    {
        return Ok(crate::services::org_channel_service::OrgAccess::Lost);
    }
    if let Some(org) = row.bot_owner_id.as_deref()
        && !crate::handlers::nyxbot::manages_bot_owner(state, &row.user_id, org).await?
    {
        return Ok(crate::services::org_channel_service::OrgAccess::Lost);
    }
    let Some(binding) = row.org_specialist.as_ref() else {
        return Ok(crate::services::org_channel_service::OrgAccess::Holds);
    };
    if binding.version != 1 || row.bot_owner_id.as_ref() != Some(&binding.org_id) {
        return Ok(crate::services::org_channel_service::OrgAccess::Lost);
    }
    let specialist_live = state
        .db
        .collection::<mongodb::bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"_id": &row.agent_id, "user_id": &binding.org_id, "kind":"specialist", "destroyed_at": null})
        .await?
        .is_some();
    let bot_live = state
        .db
        .collection::<mongodb::bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
        .find_one(doc! {"_id": &row.channel_bot_id, "user_id": &binding.org_id, "is_active": true, "status": "active"})
        .await?
        .is_some();
    if !specialist_live || !bot_live {
        return Ok(crate::services::org_channel_service::OrgAccess::Lost);
    }
    match crate::services::org_channel_service::enabled(&state.db, &row.user_id).await {
        Ok(()) => Ok(crate::services::org_channel_service::OrgAccess::Holds),
        Err(
            crate::errors::AppError::Forbidden(_)
            | crate::errors::AppError::SecurityReadinessUnavailable,
        ) => Ok(crate::services::org_channel_service::OrgAccess::Unavailable),
        Err(error) => Err(error),
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct BotVerificationResponse {
    pub id: String,
    pub status: &'static str,
    pub started_at: String,
    #[schema(required)]
    pub completed_at: Option<String>,
    #[schema(required)]
    pub message: Option<String>,
}

impl From<crate::models::channel_bot::BotVerification> for BotVerificationResponse {
    fn from(check: crate::models::channel_bot::BotVerification) -> Self {
        use crate::models::channel_bot::VerificationStatus;
        let status = match check.status {
            VerificationStatus::Incomplete => "incomplete",
            VerificationStatus::Pending => "pending",
            VerificationStatus::Verified => "verified",
            VerificationStatus::Failed => "failed",
        };
        Self {
            id: check.attempt_id,
            status,
            started_at: check.started_at.to_rfc3339(),
            completed_at: check.completed_at.map(|date| date.to_rfc3339()),
            message: check.message,
        }
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DeleteChannelBotResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub local_delivery_stopped: Option<bool>,
    #[schema(required)]
    pub webhook_cleanup: Option<&'static str>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ManagedSetupResponse {
    pub subscription: String,
    pub webhook_override: String,
    pub registration: String,
    #[schema(required)]
    pub business_id: Option<String>,
    pub coexistence: bool,
    pub coexistence_sync: std::collections::BTreeMap<String, String>,
}

impl From<&crate::models::channel_bot::ManagedBotSetup> for ManagedSetupResponse {
    fn from(value: &crate::models::channel_bot::ManagedBotSetup) -> Self {
        Self {
            subscription: value.subscription.clone(),
            webhook_override: value.webhook_override.clone(),
            registration: value.registration.clone(),
            business_id: value.business_id.clone(),
            coexistence: value.coexistence,
            coexistence_sync: value.coexistence_sync.clone(),
        }
    }
}

impl std::fmt::Debug for CreateChannelBotResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateChannelBotResponse")
            .field("id", &self.id)
            .field("platform", &self.platform)
            .field("webhook_secret", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl CreateChannelBotResponse {
    pub(crate) fn from_bot(
        bot: crate::models::channel_bot::ChannelBot,
        descriptor: crate::services::channel_platform::RegistrationDescriptor,
        webhook_url: String,
        webhook_secret: String,
    ) -> AppResult<Self> {
        let (permission_setup_url, permission_setup_scopes) = lark_permission_payload(&bot);
        Ok(Self {
            webhook_ingestion: descriptor.webhook_ingestion
                && (bot.credential_source != "connection" || bot.webhook_registered),
            connection_id: bot.connection_id.clone(),
            credential_source: bot.credential_source.clone(),
            managed_setup: bot.managed_setup.as_ref().map(Into::into),
            platform_config: descriptor.configuration(&bot)?,
            webhook_url: if descriptor.webhook_ingestion {
                webhook_url
            } else {
                String::new()
            },
            webhook_secret: descriptor
                .webhook_secret_label
                .filter(|_| {
                    !matches!(
                        bot.credential_source.as_str(),
                        "platform" | "telegram_manager"
                    )
                })
                .map(|_| webhook_secret),
            webhook_secret_label: descriptor.webhook_secret_label,
            setup_instructions: if matches!(
                bot.credential_source.as_str(),
                "platform" | "telegram_manager"
            ) {
                &[]
            } else {
                descriptor.setup_instructions
            },
            setup_warning: None,
            id: bot.id,
            platform: bot.platform,
            label: bot.label,
            platform_bot_username: bot.platform_bot_username,
            status: if bot.credential_source == "connection" {
                bot.status
            } else {
                descriptor.create_response_status.to_string()
            },
            permission_setup_url,
            permission_setup_scopes,
        })
    }

    pub(crate) fn with_setup_warning(mut self, warning: Option<String>) -> Self {
        self.setup_warning = warning;
        self
    }
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ChannelConnectionState {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub x_events: Option<Vec<crate::models::channel_bot::XChannelEvent>>,
    pub webhook_ingestion: bool,
    #[schema(required)]
    pub connection_id: Option<String>,
    #[schema(required)]
    pub poll_cursor: Option<String>,
    #[schema(required)]
    pub last_polled_at: Option<String>,
    #[schema(required)]
    pub next_poll_at: Option<String>,
    #[schema(required)]
    pub poll_backoff_until: Option<String>,
    pub poll_error_count: u32,
    #[schema(required)]
    pub last_poll_notice: Option<String>,
    #[schema(required)]
    pub error: Option<String>,
}

impl ChannelConnectionState {
    fn new(
        bot: &crate::models::channel_bot::ChannelBot,
        adapter: &dyn PlatformAdapter,
        config: &crate::config::AppConfig,
    ) -> Self {
        let next = match adapter.ingestion() {
            crate::services::channel_platform::Ingestion::Poll { min_interval_secs }
                if !bot.webhook_registered
                    && config.channel_poll_interval_secs > 0
                    && bot.is_active
                    && bot.status == "active" =>
            {
                let interval = min_interval_secs
                    .max(config.channel_poll_interval_secs)
                    .min(i64::MAX as u64) as i64;
                let next = bot.last_polled_at.unwrap_or_else(chrono::Utc::now)
                    + chrono::Duration::seconds(interval);
                Some(
                    bot.poll_backoff_until
                        .unwrap_or(next)
                        .max(bot.poll_lease_until.unwrap_or(next))
                        .max(next)
                        .to_rfc3339(),
                )
            }
            _ => None,
        };
        Self {
            x_events: (bot.platform == "x")
                .then(|| crate::services::channel_adapters::x::selected_events(bot).to_vec()),
            webhook_ingestion: adapter.registration().webhook_ingestion
                && (bot.credential_source != "connection" || bot.webhook_registered),
            connection_id: bot.connection_id.clone(),
            poll_cursor: bot.poll_cursor.clone(),
            last_polled_at: bot.last_polled_at.map(|d| d.to_rfc3339()),
            next_poll_at: next,
            poll_backoff_until: bot.poll_backoff_until.map(|d| d.to_rfc3339()),
            poll_error_count: bot.poll_error_count,
            last_poll_notice: bot.last_poll_notice.clone(),
            error: bot.error.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Resolve the effective owner id for a WRITE (create, delete, verify)
/// operation on a bot. For personal bots, returns the caller's id; for
/// org-owned bots, resolves the caller's access to the org and requires
/// `can_write()` (admin). Returns the bot's `user_id` on success so the
/// caller can pass it to the org-agnostic service layer.
pub(crate) async fn resolve_bot_owner_for_write(
    state: &AppState,
    actor: &str,
    bot_id: &str,
) -> AppResult<(String, crate::models::channel_bot::ChannelBot)> {
    channel_bot_service::resolve_bot_owner_for_write(&state.db, actor, bot_id).await
}
/// Resolve the effective owner id for a READ operation on a bot.
/// Allows any active member of the owning org (including viewers).
pub(crate) async fn resolve_bot_owner_for_read(
    state: &AppState,
    actor: &str,
    bot_id: &str,
) -> AppResult<(String, crate::models::channel_bot::ChannelBot)> {
    let bot = channel_bot_service::get_bot(&state.db, bot_id).await?;
    let access = org_service::resolve_owner_access(&state.db, actor, &bot.user_id).await?;
    if !access.can_read() {
        return Err(AppError::ChannelBotNotFound(bot_id.to_string()));
    }
    Ok((bot.user_id.clone(), bot))
}

/// Resolve the owner id for creation. If `target_org_id` is set, the
/// caller must be an admin of that org; otherwise the owner is the
/// caller's own id.
pub(crate) async fn resolve_create_owner(
    state: &AppState,
    actor: &str,
    target_org_id: Option<&str>,
) -> AppResult<String> {
    if let Some(org_id) = target_org_id {
        let access = org_service::resolve_owner_access(&state.db, actor, org_id).await?;
        if !access.can_write() {
            return Err(AppError::OrgRoleInsufficient(
                "you must be an admin of the target org to create a channel bot under it"
                    .to_string(),
            ));
        }
        Ok(org_id.to_string())
    } else {
        Ok(actor.to_string())
    }
}

/// Resolve a list owner, preserving admin access and admitting first-party human Members.
async fn resolve_list_owner(
    state: &AppState,
    auth: &AuthUser,
    org_id: Option<&str>,
) -> AppResult<(String, bool)> {
    let actor = auth.user_id.to_string();
    if let Some(org_id) = org_id {
        let access = org_service::resolve_owner_access(&state.db, &actor, org_id).await?;
        if !access.can_write()
            && !(crate::services::org_agent_service::can_use(&access)
                && super::login_client_context::require_first_party_human(auth).is_ok())
        {
            return Err(AppError::OrgRoleInsufficient(
                "member access to the target org is required to list its channel bots".to_string(),
            ));
        }
        Ok((org_id.to_string(), access.can_write()))
    } else {
        Ok((actor, true))
    }
}

/// Derive the Lark/Feishu permission setup URL for a bot, if applicable.
///
/// Returns `(Some(url), Some(scopes))` for Lark/Feishu bots that have an
/// `app_id` configured, and `(None, None)` for every other case so the
/// caller can drop both fields from the response payload uniformly.
fn lark_permission_payload(
    bot: &crate::models::channel_bot::ChannelBot,
) -> (Option<String>, Option<Vec<String>>) {
    let region = match lark_permission::region_for_channel_platform(&bot.platform) {
        Some(r) => r,
        None => return (None, None),
    };
    let app_id = match bot.app_id.as_deref() {
        Some(value) if !value.is_empty() => value,
        _ => return (None, None),
    };
    let scopes = crate::services::channel_adapters::lark::REQUIRED_BOT_SCOPES;
    let url = lark_permission::build_permission_setup_url(region, app_id, scopes);
    let scope_strings = scopes.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
    (Some(url), Some(scope_strings))
}

fn discord_gateway_state(bot: &crate::models::channel_bot::ChannelBot) -> Option<String> {
    if bot.platform != "discord" {
        return None;
    }
    bot.diagnostics
        .discord_gateway
        .as_ref()
        .map(|gateway| gateway.state.clone())
}

fn bot_to_item(bot: &crate::models::channel_bot::ChannelBot) -> ChannelBotItem {
    ChannelBotItem {
        credential_source: Some(bot.credential_source.clone()),
        id: bot.id.clone(),
        platform: bot.platform.clone(),
        label: bot.label.clone(),
        platform_bot_username: bot.platform_bot_username.clone(),
        webhook_registered: bot.webhook_registered,
        gateway_state: discord_gateway_state(bot),
        status: bot.status.clone(),
        is_active: bot.is_active,
        created_at: bot.created_at.to_rfc3339(),
        updated_at: bot.updated_at.to_rfc3339(),
        user_id: bot.user_id.clone(),
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

/// POST /api/v1/channel-bots
#[utoipa::path(
    post, path = "/api/v1/channel-bots",
    operation_id = "create_channel_bot",
    description = "Registration uses platform-specific identity checks. Reuse returns 200. No Idempotency-Key replay or recovery of a lost webhook secret. Check the bot list before retrying.",
    request_body = CreateChannelBotRequest,
    responses((status = 200, body = CreateChannelBotResponse), (status = 201, description = "Created. Reused bots return 200.", body = CreateChannelBotResponse)),
    tag = "Channel bots"
)]
pub async fn create_bot(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Json(body): Json<CreateChannelBotRequest>,
) -> AppResult<(StatusCode, Json<CreateChannelBotResponse>)> {
    let adapter = resolve_adapter(&body.platform, &state.token_exchange_cache)?;
    create_bot_with_adapter(
        &state,
        auth_user,
        tele,
        body,
        adapter.as_ref(),
        &crate::services::telegram_new_api::TelegramApi::new(&state.http_client),
    )
    .await
}

pub(crate) async fn create_bot_with_adapter(
    state: &AppState,
    auth_user: AuthUser,
    tele: TelemetryContext,
    body: CreateChannelBotRequest,
    adapter: &dyn PlatformAdapter,
    telegram_api: &crate::services::telegram_new_api::TelegramApi<'_>,
) -> AppResult<(StatusCode, Json<CreateChannelBotResponse>)> {
    create_bot_with_link(state, auth_user, tele, body, adapter, telegram_api, None).await
}

pub(crate) async fn create_bot_with_link(
    state: &AppState,
    auth_user: AuthUser,
    tele: TelemetryContext,
    body: CreateChannelBotRequest,
    adapter: &dyn PlatformAdapter,
    telegram_api: &crate::services::telegram_new_api::TelegramApi<'_>,
    link_claim: Option<&crate::services::channel_connect_link_service::Claim>,
) -> AppResult<(StatusCode, Json<CreateChannelBotResponse>)> {
    let actor = auth_user.user_id.to_string();
    crate::services::channel_adapters::meta_managed::require_enrollment(
        &state.db,
        &actor,
        adapter.platform_id(),
    )
    .await?;
    let descriptor = adapter.registration();
    if descriptor.managed_only {
        return Err(AppError::ValidationError(
            descriptor.managed_only_message.to_string(),
        ));
    }
    let label = Some(body.label.trim()).filter(|label| !label.is_empty());
    if (label.is_none() && adapter.platform_id() != "telegram")
        || label.is_some_and(|label| label.len() > 128)
    {
        return Err(AppError::ValidationError(
            "Label must be between 1 and 128 characters".to_string(),
        ));
    }
    let fields = RegistrationValues(
        [
            ("bot_token", Some(body.bot_token.as_str())),
            ("app_id", body.app_id.as_deref()),
            ("app_secret", body.app_secret.as_deref()),
            ("verification_token", body.verification_token.as_deref()),
            ("encrypt_key", body.encrypt_key.as_deref()),
            ("public_key", body.public_key.as_deref()),
            ("phone_number_id", body.phone_number_id.as_deref()),
            ("waba_id", body.waba_id.as_deref()),
        ]
        .into_iter()
        .filter_map(|(key, value)| normalize_optional_field(value).map(|value| (key, value)))
        .collect(),
    );
    descriptor.validate(&fields, false)?;

    // Resolve the effective owner. When `target_org_id` is set the bot
    // is written under the org's user_id so every admin can manage it
    // and the org-delete blocker treats it as a live org resource.
    let owner_id = resolve_create_owner(state, &actor, body.target_org_id.as_deref()).await?;

    // Create bot: verify token, encrypt, insert in pending status
    let proof_state = (link_claim.is_none()
        && crate::mw::auth::require_first_party_human(&auth_user).is_ok())
    .then_some(state);
    let create_result = channel_bot_service::create_bot_linked(
        &state.db,
        &state.config,
        &state.encryption_keys,
        &state.http_client,
        adapter,
        &actor,
        &owner_id,
        label,
        &fields,
        link_claim,
        proof_state,
    )
    .await?;

    let bot_id = create_result.bot.id.clone();
    let webhook_secret = create_result.webhook_secret;

    // Build the per-bot webhook URL (platform-specific path)
    let webhook_url = channel_bot_service::webhook_url(&state.config.base_url, &create_result.bot);

    let reg_result = if create_result.reused {
        channel_bot_service::verify_telegram_bot(
            &state.db,
            &state.encryption_keys,
            telegram_api,
            adapter,
            &bot_id,
            &owner_id,
            &state.config,
        )
        .await
        .map(|_| ())
    } else {
        channel_bot_service::register_webhook_with_telegram_api(
            &state.db,
            telegram_api,
            adapter,
            &bot_id,
            &body.bot_token,
            &webhook_url,
            &webhook_secret,
            &state.config,
        )
        .await
    };

    if let Err(e) = reg_result {
        // Webhook registration failed: mark the bot as failed and return error
        if !create_result.reused && !adapter.serializes_lifecycle() {
            let _ = channel_bot_service::mark_bot_failed(&state.db, &bot_id).await;
        }
        return Err(AppError::BadRequest(format!(
            "Webhook registration failed: {e}"
        )));
    }

    if !create_result.reused {
        emit_event(
            state.telemetry.as_deref(),
            &auth_user.user_id.to_string(),
            auth_user.api_key_id.as_deref(),
            &tele,
            TelemetryEvent::ChannelBotRegistered {
                platform: body.platform.clone(),
            },
        )
        .await;
    }

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        if create_result.reused {
            "channel_bot_verified"
        } else {
            "channel_bot_created"
        },
        Some(serde_json::json!({
            "bot_id": &bot_id,
            "platform": &body.platform,
            "label": &create_result.bot.label,
            "owner_user_id": &owner_id,
            "target_org_id": body.target_org_id,
        })),
    );

    Ok((
        if create_result.reused {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(
            CreateChannelBotResponse::from_bot(
                create_result.bot,
                descriptor,
                webhook_url,
                webhook_secret,
            )?
            .with_setup_warning(create_result.setup_warning),
        ),
    ))
}

/// POST /api/v1/channel-bots/telegram/profile
///
/// Looks up a bot token's public Telegram name so setup forms can suggest a
/// label. The token is only sent to Telegram; it is never stored or logged.
#[utoipa::path(
    post, path = "/api/v1/channel-bots/telegram/profile",
    request_body = TelegramBotProfileRequest,
    responses((status = 200, body = TelegramBotProfileResponse)),
    tag = "Channel bots"
)]
pub async fn telegram_bot_profile(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<TelegramBotProfileRequest>,
) -> AppResult<Json<TelegramBotProfileResponse>> {
    let adapter = resolve_adapter("telegram", &state.token_exchange_cache)?;
    telegram_bot_profile_with_adapter(&state, &auth_user, &body, adapter.as_ref()).await
}

pub(crate) async fn telegram_bot_profile_with_adapter(
    state: &AppState,
    auth_user: &AuthUser,
    body: &TelegramBotProfileRequest,
    adapter: &dyn PlatformAdapter,
) -> AppResult<Json<TelegramBotProfileResponse>> {
    let limiter = crate::mw::rate_limit::PerKeyRateLimiter::with_db(
        state.db.clone(),
        "channel_bot_telegram_profile",
        20,
        60,
    );
    if !limiter.check_shared(&auth_user.user_id.to_string()).await? {
        return Err(AppError::RateLimited);
    }
    let token = body.bot_token.trim();
    let fields = RegistrationValues([("bot_token", token)].into_iter().collect());
    adapter.registration().validate(&fields, false)?;
    let identity = adapter
        .verify_bot_token(
            &state.http_client,
            &BotCredentials {
                billing: None,
                token: &adapter.registration_token(&fields)?,
                platform_bot_id: None,
                platform_secrets: None,
            },
        )
        .await?;
    Ok(Json(TelegramBotProfileResponse {
        label: channel_bot_service::default_label(&identity),
        username: identity.platform_bot_username,
        display_name: identity.display_name,
    }))
}

/// PATCH /api/v1/channel-bots/{id}
#[utoipa::path(
    patch, path = "/api/v1/channel-bots/{id}",
    operation_id = "channel_update_bot",
    params(("id" = String, Path)),
    request_body = UpdateChannelBotRequest,
    responses((status = 200, body = ChannelBotDetailResponse)),
    tag = "Channel bots"
)]
pub async fn update_bot(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(bot_id): Path<String>,
    Json(body): Json<UpdateChannelBotRequest>,
) -> AppResult<Json<ChannelBotDetailResponse>> {
    let actor = auth_user.user_id.to_string();
    let (owner_id, bot) = resolve_bot_owner_for_write(&state, &actor, &bot_id).await?;
    let adapter = resolve_adapter(&bot.platform, &state.token_exchange_cache)?;

    let label = match body.label.as_deref() {
        Some(value) if value.trim().is_empty() => {
            return Err(AppError::ValidationError(
                "Label must be between 1 and 128 characters".to_string(),
            ));
        }
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.len() > 128 {
                return Err(AppError::ValidationError(
                    "Label must be between 1 and 128 characters".to_string(),
                ));
            }
            Some(trimmed)
        }
        None => None,
    };

    let verification_token = match body.verification_token.as_deref() {
        Some(value) if value.trim().is_empty() => {
            return Err(AppError::ValidationError(
                "Verification Token cannot be blank; PATCH the bot with a non-empty verification_token".to_string(),
            ));
        }
        Some(value) => Some(value.trim()),
        None => None,
    };

    let encrypt_key = match body.encrypt_key.as_deref() {
        Some(value) if value.trim().is_empty() => {
            crate::services::channel_bot_service::SecretPatch::Clear
        }
        Some(value) => crate::services::channel_bot_service::SecretPatch::Set(value.trim()),
        None => crate::services::channel_bot_service::SecretPatch::Unchanged,
    };

    let app_id = match body.app_id.as_deref() {
        Some(value) if value.trim().is_empty() => {
            return Err(AppError::ValidationError(
                "App ID cannot be blank".to_string(),
            ));
        }
        Some(value) => Some(value.trim()),
        None => None,
    };

    let app_secret = match body.app_secret.as_deref() {
        Some(value) if value.trim().is_empty() => {
            return Err(AppError::ValidationError(
                "App Secret cannot be blank".to_string(),
            ));
        }
        Some(value) => Some(value.trim()),
        None => None,
    };

    let mut updated = if let Some(url) = body.forward_url.as_ref() {
        super::login_client_context::require_first_party_human(&auth_user)?;
        if !adapter.supports_verified_forwarding() {
            return Err(AppError::ValidationError(
                "Only Lark and Feishu relay bots support forwarding".into(),
            ));
        }
        if body.x_events.is_some()
            || body.bot_token.is_some()
            || label.is_some()
            || verification_token.is_some()
            || body.encrypt_key.is_some()
            || app_id.is_some()
            || app_secret.is_some()
        {
            return Err(AppError::ValidationError(
                "Change the forward URL separately".into(),
            ));
        }
        let saved = crate::services::channel_forwarding::configure(
            &state.db,
            &state.encryption_keys,
            &actor,
            &bot,
            url,
        )
        .await?;
        audit_service::log_for_user(
            state.db.clone(),
            &auth_user,
            "channel_bot_forwarding_updated",
            Some(crate::services::channel_forwarding::audit_metadata(
                &bot.id,
                &actor,
                saved
                    .forward_origin
                    .as_deref()
                    .or(bot.forward_origin.as_deref()),
            )),
        );
        saved
    } else {
        channel_bot_service::update_bot_as_actor(
            &state.db,
            &state.encryption_keys,
            &state.http_client,
            adapter.as_ref(),
            &bot_id,
            channel_bot_service::UpdateBotAuthority {
                actor_id: &actor,
                owner_id: &owner_id,
            },
            crate::services::channel_bot_service::UpdateBotParams {
                x_events: body.x_events.as_deref(),
                bot_token: body.bot_token.as_deref().map(str::trim),
                label,
                verification_token,
                encrypt_key,
                app_id,
                app_secret,
            },
        )
        .await?
    };

    if body.forward_url.is_none() {
        audit_service::log_for_user(
            state.db.clone(),
            &auth_user,
            "channel_bot_updated",
            Some(serde_json::json!({
                "bot_id": &updated.id,
                "platform": &updated.platform,
                "owner_user_id": &owner_id,
                "x_events": &updated.x_events,
            })),
        );
    }

    if body.x_events.is_some() {
        crate::services::channel_connection_webhook_service::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            adapter.as_ref(),
            &updated,
            &state.config.base_url,
        )
        .await?;
        updated = channel_bot_service::get_bot(&state.db, &bot_id).await?;
    }

    let conversations_count = state
        .db
        .collection::<mongodb::bson::Document>(crate::models::channel_conversation::COLLECTION_NAME)
        .count_documents(mongodb::bson::doc! {
            "channel_bot_id": &updated.id,
            "is_active": true,
        })
        .await?;

    let (permission_setup_url, permission_setup_scopes) = lark_permission_payload(&updated);
    channel_bot_service::apply_manager_configuration_status(
        &state.db,
        std::slice::from_mut(&mut updated),
    )
    .await?;

    Ok(Json(ChannelBotDetailResponse {
        forward_url: crate::services::channel_forwarding::display(&updated),
        gateway_state: discord_gateway_state(&updated),
        last_verification: crate::services::channel_verification_service::current(
            &state.db,
            adapter.as_ref(),
            &updated,
        )
        .await?
        .map(Into::into),
        connection: ChannelConnectionState::new(&updated, adapter.as_ref(), &state.config),
        credential_source: updated.credential_source.clone(),
        managed_setup: updated.managed_setup.as_ref().map(Into::into),
        platform_config: adapter.registration().configuration(&updated)?,
        webhook_url: channel_bot_service::webhook_url(&state.config.base_url, &updated),
        webhook_secret_label: adapter.registration().webhook_secret_label,
        setup_instructions: if matches!(
            updated.credential_source.as_str(),
            "platform" | "telegram_manager"
        ) {
            &[]
        } else {
            adapter.registration().setup_instructions
        },
        id: updated.id,
        platform: updated.platform,
        label: updated.label,
        platform_bot_id: updated.platform_bot_id,
        platform_bot_username: updated.platform_bot_username,
        webhook_registered: updated.webhook_registered,
        status: updated.status,
        is_active: updated.is_active,
        app_secret_configured: updated.app_secret_encrypted.is_some(),
        lark_verification_token_configured: updated.lark_verification_token_encrypted.is_some(),
        lark_encrypt_key_configured: updated.lark_encrypt_key_encrypted.is_some(),
        conversations_count,
        created_at: updated.created_at.to_rfc3339(),
        updated_at: updated.updated_at.to_rfc3339(),
        user_id: updated.user_id,
        permission_setup_url,
        permission_setup_scopes,
    }))
}

/// GET /api/v1/channel-bots
#[utoipa::path(
    get, path = "/api/v1/channel-bots",
    operation_id = "channel_list_bots",
    params(ChannelBotListQuery),
    responses((status = 200, body = ChannelBotListResponse)),
    tag = "Channel bots"
)]
pub async fn list_bots(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<ChannelBotListQuery>,
) -> AppResult<Json<ChannelBotListResponse>> {
    let actor = auth_user.user_id.to_string();
    if query.scope.is_some() && query.org_id.is_some() {
        return Err(AppError::ValidationError(
            "scope and org_id cannot be combined".to_string(),
        ));
    }
    let (mut bots, single_owner_can_manage) = match query.scope {
        Some(ChannelBotListScope::All) => {
            let bots = if super::login_client_context::require_first_party_human(&auth_user).is_ok()
            {
                channel_bot_service::list_accessible_bots(&state.db, &actor).await?
            } else {
                channel_bot_service::list_all_bots(&state.db, &actor).await?
            };
            (bots, None)
        }
        Some(ChannelBotListScope::User) => (
            channel_bot_service::list_bots(&state.db, &actor).await?,
            Some(true),
        ),
        None => {
            let (owner_id, can_manage) =
                resolve_list_owner(&state, &auth_user, query.org_id.as_deref()).await?;
            (
                channel_bot_service::list_bots(&state.db, &owner_id).await?,
                Some(can_manage),
            )
        }
    };
    channel_bot_service::apply_manager_configuration_status(&state.db, &mut bots).await?;
    let total = bots.len() as u64;
    let owners = if single_owner_can_manage.is_none() {
        crate::services::org_agent_service::owners_for_page(
            &state.db,
            &actor,
            bots.iter().map(|bot| bot.user_id.as_str()).collect(),
        )
        .await?
    } else {
        std::collections::HashMap::new()
    };
    let items = bots
        .iter()
        .map(|bot| {
            let mut item = bot_to_item(bot);
            let can_manage = single_owner_can_manage.unwrap_or_else(|| {
                bot.user_id == actor
                    || owners
                        .get(&bot.user_id)
                        .is_some_and(|(access, _)| access.can_write())
            });
            if !can_manage {
                item.credential_source = None;
                item.gateway_state = None;
            }
            item
        })
        .collect();
    Ok(Json(ChannelBotListResponse { bots: items, total }))
}

/// GET /api/v1/channel-bots/{id}
#[utoipa::path(
    get, path = "/api/v1/channel-bots/{id}",
    operation_id = "channel_get_bot",
    params(("id" = String, Path)),
    responses((status = 200, body = ChannelBotReadResponse)),
    tag = "Channel bots"
)]
pub async fn get_bot(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(bot_id): Path<String>,
) -> AppResult<Json<ChannelBotReadResponse>> {
    let actor = auth_user.user_id.to_string();
    let (_owner_id, mut bot) = resolve_bot_owner_for_read(&state, &actor, &bot_id).await?;
    let access = org_service::resolve_owner_access(&state.db, &actor, &bot.user_id).await?;
    if !access.can_read() {
        return Err(AppError::ChannelBotNotFound(bot_id));
    }
    channel_bot_service::apply_manager_configuration_status(
        &state.db,
        std::slice::from_mut(&mut bot),
    )
    .await?;
    if !access.can_write() {
        return Ok(Json(ChannelBotReadResponse::Member(
            ChannelBotMemberResponse {
                id: bot.id,
                platform: bot.platform,
                label: bot.label,
                platform_bot_username: bot.platform_bot_username,
                status: bot.status,
                is_active: bot.is_active,
                webhook_registered: bot.webhook_registered,
                user_id: bot.user_id,
                created_at: bot.created_at.to_rfc3339(),
                updated_at: bot.updated_at.to_rfc3339(),
                can_manage: false,
            },
        )));
    }
    let adapter = resolve_adapter(&bot.platform, &state.token_exchange_cache)?;

    // Count active conversations for this bot
    let conversations_count = state
        .db
        .collection::<mongodb::bson::Document>(crate::models::channel_conversation::COLLECTION_NAME)
        .count_documents(mongodb::bson::doc! {
            "channel_bot_id": &bot.id,
            "is_active": true,
        })
        .await?;

    let (permission_setup_url, permission_setup_scopes) = lark_permission_payload(&bot);

    Ok(Json(ChannelBotReadResponse::Management(Box::new(
        ChannelBotDetailResponse {
            forward_url: crate::services::channel_forwarding::display(&bot),
            gateway_state: discord_gateway_state(&bot),
            last_verification: crate::services::channel_verification_service::current(
                &state.db,
                adapter.as_ref(),
                &bot,
            )
            .await?
            .map(Into::into),
            connection: ChannelConnectionState::new(&bot, adapter.as_ref(), &state.config),
            credential_source: bot.credential_source.clone(),
            managed_setup: bot.managed_setup.as_ref().map(Into::into),
            platform_config: adapter.registration().configuration(&bot)?,
            webhook_url: channel_bot_service::webhook_url(&state.config.base_url, &bot),
            webhook_secret_label: adapter.registration().webhook_secret_label,
            setup_instructions: if matches!(
                bot.credential_source.as_str(),
                "platform" | "telegram_manager"
            ) {
                &[]
            } else {
                adapter.registration().setup_instructions
            },
            id: bot.id,
            platform: bot.platform,
            label: bot.label,
            platform_bot_id: bot.platform_bot_id,
            platform_bot_username: bot.platform_bot_username,
            webhook_registered: bot.webhook_registered,
            status: bot.status,
            is_active: bot.is_active,
            app_secret_configured: bot.app_secret_encrypted.is_some(),
            lark_verification_token_configured: bot.lark_verification_token_encrypted.is_some(),
            lark_encrypt_key_configured: bot.lark_encrypt_key_encrypted.is_some(),
            conversations_count,
            created_at: bot.created_at.to_rfc3339(),
            updated_at: bot.updated_at.to_rfc3339(),
            user_id: bot.user_id,
            permission_setup_url,
            permission_setup_scopes,
        },
    ))))
}

/// DELETE /api/v1/channel-bots/{id}
#[utoipa::path(
    delete, path = "/api/v1/channel-bots/{id}",
    operation_id = "delete_channel_bot",
    params(("id" = String, Path)),
    responses((status = 200, body = DeleteChannelBotResponse), (status = 204, description = "Deleted without a cleanup receipt")),
    tag = "Channel bots"
)]
pub async fn delete_bot(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(bot_id): Path<String>,
) -> AppResult<impl IntoResponse> {
    let actor = auth_user.user_id.to_string();

    // Resolve the effective owner (personal or org via admin access).
    let (owner_id, bot) = resolve_bot_owner_for_write(&state, &actor, &bot_id).await?;
    #[cfg(test)]
    if crate::services::channel_adapters::meta::is_meta(&bot.platform) {
        crate::services::durable_wake_tests::after("meta_delete_after_authorization").await;
    }
    let adapter = resolve_adapter(&bot.platform, &state.token_exchange_cache)?;

    let managed_webhook_cleanup = if crate::services::channel_adapters::meta::is_meta(&bot.platform)
    {
        channel_bot_service::delete_bot_observed_with_state(&state, adapter.as_ref(), &bot, &actor)
            .await?
    } else {
        channel_bot_service::delete_bot_with_state(&state, adapter.as_ref(), &bot_id, &owner_id)
            .await?
    };

    emit_event(
        state.telemetry.as_deref(),
        &auth_user.user_id.to_string(),
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::ChannelBotDeleted {
            platform: bot.platform.clone(),
        },
    )
    .await;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "channel_bot_deleted",
        Some(serde_json::json!({
            "managed_webhook_cleanup": managed_webhook_cleanup,
            "bot_id": &bot_id,
            "platform": &bot.platform,
            "owner_user_id": &owner_id,
        })),
    );

    if adapter.serializes_lifecycle() {
        return Ok(Json(DeleteChannelBotResponse {
            local_delivery_stopped: crate::services::channel_adapters::meta::is_meta(&bot.platform)
                .then_some(true),
            webhook_cleanup: managed_webhook_cleanup,
        })
        .into_response());
    }
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// POST /api/v1/channel-bots/{id}/verify
#[utoipa::path(
    post, path = "/api/v1/channel-bots/{id}/verify",
    operation_id = "channel_verify_bot",
    params(("id" = String, Path)),
    responses((status = 200, body = VerifyBotResponse)),
    tag = "Channel bots"
)]
pub async fn verify_bot(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(bot_id): Path<String>,
) -> AppResult<Json<VerifyBotResponse>> {
    let actor = auth_user.user_id.to_string();
    let (_owner_id, bot) = resolve_bot_owner_for_write(&state, &actor, &bot_id).await?;
    let adapter = resolve_adapter(&bot.platform, &state.token_exchange_cache)?;
    verify_bot_with_adapter(
        &state,
        bot,
        adapter.as_ref(),
        &crate::services::telegram_new_api::TelegramApi::new(&state.http_client),
        auth_user.api_key_id.as_deref(),
    )
    .await
}

/// GET /api/v1/channel-bots/{id}/health
#[utoipa::path(
    get, path = "/api/v1/channel-bots/{id}/health",
    operation_id = "channel_health",
    params(("id" = String, Path)),
    responses((status = 200, body = ChannelBotHealthResponse)),
    tag = "Channel bots"
)]
pub async fn health(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(bot_id): Path<String>,
) -> AppResult<Json<ChannelBotHealthResponse>> {
    let actor = auth_user.user_id.to_string();
    let (owner, mut bot) = resolve_bot_owner_for_read(&state, &actor, &bot_id).await?;
    channel_bot_service::apply_manager_configuration_status(
        &state.db,
        std::slice::from_mut(&mut bot),
    )
    .await?;
    let can_write = org_service::resolve_owner_access(&state.db, &actor, &owner)
        .await?
        .can_write();
    let gateway = channel_bot_service::gateway_linked(&state.db, &bot.id).await?;
    let mut response = health_loaded(&state, &bot, gateway, can_write).await?;
    response.include_diagnostics = can_write;
    Ok(Json(response))
}

/// POST /api/v1/channel-bots/{id}/resubscribe
///
/// Re-registers the platform webhook subscription, then reads it back live.
#[utoipa::path(
    post, path = "/api/v1/channel-bots/{id}/resubscribe",
    operation_id = "channel_resubscribe",
    params(("id" = String, Path)),
    responses((status = 200, body = ChannelBotHealthResponse)),
    tag = "Channel bots"
)]
pub async fn resubscribe(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(bot_id): Path<String>,
) -> AppResult<Json<ChannelBotHealthResponse>> {
    let actor = auth_user.user_id.to_string();
    let (_owner, bot) = resolve_bot_owner_for_write(&state, &actor, &bot_id).await?;
    if bot.platform != "x" {
        return Err(AppError::ValidationError(
            "resubscribe is supported only for X bots".into(),
        ));
    }
    let adapter = resolve_adapter(&bot.platform, &state.token_exchange_cache)?;
    let outcome = resubscribe_with_adapter(&state, &bot, adapter.as_ref()).await;
    crate::services::audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "channel_bot_resubscribed",
        Some(serde_json::json!({
            "bot_id": bot.id,
            "platform": bot.platform,
            "outcome": match &outcome {
                Ok(true) => "registered",
                Ok(false) => "not_registered",
                Err(_) => "failed",
            },
        })),
    );
    outcome?;
    let updated = channel_bot_service::get_bot(&state.db, &bot.id).await?;
    let gateway = channel_bot_service::gateway_linked(&state.db, &bot.id).await?;
    Ok(Json(health_loaded(&state, &updated, gateway, true).await?))
}

pub(crate) async fn resubscribe_with_adapter(
    state: &AppState,
    bot: &crate::models::channel_bot::ChannelBot,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
) -> AppResult<bool> {
    let configured = crate::services::channel_connection_webhook_service::configure(
        &state.db,
        &state.billing,
        &state.encryption_keys,
        &state.http_client,
        adapter,
        bot,
        &state.config.base_url,
    )
    .await?;
    if !configured {
        // Platform webhook credentials are missing: only an admin can fix it.
        channel_bot_service::record_subscription_state(
            &state.db,
            &bot.id,
            false,
            Some(crate::services::channel_bot_health::codes::WEBHOOK_UNCONFIGURED),
        )
        .await?;
        return Ok(false);
    }
    let current = channel_bot_service::get_bot(&state.db, &bot.id).await?;
    let live = crate::services::channel_connection_webhook_service::check_live(
        &state.db,
        &state.encryption_keys,
        &state.http_client,
        adapter,
        &current,
        &state.config.base_url,
    )
    .await;
    let live = match live {
        Ok(live) => live,
        Err(error) => {
            tracing::warn!(bot_id = %bot.id, error = %error, "X webhook subscription read-back failed after resubscribe");
            let _ =
                channel_bot_service::record_subscription_check_failure(&state.db, &bot.id).await;
            return Ok(true);
        }
    };
    Ok(live.is_none_or(|status| status.registered))
}

pub(crate) async fn verify_bot_with_adapter(
    state: &AppState,
    bot: crate::models::channel_bot::ChannelBot,
    adapter: &dyn PlatformAdapter,
    telegram_api: &crate::services::telegram_new_api::TelegramApi<'_>,
    api_key_id: Option<&str>,
) -> AppResult<Json<VerifyBotResponse>> {
    if crate::services::channel_adapters::meta::is_meta(&bot.platform) {
        crate::services::channel_meta_service::MetaService::from(state)
            .verify(&bot)
            .await?;
        let current = channel_bot_service::get_bot(&state.db, &bot.id).await?;
        return Ok(Json(VerifyBotResponse::from_bot(
            current,
            VerificationScope::CredentialsAndWebhook,
            None,
        )));
    }
    if bot.platform == "telegram" {
        let verified = channel_bot_service::verify_telegram_bot(
            &state.db,
            &state.encryption_keys,
            telegram_api,
            adapter,
            &bot.id,
            &bot.user_id,
            &state.config,
        )
        .await?;
        return Ok(Json(VerifyBotResponse::from_bot(
            verified,
            VerificationScope::CredentialsAndWebhook,
            None,
        )));
    }
    if bot.platform == "telegram-new" {
        if !bot.is_active || bot.status == "suspended" {
            return Err(AppError::Conflict(
                "This Telegram bot requires fresh approval; verification cannot reactivate it."
                    .into(),
            ));
        }
        if bot.status != "active" {
            return Err(AppError::Conflict(
                "Continue the Telegram bot creation request to finish setting up this bot.".into(),
            ));
        }
    }
    if adapter.records_verification_result() {
        let check = crate::services::channel_verification_service::verify(
            &state.db,
            &state.encryption_keys,
            &state.http_client,
            adapter,
            &bot,
        )
        .await?;
        let current = channel_bot_service::get_bot(&state.db, &bot.id).await?;
        let observed =
            crate::services::channel_verification_service::current(&state.db, adapter, &current)
                .await?
                .filter(|observed| observed.attempt_id == check.attempt_id)
                .ok_or_else(|| {
                    AppError::Conflict(
                        "Bot credentials or verification changed. Run verification again.".into(),
                    )
                })?;
        return Ok(Json(VerifyBotResponse::from_bot(
            current,
            VerificationScope::Credentials,
            Some(observed.into()),
        )));
    }

    if adapter.serializes_lifecycle() {
        let url = format!(
            "{}/api/v1/webhooks/channel/{}/{}",
            state.config.base_url, bot.platform, bot.id
        );
        let verified = channel_bot_service::verify_serialized_bot(
            &state.db,
            &state.encryption_keys,
            &state.http_client,
            adapter,
            &bot.id,
            &bot.user_id,
            &url,
        )
        .await?;
        return Ok(Json(VerifyBotResponse::from_bot(
            verified,
            VerificationScope::CredentialsAndWebhook,
            None,
        )));
    }

    let bot_token = crate::services::channel_credentials::resolve_bot_token(
        &state.db,
        &state.encryption_keys,
        adapter,
        &bot,
    )
    .await?;
    let platform_secrets = if bot.credential_source == "platform" {
        Some(
            crate::services::channel_managed::build_verify_secrets(
                &state.db,
                &state.encryption_keys,
                adapter,
                &bot,
            )
            .await?,
        )
    } else {
        None
    };

    let channel_billing = crate::services::channel_billing_service::ChannelBilling::for_bot(
        &state.db,
        &state.billing,
        &bot,
        api_key_id,
    );
    adapter
        .verify_bot_token(
            &state.http_client,
            &BotCredentials {
                billing: channel_billing.as_ref(),
                token: &bot_token,
                platform_bot_id: Some(&bot.platform_bot_id),
                platform_secrets: platform_secrets.as_ref(),
            },
        )
        .await?;

    if bot.credential_source != "connection" {
        ensure_verify_material_present(&bot, adapter)?;
    }

    if bot.credential_source == "connection" {
        if crate::services::channel_connection_webhook_service::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            adapter,
            &bot,
            &state.config.base_url,
        )
        .await?
        {
            // Setup reported success; confirm it with a read-only live check.
            let configured = channel_bot_service::get_bot(&state.db, &bot.id).await?;
            let live = crate::services::channel_connection_webhook_service::check_live(
                &state.db,
                &state.encryption_keys,
                &state.http_client,
                adapter,
                &configured,
                &state.config.base_url,
            )
            .await;
            if let Err(error) = live {
                tracing::warn!(bot_id = %bot.id, error = %error, "X webhook subscription read-back failed after verify");
                let _ = channel_bot_service::record_subscription_check_failure(&state.db, &bot.id)
                    .await;
            }
            let current = channel_bot_service::get_bot(&state.db, &bot.id).await?;
            return Ok(Json(VerifyBotResponse::from_bot(
                current,
                VerificationScope::CredentialsAndWebhook,
                None,
            )));
        }
        ensure_verify_material_present(&bot, adapter)?;
    }

    // A manual webhook or Gateway receives its activation evidence from ingress.
    // Running registration here would reset that evidence even for an active bot.
    let registration = adapter.registration();
    if !registration.automatic_webhook
        || registration.preserve_subscription_on_verify
        || bot.platform == "telegram-new"
    {
        if !registration.automatic_webhook && !registration.preserve_subscription_on_verify {
            channel_bot_service::resume_manual_registration(&state.db, adapter, &bot).await?;
        }
        let current = channel_bot_service::get_bot(&state.db, &bot.id).await?;
        let scope = if adapter.platform_id() == "openclaw" {
            // The legacy adapter can load the stored token but has no identity API.
            VerificationScope::StoredCredentials
        } else {
            VerificationScope::Credentials
        };
        return Ok(Json(VerifyBotResponse::from_bot(current, scope, None)));
    }

    // Re-register webhook with a fresh secret. The original raw secret is not
    // stored (only its SHA-256 hash), so we generate a new one and update the
    // stored hash accordingly.
    let webhook_url = format!(
        "{}/api/v1/webhooks/channel/{}/{}",
        state.config.base_url, bot.platform, bot.id
    );

    let raw_secret = {
        use rand::Rng;
        let mut bytes = [0u8; 32];
        crate::crypto::os_rng().fill_bytes(&mut bytes);
        hex::encode(bytes)
    };
    let new_hash = {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(raw_secret.as_bytes());
        hex::encode(hasher.finalize())
    };

    let reg_result = channel_bot_service::register_webhook(
        &state.db,
        &state.http_client,
        adapter,
        &bot.id,
        &bot_token,
        &webhook_url,
        &raw_secret,
        &state.config,
    )
    .await;

    // Update the stored hash to match the new secret
    if reg_result.is_ok() {
        state
            .db
            .collection::<crate::models::channel_bot::ChannelBot>(
                crate::models::channel_bot::COLLECTION_NAME,
            )
            .update_one(
                mongodb::bson::doc! { "_id": &bot.id },
                mongodb::bson::doc! { "$set": { "webhook_secret_hash": &new_hash } },
            )
            .await?;
    } else {
        channel_bot_service::mark_bot_failed(&state.db, &bot.id).await?;
    }

    let current = channel_bot_service::get_bot(&state.db, &bot.id).await?;
    Ok(Json(VerifyBotResponse::from_bot(
        current,
        VerificationScope::CredentialsAndWebhook,
        None,
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handlers::credential_record_fixtures::BotSecret;

    #[test]
    fn health_without_loaded_intake_preserves_legacy_recommendations() {
        let mut bot = make_telegram_bot();
        for platform in ["telegram", "discord"] {
            bot.platform = platform.into();
            let unloaded = serde_json::to_value(health_for(&bot, false, true)).unwrap();
            assert!(unloaded.get("discord_intake").is_none());
            assert_eq!(unloaded["recommended_action"], "none");
            assert_eq!(unloaded["recommended_action_text"], "Healthy.");
        }
        let gateway = serde_json::to_value(health_for(&bot, true, false)).unwrap();
        assert!(gateway.get("discord_intake").is_none());
        assert!(gateway.get("recommended_action").is_some());
        assert!(gateway.get("diagnostics").is_some());
        assert_eq!(gateway["can_write"], false);
    }

    #[test]
    fn member_health_projection_is_separate_from_recovery_permission() {
        let bot = make_telegram_bot();
        let mut response = health_for(&bot, true, false);
        response.include_diagnostics = false;
        let member = serde_json::to_value(response).unwrap();
        assert_eq!(member.as_object().unwrap().len(), 9);
        assert!(member.get("recommended_action").is_none());
        assert!(member.get("diagnostics").is_none());
        assert_eq!(member["can_write"], false);
    }

    #[tokio::test]
    async fn gateway_health_reports_missing_provider_event_until_delivery_recovers() {
        let db = crate::test_utils::connect_test_database("bot_health_not_received")
            .await
            .unwrap();
        crate::services::nyxbot_gateway_release_service::ensure_indexes(&db)
            .await
            .unwrap();
        let state = crate::test_utils::test_app_state(db.clone());
        let mut bot = make_telegram_bot();
        bot.platform = "telegram-new".into();
        bot.status = "active".into();
        db.collection::<crate::models::channel_bot::ChannelBot>(
            crate::models::channel_bot::COLLECTION_NAME,
        )
        .insert_one(&bot)
        .await
        .unwrap();
        let read_health = || {
            health(
                State(state.clone()),
                crate::test_utils::test_auth_user(&bot.user_id),
                Path(bot.id.clone()),
            )
        };
        let message_at = bson::DateTime::parse_rfc3339_str("2026-01-02T03:04:05.678Z").unwrap();
        let channels =
            db.collection::<bson::Document>(crate::models::nyxbot_channel::COLLECTION_NAME);
        channels
            .insert_one(doc! {
                "delivery_failed_at": message_at,
                "_id": "binding", "channel_bot_id": &bot.id, "user_id": &bot.user_id,
                "created_at": bson::DateTime::now(), "status": "active", "transport": "gateway",
                "delivery_status": "failing", "delivery_error": "not_received",
            })
            .await
            .unwrap();
        // A later failed setup can coexist with the active gateway connection.
        channels
            .insert_one(doc! {
                "_id": "later-attempt", "channel_bot_id": &bot.id, "user_id": &bot.user_id,
                "created_at": bson::DateTime::now(), "status": "failed", "transport": "gateway",
                "delivery_status": "failing", "delivery_error": "not_received",
            })
            .await
            .unwrap();

        let Json(failing) = read_health().await.unwrap();
        assert_eq!(failing.status, "active");
        assert_eq!(failing.recommended_action, "contact_admin");
        assert!(
            failing
                .recommended_action_text
                .contains("matching provider event")
        );

        channels
            .update_one(
                doc! {"_id": "binding"},
                doc! {
                    "$set": {"delivery_status": "ok"}, "$unset": {"delivery_error": ""},
                },
            )
            .await
            .unwrap();
        assert!(
            failing
                .recommended_action_text
                .contains("2026-01-02 03:04:05.678 UTC")
        );
        let Json(recovered) = read_health().await.unwrap();
        assert_eq!(recovered.recommended_action, "gateway");
        db.drop().await.unwrap();
    }

    #[test]
    fn list_gateway_state_is_discord_only_and_legacy_rows_omit_it() {
        let mut bot = make_telegram_bot();
        for platform in ["discord", "telegram", "x"] {
            bot.platform = platform.into();
            for state in [
                "connected",
                "connecting",
                "disconnected",
                "waiting_capacity",
            ] {
                bot.diagnostics.discord_gateway =
                    Some(crate::models::discord_gateway::DiscordGatewayStatus {
                        state: state.into(),
                        reason: None,
                        updated_at: Utc::now(),
                    });
                let value = serde_json::to_value(bot_to_item(&bot)).unwrap();
                if platform == "discord" {
                    assert_eq!(value["gateway_state"], state);
                } else {
                    assert!(value.get("gateway_state").is_none());
                }
                assert_eq!(value["webhook_registered"], false);
            }
            let mut legacy = bson::to_document(&bot).unwrap();
            legacy.remove("diagnostics");
            let legacy = bson::from_document(legacy).unwrap();
            let value = serde_json::to_value(bot_to_item(&legacy)).unwrap();
            assert!(value.get("gateway_state").is_none());
        }
    }

    #[tokio::test]
    async fn discord_verify_matches_detail_and_health_after_checking_credentials() {
        use crate::services::channel_adapters::discord::DiscordAdapter;
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user};
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{method, path},
        };

        let db = connect_test_database("discord_verify_status")
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/users/@me"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"id": "123", "username": "bot"})),
            )
            .expect(4)
            .mount(&server)
            .await;
        let adapter = DiscordAdapter::media_test_adapter(&server.uri());
        for (status, expected) in [
            ("pending_webhook", "pending_webhook"),
            ("active", "active"),
            ("pending", "pending_webhook"),
            ("failed", "pending_webhook"),
        ] {
            let mut bot = make_telegram_bot();
            bot.platform = "discord".into();
            bot.public_key = Some("a".repeat(64));
            BotSecret::Token
                .set(&state.encryption_keys, &mut bot, b"test-token")
                .await;
            bot.status = status.into();
            if status == "active" {
                bot.diagnostics.discord_gateway =
                    Some(crate::models::discord_gateway::DiscordGatewayStatus {
                        state: "connected".into(),
                        reason: None,
                        updated_at: Utc::now(),
                    });
            }
            db.collection::<crate::models::channel_bot::ChannelBot>(
                crate::models::channel_bot::COLLECTION_NAME,
            )
            .insert_one(&bot)
            .await
            .unwrap();

            let auth = || test_auth_user(&bot.user_id);
            let id = || Path(bot.id.clone());
            let Json(verified) = verify_bot_with_adapter(
                &state,
                bot.clone(),
                &adapter,
                &crate::services::telegram_new_api::TelegramApi::new(&state.http_client),
                None,
            )
            .await
            .unwrap();
            let Json(detail) = get_bot(State(state.clone()), auth(), id()).await.unwrap();
            let Json(health) = health(State(state.clone()), auth(), id()).await.unwrap();
            crate::api_docs::contract_tests::check_json(
                "/api/v1/channel-bots/{id}",
                "get",
                "200",
                &serde_json::to_value(&detail).unwrap(),
            );
            crate::api_docs::contract_tests::check_json(
                "/api/v1/channel-bots/{id}/verify",
                "post",
                "200",
                &serde_json::to_value(&verified).unwrap(),
            );
            crate::api_docs::contract_tests::check_json(
                "/api/v1/channel-bots/{id}/health",
                "get",
                "200",
                &serde_json::to_value(&health).unwrap(),
            );
            let detail = match detail {
                ChannelBotReadResponse::Management(detail) => detail,
                _ => panic!("owner must receive management detail"),
            };
            assert_eq!(verified.status, detail.status);
            assert_eq!(verified.webhook_registered, detail.webhook_registered);
            assert_eq!(verified.status, health.status);
            assert_eq!(verified.webhook_registered, health.webhook_registered);
            assert_eq!(verified.status, expected);
            assert!(matches!(
                verified.verification_scope,
                VerificationScope::Credentials
            ));
            assert!(!verified.webhook_registered);
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn detail_gateway_state_matches_list_without_claiming_a_webhook() {
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user};
        let db = connect_test_database("channel_bot_gateway_state")
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        for (platform, gateway) in [
            ("discord", Some("connected")),
            ("discord", None),
            ("telegram", Some("connected")),
        ] {
            let mut bot = make_telegram_bot();
            bot.platform = platform.into();
            bot.diagnostics.discord_gateway =
                gateway.map(
                    |state| crate::models::discord_gateway::DiscordGatewayStatus {
                        state: state.into(),
                        reason: None,
                        updated_at: Utc::now(),
                    },
                );
            db.collection::<crate::models::channel_bot::ChannelBot>(
                crate::models::channel_bot::COLLECTION_NAME,
            )
            .insert_one(&bot)
            .await
            .unwrap();
            let Json(response) = get_bot(
                State(state.clone()),
                test_auth_user(&bot.user_id),
                Path(bot.id.clone()),
            )
            .await
            .unwrap();
            let detail = serde_json::to_value(response).unwrap();
            let item = serde_json::to_value(bot_to_item(&bot)).unwrap();
            assert_eq!(detail.get("gateway_state"), item.get("gateway_state"));
            assert_eq!(detail["webhook_registered"], false);
        }
        db.drop().await.unwrap();
    }

    #[test]
    fn list_scope_query_accepts_all_and_user_and_rejects_unknown_scopes() {
        let query = Query::<ChannelBotListQuery>::try_from_uri(
            &"/api/v1/channel-bots?scope=all".parse().unwrap(),
        )
        .unwrap();
        assert!(matches!(query.scope, Some(ChannelBotListScope::All)));
        let query = Query::<ChannelBotListQuery>::try_from_uri(
            &"/api/v1/channel-bots?scope=user".parse().unwrap(),
        )
        .unwrap();
        assert!(matches!(query.scope, Some(ChannelBotListScope::User)));
        assert!(
            Query::<ChannelBotListQuery>::try_from_uri(
                &"/api/v1/channel-bots?scope=everyone".parse().unwrap(),
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn list_all_scopes_preserves_owner_access_and_existing_lists() {
        use crate::models::org_membership::{COLLECTION_NAME as MEMBERSHIPS, OrgRole};
        use crate::models::user::{COLLECTION_NAME as USERS, UserType};
        use crate::test_utils::{
            connect_test_database, test_app_state, test_auth_user, test_membership, test_user,
        };

        let db = connect_test_database("channel_bot_all_scopes")
            .await
            .unwrap();
        let actor = uuid::Uuid::new_v4().to_string();
        for (owner, role) in [
            ("admin-a", OrgRole::Admin),
            ("admin-b", OrgRole::Admin),
            ("member", OrgRole::Member),
            ("viewer", OrgRole::Viewer),
            ("revoked", OrgRole::Admin),
            ("missing-org", OrgRole::Admin),
            ("other-person", OrgRole::Admin),
        ] {
            if owner != "missing-org" {
                let user_type = if owner == "other-person" {
                    UserType::Person
                } else {
                    UserType::Org
                };
                db.collection(USERS)
                    .insert_one(test_user(owner, user_type))
                    .await
                    .unwrap();
            }
            let mut membership = test_membership(owner, &actor, role, None);
            if owner == "revoked" {
                membership.revoked_at = Some(Utc::now());
            }
            db.collection(MEMBERSHIPS)
                .insert_one(membership)
                .await
                .unwrap();
        }
        let bots = db.collection::<crate::models::channel_bot::ChannelBot>(
            crate::models::channel_bot::COLLECTION_NAME,
        );
        let now = Utc::now();
        for (index, owner) in [
            actor.as_str(),
            "admin-a",
            "admin-b",
            "member",
            "viewer",
            "revoked",
            "missing-org",
            "other-person",
            "unrelated",
        ]
        .into_iter()
        .enumerate()
        {
            let mut bot = make_telegram_bot();
            bot.user_id = owner.to_string();
            bot.created_at = now + chrono::Duration::seconds(index as i64);
            bots.insert_one(bot).await.unwrap();
        }
        let mut deleted = make_telegram_bot();
        deleted.user_id = actor.clone();
        deleted.is_active = false;
        bots.insert_one(deleted).await.unwrap();

        let state = test_app_state(db.clone());
        let Json(response) = list_bots(
            State(state.clone()),
            test_auth_user(&actor),
            Query(ChannelBotListQuery {
                scope: Some(ChannelBotListScope::All),
                org_id: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(response.total, 4);
        assert_eq!(
            response
                .bots
                .iter()
                .map(|bot| bot.user_id.as_str())
                .collect::<Vec<_>>(),
            vec!["member", "admin-b", "admin-a", actor.as_str()]
        );

        for (scope, org_id) in [
            (None, None),
            (Some(ChannelBotListScope::User), None),
            (None, Some("admin-a")),
            (None, Some("member")),
        ] {
            let Json(response) = list_bots(
                State(state.clone()),
                test_auth_user(&actor),
                Query(ChannelBotListQuery {
                    scope,
                    org_id: org_id.map(str::to_string),
                }),
            )
            .await
            .unwrap();
            assert_eq!(response.total, 1);
            assert_eq!(response.bots[0].user_id, org_id.unwrap_or(&actor));
        }
        assert!(matches!(
            list_bots(
                State(state.clone()),
                test_auth_user(&actor),
                Query(ChannelBotListQuery {
                    scope: None,
                    org_id: Some("viewer".to_string())
                }),
            )
            .await,
            Err(AppError::OrgRoleInsufficient(_))
        ));
        for scope in [ChannelBotListScope::All, ChannelBotListScope::User] {
            assert!(matches!(
                list_bots(
                    State(state.clone()),
                    test_auth_user(&actor),
                    Query(ChannelBotListQuery {
                        scope: Some(scope),
                        org_id: Some("admin-a".to_string())
                    }),
                )
                .await,
                Err(AppError::ValidationError(_))
            ));
        }

        db.collection::<bson::Document>(MEMBERSHIPS)
            .update_many(
                bson::doc! { "member_user_id": &actor },
                bson::doc! { "$set": { "revoked_at": bson::DateTime::now() } },
            )
            .await
            .unwrap();
        let Json(response) = list_bots(
            State(state),
            test_auth_user(&actor),
            Query(ChannelBotListQuery {
                scope: Some(ChannelBotListScope::All),
                org_id: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(response.total, 1);
        assert_eq!(response.bots[0].user_id, actor);
    }

    #[test]
    fn create_response_only_exposes_dashboard_verification_secrets() {
        let cache = std::sync::Arc::new(
            crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
        );
        for platform in ["telegram", "whatsapp"] {
            let mut bot = make_telegram_bot();
            bot.platform = platform.to_string();
            let descriptor = resolve_adapter(platform, &cache).unwrap().registration();
            let response = CreateChannelBotResponse::from_bot(
                bot,
                descriptor,
                "https://nyxid.example/webhook".to_string(),
                "generated-secret".to_string(),
            )
            .unwrap();
            let json = serde_json::to_value(response).unwrap();
            if platform == "telegram" {
                assert!(json.get("webhook_secret").is_none());
                assert!(json["webhook_secret_label"].is_null());
            } else {
                assert_eq!(json["webhook_secret"], "generated-secret");
                assert_eq!(json["webhook_secret_label"], "Verify Token");
            }
        }
    }
    use chrono::Utc;

    fn make_lark_bot(has_verification_token: bool) -> crate::models::channel_bot::ChannelBot {
        crate::models::channel_bot::ChannelBot {
            meta_binding: None,
            manager_instance: None,
            diagnostics: Default::default(),
            x_events: None,
            last_verification: None,
            ownership_version: 0,
            guest_access_v1: false,
            guest_access_v1_revision: 0,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            platform: "lark".to_string(),
            label: "Test Lark Bot".to_string(),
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
            platform_bot_id: "cli_test".to_string(),
            platform_bot_username: "testbot".to_string(),
            webhook_registered: false,
            webhook_secret_hash: "unused".to_string(),
            app_id: Some("cli_test".to_string()),
            app_secret_encrypted: None,
            lark_verification_token_encrypted: has_verification_token.then(|| vec![1, 2, 3]),
            lark_encrypt_key_encrypted: None,
            forward_url_encrypted: None,
            forward_origin: None,
            public_key: None,
            status: "pending_webhook".to_string(),
            is_active: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn verify_requires_lark_verification_token_to_be_configured() {
        let bot = make_lark_bot(false);
        let err = ensure_verify_material_present(
            &bot,
            resolve_adapter(
                &bot.platform,
                &std::sync::Arc::new(
                    crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
                ),
            )
            .unwrap()
            .as_ref(),
        )
        .unwrap_err();

        assert!(matches!(err, AppError::ValidationError(_)));
        assert!(err.to_string().contains("missing Verification Token"));
        assert!(err.to_string().contains(&bot.id));
    }

    #[test]
    fn verify_allows_lark_bot_when_verification_token_is_present() {
        let bot = make_lark_bot(true);
        ensure_verify_material_present(
            &bot,
            resolve_adapter(
                &bot.platform,
                &std::sync::Arc::new(
                    crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
                ),
            )
            .unwrap()
            .as_ref(),
        )
        .expect("verification token should satisfy verify precondition");
    }

    fn make_telegram_bot() -> crate::models::channel_bot::ChannelBot {
        crate::models::channel_bot::ChannelBot {
            meta_binding: None,
            manager_instance: None,
            diagnostics: Default::default(),
            x_events: None,
            last_verification: None,
            ownership_version: 0,
            guest_access_v1: false,
            guest_access_v1_revision: 0,
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            platform: "telegram".to_string(),
            label: "TG Bot".to_string(),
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
            bot_token_encrypted: vec![0; 8],
            platform_bot_id: "123".to_string(),
            platform_bot_username: "tgbot".to_string(),
            webhook_registered: false,
            webhook_secret_hash: "hash".to_string(),
            app_id: None,
            app_secret_encrypted: None,
            lark_verification_token_encrypted: None,
            lark_encrypt_key_encrypted: None,
            forward_url_encrypted: None,
            forward_origin: None,
            public_key: None,
            status: "pending".to_string(),
            is_active: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn lark_permission_payload_for_lark_bot_returns_url_and_scopes() {
        let bot = make_lark_bot(true);
        let (url, scopes) = lark_permission_payload(&bot);
        let url = url.expect("Lark bot with app_id should produce a permission URL");
        assert!(url.starts_with("https://open.larksuite.com/app/cli_test/auth?q="));
        assert!(url.ends_with("&op_from=openapi"));
        assert_eq!(
            scopes.unwrap(),
            vec![
                "im:message".to_string(),
                "im:message:send_as_bot".to_string(),
                "im:resource".to_string()
            ]
        );
    }

    #[test]
    fn lark_permission_payload_skips_non_lark_platforms() {
        let bot = make_telegram_bot();
        let (url, scopes) = lark_permission_payload(&bot);
        assert!(url.is_none());
        assert!(scopes.is_none());
    }

    #[test]
    fn lark_permission_payload_skips_lark_bot_without_app_id() {
        let mut bot = make_lark_bot(true);
        bot.app_id = None;
        let (url, scopes) = lark_permission_payload(&bot);
        assert!(url.is_none());
        assert!(scopes.is_none());
    }

    #[test]
    fn lark_permission_payload_uses_feishu_host_for_china_region() {
        let mut bot = make_lark_bot(true);
        bot.platform = "feishu".to_string();
        let (url, _) = lark_permission_payload(&bot);
        let url = url.expect("Feishu bot should produce a permission URL");
        assert!(url.starts_with("https://open.feishu.cn/app/cli_test/auth?q="));
    }

    #[test]
    fn normalize_optional_field_trims_and_filters() {
        assert_eq!(normalize_optional_field(None), None);
        assert_eq!(normalize_optional_field(Some("")), None);
        assert_eq!(normalize_optional_field(Some("  ")), None);
        assert_eq!(normalize_optional_field(Some(" hello ")), Some("hello"));
    }

    #[test]
    fn hash_conversation_id_is_deterministic_and_16_hex() {
        let h1 = hash_conversation_id("oc_chat789");
        let h2 = hash_conversation_id("oc_chat789");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 16);
        assert!(h1.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn hash_conversation_id_different_inputs() {
        assert_ne!(hash_conversation_id("a"), hash_conversation_id("b"));
    }

    #[test]
    fn bot_to_item_maps_fields() {
        let bot = make_telegram_bot();
        let item = bot_to_item(&bot);
        assert_eq!(item.platform, "telegram");
        assert_eq!(item.label, "TG Bot");
        assert!(!item.webhook_registered);
    }

    #[test]
    fn create_channel_bot_request_allows_omitting_bot_token() {
        for platform in ["lark", "feishu"] {
            let request: CreateChannelBotRequest = serde_json::from_value(serde_json::json!({
                "platform": platform,
                "label": "Support",
                "app_id": "cli_test",
                "app_secret": "app-secret",
                "verification_token": "verification-token"
            }))
            .unwrap();
            assert!(request.bot_token.is_empty());
        }
    }

    #[test]
    fn token_platforms_still_require_bot_token() {
        let cache = std::sync::Arc::new(
            crate::services::provider_token_exchange_service::TokenExchangeCache::new(),
        );
        for (platform, expected) in [
            ("telegram", "Bot token is required"),
            ("discord", "Bot token is required"),
            ("slack", "Bot token is required"),
            ("whatsapp", "Access token is required"),
        ] {
            let request: CreateChannelBotRequest = serde_json::from_value(serde_json::json!({
                "platform": platform, "label": "Support"
            }))
            .unwrap();
            let fields = RegistrationValues(
                normalize_optional_field(Some(&request.bot_token))
                    .map(|token| ("bot_token", token))
                    .into_iter()
                    .collect(),
            );
            let error = resolve_adapter(platform, &cache)
                .unwrap()
                .registration()
                .validate(&fields, false)
                .unwrap_err();
            assert!(error.to_string().contains(expected), "{platform}: {error}");
        }
    }

    async fn telegram_get_me(server: &wiremock::MockServer, token: &str, first_name: &str) {
        use wiremock::{
            Mock, ResponseTemplate,
            matchers::{method, path},
        };
        Mock::given(method("GET"))
            .and(path(format!("/bot{token}/getMe")))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "ok": true,
                "result": {"id": 4242, "is_bot": true, "first_name": first_name, "username": "acme_support_bot"}
            })))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/bot{token}/setWebhook")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"ok": true, "result": true})),
            )
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn blank_label_is_still_required_for_other_platforms() {
        use crate::services::telegram_new_api::TelegramApi;
        use crate::test_utils::{test_app_state_no_db, test_auth_user};

        let state = test_app_state_no_db().await;
        let adapter = resolve_adapter("discord", &state.token_exchange_cache).unwrap();
        let error = create_bot_with_adapter(
            &state,
            test_auth_user(&uuid::Uuid::new_v4().to_string()),
            TelemetryContext::default(),
            serde_json::from_value(serde_json::json!({
                "platform": "discord", "bot_token": "token", "public_key": "key", "label": " ",
            }))
            .unwrap(),
            adapter.as_ref(),
            &TelegramApi {
                http: &state.http_client,
                base_url: "http://127.0.0.1:9",
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(error, AppError::ValidationError(message) if message.contains("Label")));
    }

    #[tokio::test]
    async fn telegram_profile_returns_bot_name_without_echoing_token() {
        use crate::services::channel_adapters::telegram::TelegramAdapter;
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user};

        let Some(db) = connect_test_database("channel_bot_telegram_profile").await else {
            return;
        };
        let state = test_app_state(db);
        let server = wiremock::MockServer::start().await;
        telegram_get_me(&server, "444:profile-token", " Acme Support ").await;
        let body: TelegramBotProfileRequest =
            serde_json::from_value(serde_json::json!({"bot_token": " 444:profile-token "}))
                .unwrap();
        assert!(!format!("{body:?}").contains("profile-token"));
        let Json(profile) = telegram_bot_profile_with_adapter(
            &state,
            &test_auth_user(&uuid::Uuid::new_v4().to_string()),
            &body,
            &TelegramAdapter::media_test_adapter(&server.uri()),
        )
        .await
        .unwrap();
        assert_eq!(profile.username, "acme_support_bot");
        assert_eq!(profile.display_name.as_deref(), Some("Acme Support"));
        assert_eq!(profile.label.as_deref(), Some("Acme Support"));
        assert!(
            !serde_json::to_string(&profile)
                .unwrap()
                .contains("profile-token")
        );
    }

    #[test]
    fn default_label_prefers_display_name_and_respects_byte_limit() {
        use crate::services::channel_platform::BotIdentity;
        let identity = |display_name: Option<&str>, username: &str| BotIdentity {
            platform_bot_id: "1".into(),
            platform_bot_username: username.into(),
            display_name: display_name.map(str::to_string),
        };
        assert_eq!(
            channel_bot_service::default_label(&identity(Some("Acme"), "acme_bot")).as_deref(),
            Some("Acme")
        );
        assert_eq!(
            channel_bot_service::default_label(&identity(Some("  "), "acme_bot")).as_deref(),
            Some("acme_bot")
        );
        assert_eq!(
            channel_bot_service::default_label(&identity(None, "")),
            None
        );
        let long = "\u{1F916}".repeat(40);
        let label = channel_bot_service::default_label(&identity(Some(&long), "acme_bot")).unwrap();
        assert_eq!(label.len(), 128);
        assert!(label.chars().all(|ch| ch == '\u{1F916}'));
    }

    #[test]
    fn create_channel_bot_request_debug_redacts_token() {
        let req = CreateChannelBotRequest {
            platform: "telegram".to_string(),
            bot_token: "secret123".to_string(),
            phone_number_id: None,
            waba_id: None,
            label: "Test".to_string(),
            app_id: None,
            app_secret: Some("app_secret_val".to_string()),
            verification_token: None,
            encrypt_key: None,
            public_key: None,
            target_org_id: None,
        };
        let debug = format!("{:?}", req);
        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("secret123"));
        assert!(!debug.contains("app_secret_val"));
    }

    #[tokio::test]
    async fn discord_3176_regular_registration_warns_without_failing_when_message_content_is_off() {
        use crate::services::channel_adapters::discord::DiscordAdapter;
        use crate::services::telegram_new_api::TelegramApi;
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user};
        use wiremock::{
            Mock, MockServer, ResponseTemplate,
            matchers::{header, method, path},
        };

        let Some(db) = connect_test_database("discord_3176_register_warning").await else {
            return;
        };
        let state = test_app_state(db);
        let server = MockServer::start().await;
        let adapter = DiscordAdapter::with_fixture_url(server.uri());
        let telegram = TelegramApi {
            http: &state.http_client,
            base_url: "http://127.0.0.1:9",
        };
        let public_key = "a".repeat(64);

        for (idx, flags, expect_warning) in [
            (
                "101",
                Some(serde_json::json!({"id": "101", "flags": 1 << 15})),
                true,
            ),
            (
                "102",
                Some(serde_json::json!({"id": "102", "flags": 1 << 18})),
                false,
            ),
            (
                "103",
                Some(serde_json::json!({"id": "103", "flags": 1 << 19})),
                false,
            ),
            ("104", None, false),
        ] {
            let token = format!("fixture-token-{idx}");
            let _user_mock = Mock::given(method("GET"))
                .and(path("/users/@me"))
                .and(header("authorization", format!("Bot {token}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "id": idx,
                    "username": format!("bot_{idx}"),
                    "bot": true
                })))
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let _app_mock = Mock::given(method("GET"))
                .and(path("/applications/@me"))
                .and(header("authorization", format!("Bot {token}")))
                .respond_with(match flags {
                    Some(body) => ResponseTemplate::new(200).set_body_json(body),
                    None => ResponseTemplate::new(500),
                })
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let owner = uuid::Uuid::new_v4().to_string();
            let (status, Json(created)) = create_bot_with_adapter(
                &state,
                test_auth_user(&owner),
                TelemetryContext::default(),
                serde_json::from_value(serde_json::json!({
                    "platform": "discord",
                    "bot_token": token,
                    "public_key": &public_key,
                    "label": format!("Bot {idx}"),
                }))
                .unwrap(),
                &adapter,
                &telegram,
            )
            .await
            .unwrap();
            assert_eq!(status, StatusCode::CREATED);
            let value = serde_json::to_value(&created).unwrap();
            if expect_warning {
                let warning = value["setup_warning"]
                    .as_str()
                    .expect("missing-intent registration must include setup_warning");
                assert!(
                    warning.contains("Message Content Intent")
                        && warning.contains(
                            "Discord Developer Portal > Bot > Privileged Gateway Intents"
                        ),
                    "{warning}"
                );
            } else {
                assert!(
                    value.get("setup_warning").is_none(),
                    "case {idx} should not include setup_warning: {value}"
                );
            }
        }
        state.db.drop().await.unwrap();
    }
}

#[cfg(test)]
#[test]
fn verification_response_hides_private_fingerprint() {
    use crate::models::channel_bot::{BotVerification, VerificationStatus};
    let now = bson::DateTime::now().to_chrono();
    let check = BotVerification {
        attempt_id: "attempt".into(),
        credential_fingerprint: "private-fingerprint".into(),
        status: VerificationStatus::Verified,
        message: None,
        started_at: now,
        completed_at: Some(now),
    };
    let dto = crate::handlers::channel_bots::BotVerificationResponse::from(check);
    let json = serde_json::to_string(&dto).unwrap();
    assert!(!json.contains("credential_fingerprint"));
}

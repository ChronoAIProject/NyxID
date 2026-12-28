use axum::{
    Json,
    body::Body,
    extract::{Query, State},
    http::{HeaderMap, header},
    response::Response,
};
use chrono::Utc;
use mongodb::bson::{self, doc};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::user::{
    COLLECTION_NAME as USERS, ServiceViewPreferences, ServiceViewSource, ServiceViewState,
    ServiceViewType, User,
};
use crate::mw::auth::{AuthUser, ProfileAccount};
use crate::services::{admin_user_service, personal_data_registry, role_service};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};

// --- Request / Response types ---

/// AI-services (and future) onboarding flags exposed to the frontend.
/// Timestamps are rfc3339 strings; `None` means the flow is not done.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct OnboardingStateResponse {
    pub ai_services_completed_at: Option<String>,
}

/// User-scoped config / preferences surfaced on `GET /users/me`.
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ProfileConfigResponse {
    pub analytics: AnalyticsPreferencesResponse,
    pub security: SecurityPreferencesResponse,
    pub services_view: Option<ServiceViewResponse>,
    pub service_views: Option<ServiceViewsResponse>,
    pub onboarding: OnboardingStateResponse,
}

/// Prompt acknowledgement only; event admission still reads live consent.
#[derive(Debug, Default, Serialize, utoipa::ToSchema)]
pub struct AnalyticsPreferencesResponse {
    pub prompt_seen: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SecurityPreferencesResponse {
    pub skip_mfa_for_approved_sign_ins: bool,
}

impl Default for SecurityPreferencesResponse {
    fn default() -> Self {
        crate::models::user::SecurityPreferences::default().into()
    }
}

impl From<crate::models::user::SecurityPreferences> for SecurityPreferencesResponse {
    fn from(value: crate::models::user::SecurityPreferences) -> Self {
        Self {
            skip_mfa_for_approved_sign_ins: value.skip_mfa_for_approved_sign_ins,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveSecurityPreferencesRequest {
    pub skip_mfa_for_approved_sign_ins: bool,
}

pub async fn save_security_preferences(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<SaveSecurityPreferencesRequest>,
) -> AppResult<Json<SecurityPreferencesResponse>> {
    super::login_client_context::require_first_party_human(&user)?;
    let actor = crate::services::audit_service::AuditActor {
        user_id: user.user_id.to_string(),
        ip_address: user.ip_address.clone(),
        user_agent: user.user_agent.clone(),
        api_key_id: None,
        api_key_name: None,
    };
    let policy = crate::services::approved_sign_in_policy::save(
        &state.db,
        &actor.user_id,
        body.skip_mfa_for_approved_sign_ins,
        user.derived_mfa_authority(),
        &actor,
    )
    .await?;
    Ok(Json(policy.into()))
}

/// Refund work that never reaches response EOF, including a cancelled build.
struct ExportReservationGuard {
    limiter: crate::mw::rate_limit::SharedPerKeyRateLimiter,
    reservation: Option<crate::mw::rate_limit::RateReservation>,
    shutdown: crate::services::shutdown::Runtime,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl ExportReservationGuard {
    async fn refund(&mut self) -> AppResult<()> {
        if let Some(reservation) = self.reservation.take() {
            // The tracked task owns the token even if this waiting request is cancelled.
            let limiter = self.limiter.clone();
            self.shutdown
                .spawn_cleanup(async move { limiter.refund(reservation).await })
                .await
                .map_err(|_| AppError::Internal("Export refund task failed".into()))??;
        }
        Ok(())
    }
}

impl Drop for ExportReservationGuard {
    fn drop(&mut self) {
        if let Some(reservation) = self.reservation.take() {
            let limiter = self.limiter.clone();
            self.shutdown.spawn_cleanup(async move {
                if limiter.refund(reservation).await.is_err() {
                    tracing::warn!("Account export slot refund failed");
                }
            });
        }
    }
}

const EXPORT_BODY_DEADLINE: std::time::Duration = std::time::Duration::from_secs(120);

const EXPORT_CHUNK_BYTES: usize = 64 * 1024;

/// Both the unpolled remainder and its admission guard are timer-owned. The
/// stream retains only this shared state, so expiry can free it without a poll.
struct ExportDeliveryState {
    bytes: axum::body::Bytes,
    reservation: Option<ExportReservationGuard>,
    expired: bool,
}

impl ExportDeliveryState {
    fn finish(&mut self, delivered: bool) {
        self.bytes = axum::body::Bytes::new();
        if let Some(mut guard) = self.reservation.take() {
            if delivered {
                guard.reservation.take();
            }
            drop(guard);
        }
    }
}

struct ExportDeliveryGuard {
    state: std::sync::Arc<std::sync::Mutex<ExportDeliveryState>>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    deadline: tokio::time::Instant,
}

impl Drop for ExportDeliveryGuard {
    fn drop(&mut self) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .finish(false);
        if let Some(cancel) = self.cancel.take() {
            let _ = cancel.send(());
        }
    }
}

fn export_body_with_deadline(
    bytes: axum::body::Bytes,
    guard: ExportReservationGuard,
    duration: std::time::Duration,
) -> Body {
    let deadline = tokio::time::Instant::now() + duration;
    let shutdown = guard.shutdown.clone();
    let state = std::sync::Arc::new(std::sync::Mutex::new(ExportDeliveryState {
        bytes,
        reservation: Some(guard),
        expired: false,
    }));
    let timed_state = state.clone();
    let (cancel, cancelled) = tokio::sync::oneshot::channel();
    shutdown.spawn_cleanup(async move {
        tokio::select! {
            _ = cancelled => {}
            _ = tokio::time::sleep_until(deadline) => {
                let mut state = timed_state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.reservation.is_some() {
                    state.expired = true;
                    // Drop the remaining buffer and refund only the delivery slot.
                    state.finish(false);
                }
            }
        }
    });
    let delivery = ExportDeliveryGuard {
        state,
        cancel: Some(cancel),
        deadline,
    };
    Body::from_stream(futures::stream::unfold(
        Some(delivery),
        |delivery| async move {
            let mut delivery = delivery?;
            let (chunk, complete) = {
                let mut state = delivery
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.reservation.is_none() && !state.expired {
                    return None;
                }
                if state.expired || tokio::time::Instant::now() >= delivery.deadline {
                    state.finish(false);
                    // A truncated export must abort transport, never report clean EOF.
                    return Some((
                        Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "Account export delivery deadline exceeded",
                        )),
                        None,
                    ));
                }
                if state.bytes.is_empty() {
                    state.finish(true);
                    return None;
                }
                let size = state.bytes.len().min(EXPORT_CHUNK_BYTES);
                let chunk = state.bytes.split_to(size);
                let complete = state.bytes.is_empty();
                if complete {
                    // Hyper can stop polling at Content-Length without asking
                    // for EOF. Charge when the final slice is handed off.
                    state.finish(true);
                }
                (chunk, complete)
            };
            if complete && let Some(cancel) = delivery.cancel.take() {
                let _ = cancel.send(());
            }
            Some((Ok(chunk), Some(delivery)))
        },
    ))
}

/// POST /api/v1/users/me/export
pub async fn export_me(State(state): State<AppState>, auth_user: AuthUser) -> AppResult<Response> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    let account_id = auth_user.user_id.to_string();
    let permit = state
        .account_export_semaphore
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::RateLimitedWithRetry { retry_after: 1 })?;
    // Refunded attempts still consume this separate durable hourly budget.
    let attempts = crate::mw::rate_limit::create_per_key_rate_limiter(
        state.db.clone(),
        "account_export_attempts",
        12,
        3600,
    );
    let (attempt, retry_after) = attempts.reserve(&account_id).await?;
    if attempt.is_none() {
        return Err(AppError::RateLimitedWithRetry { retry_after });
    }
    let (reservation, retry_after) = state.account_export_limiter.reserve(&account_id).await?;
    let Some(reservation) = reservation else {
        return Err(AppError::RateLimitedWithRetry { retry_after });
    };
    let admitted_at = tokio::time::Instant::now();
    let mut guard = ExportReservationGuard {
        limiter: state.account_export_limiter.clone(),
        reservation: Some(reservation),
        shutdown: state.shutdown.clone(),
        _permit: permit,
    };
    let result = export_reserved(&state, &auth_user, &account_id, admitted_at).await;
    match result {
        Ok((response, mostly_unavailable)) => {
            if mostly_unavailable {
                guard.refund().await?;
            }
            let (parts, body) = response.into_parts();
            Ok(Response::from_parts(
                parts,
                export_body_with_deadline(body, guard, EXPORT_BODY_DEADLINE),
            ))
        }
        Err(error) => {
            if error.status_code().is_server_error() {
                guard.refund().await?;
            } else {
                guard.reservation.take();
            }
            Err(error)
        }
    }
}

async fn export_reserved(
    state: &AppState,
    auth_user: &AuthUser,
    account_id: &str,
    admitted_at: tokio::time::Instant,
) -> AppResult<(Response<axum::body::Bytes>, bool)> {
    let export =
        crate::services::account_export_service::build_admitted(&state.db, account_id, admitted_at)
            .await?;
    let subsection_count: usize = export.sections.values().map(|section| section.len()).sum();
    let mostly_unavailable = export.unavailable_sections.len() * 2 > subsection_count;
    let counts: Vec<serde_json::Value> = export
        .sections
        .iter()
        .flat_map(|(name, subsections)| {
            subsections.iter().map(move |(subsection, value)| {
                serde_json::json!({"section": name, "subsection": subsection, "count": value.items.len(), "total_count": value.total_count, "total_count_exact": value.total_count_exact})
            })
        })
        .collect();
    let bytes = serde_json::to_vec(&export)
        .map_err(|_| AppError::Internal("Account export encoding failed".into()))?;
    let actor = crate::services::audit_service::AuditActor {
        user_id: account_id.to_owned(),
        ip_address: auth_user.ip_address.clone(),
        user_agent: auth_user.user_agent.clone(),
        api_key_id: None,
        api_key_name: None,
    };
    crate::services::audit_service::log_actor_event(
        state.db.clone(),
        &actor,
        "user.data_exported",
        Some(serde_json::json!({"format": crate::services::account_export_service::FORMAT, "version": crate::services::account_export_service::VERSION, "sections": counts, "truncated_sections": export.truncated_sections, "unavailable_sections": export.unavailable_sections, "byte_size": bytes.len()})),
    )
    .await
    .map_err(|_| AppError::Internal("Account export audit append failed".into()))?;
    let filename = format!(
        "nyxid-account-export-{}.json",
        Utc::now().format("%Y-%m-%d")
    );
    Response::builder()
        .status(axum::http::StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, bytes.len())
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        )
        .header(header::CACHE_CONTROL, "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .body(axum::body::Bytes::from(bytes))
        .map(|response| (response, mostly_unavailable))
        .map_err(|_| AppError::Internal("Account export response failed".into()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveServiceViewRequest {
    #[serde(
        default,
        alias = "organization_id",
        deserialize_with = "crate::models::user::deserialize_service_view_ids"
    )]
    pub organization_ids: Vec<String>,
    #[serde(
        default,
        alias = "service_group_id",
        deserialize_with = "crate::models::user::deserialize_service_view_ids"
    )]
    pub service_group_ids: Vec<String>,
    pub search: String,
    pub source: ServiceViewSource,
    pub state: ServiceViewState,
    pub service_type: ServiceViewType,
    pub show_auto_connected: bool,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ServiceViewResponse {
    pub organization_ids: Vec<String>,
    pub service_group_ids: Vec<String>,
    pub search: String,
    pub source: ServiceViewSource,
    pub state: ServiceViewState,
    pub service_type: ServiceViewType,
    pub show_auto_connected: bool,
}

impl From<ServiceViewPreferences> for ServiceViewResponse {
    fn from(value: ServiceViewPreferences) -> Self {
        Self {
            organization_ids: value.organization_ids,
            service_group_ids: value.service_group_ids,
            search: value.search,
            source: value.source,
            state: value.state,
            service_type: value.service_type,
            show_auto_connected: value.show_auto_connected,
        }
    }
}

/// PUT /api/v1/users/me/preferences/services
pub async fn save_services_view(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<SaveServiceViewRequest>,
) -> AppResult<Json<ServiceViewResponse>> {
    let preferences = body.into();
    let saved = crate::services::user_preferences_service::save_services_view(
        &state.db,
        &auth_user.user_id.to_string(),
        preferences,
    )
    .await?;
    Ok(Json(saved.into()))
}

impl From<SaveServiceViewRequest> for ServiceViewPreferences {
    fn from(body: SaveServiceViewRequest) -> Self {
        Self {
            organization_ids: body.organization_ids,
            service_group_ids: body.service_group_ids,
            search: body.search,
            source: body.source,
            state: body.state,
            service_type: body.service_type,
            show_auto_connected: body.show_auto_connected,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedServiceViewRequest {
    pub id: String,
    pub name: String,
    pub filters: SaveServiceViewRequest,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveServiceViewsRequest {
    pub views: Vec<SavedServiceViewRequest>,
    pub default_id: Option<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct SavedServiceViewResponse {
    pub id: String,
    pub name: String,
    pub filters: ServiceViewResponse,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ServiceViewsResponse {
    pub views: Vec<SavedServiceViewResponse>,
    pub default_id: Option<String>,
}

impl From<crate::models::user::ServiceViewsPreferences> for ServiceViewsResponse {
    fn from(value: crate::models::user::ServiceViewsPreferences) -> Self {
        Self {
            default_id: value.default_id,
            views: value
                .views
                .into_iter()
                .map(|view| SavedServiceViewResponse {
                    id: view.id,
                    name: view.name,
                    filters: view.filters.into(),
                })
                .collect(),
        }
    }
}

pub async fn save_service_views(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<SaveServiceViewsRequest>,
) -> AppResult<Json<ServiceViewsResponse>> {
    let preferences = crate::models::user::ServiceViewsPreferences {
        default_id: body.default_id,
        views: body
            .views
            .into_iter()
            .map(|view| crate::models::user::SavedServiceView {
                id: view.id,
                name: view.name,
                filters: view.filters.into(),
            })
            .collect(),
    };
    Ok(Json(
        crate::services::user_preferences_service::save_service_views(
            &state.db,
            &auth_user.user_id.to_string(),
            preferences,
        )
        .await?
        .into(),
    ))
}

// --- Quick access (the Duo's rail, synced to the account) ---

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuickAccessItemRequest {
    /// `destination`, `agent` or `crew` (`group` is accepted for crews).
    pub kind: String,
    /// A destination's name, an agent's UUID or a crew's `nyxg-` id.
    pub id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveQuickAccessRequest {
    pub items: Vec<QuickAccessItemRequest>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct QuickAccessItemResponse {
    pub kind: &'static str,
    pub id: String,
}

#[derive(Debug, Serialize)]
pub struct QuickAccessResponse {
    pub items: Vec<QuickAccessItemResponse>,
    /// False while the person still has the default list.
    pub customized: bool,
    /// Unknown stored entries were omitted; replacement needs a newer client/server.
    pub has_unsupported_entries: bool,
}

impl From<crate::models::user::QuickAccessItem> for QuickAccessItemResponse {
    fn from(item: crate::models::user::QuickAccessItem) -> Self {
        use crate::models::user::QuickAccessItem;
        match item {
            QuickAccessItem::Destination { id } => Self {
                kind: "destination",
                id: id.as_str().to_string(),
            },
            QuickAccessItem::Agent { id } => Self { kind: "agent", id },
            QuickAccessItem::Crew { id } => Self { kind: "crew", id },
        }
    }
}

fn quick_access_response(
    saved: Option<crate::models::user::QuickAccessPreferences>,
) -> QuickAccessResponse {
    let customized = saved.is_some();
    let items = saved.map_or_else(
        crate::services::user_preferences_service::default_quick_access,
        |preferences| preferences.items,
    );
    QuickAccessResponse {
        items: items.into_iter().map(Into::into).collect(),
        customized,
        has_unsupported_entries: false,
    }
}

/// GET /api/v1/users/me/quick-access
pub async fn get_quick_access(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<QuickAccessResponse>> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    let (saved, has_unsupported_entries) =
        crate::services::user_preferences_service::read_quick_access_with_compatibility(
            &state.db,
            &auth_user.user_id.to_string(),
        )
        .await?;
    let mut response = quick_access_response(saved);
    response.has_unsupported_entries = has_unsupported_entries;
    Ok(Json(response))
}

/// PUT /api/v1/users/me/quick-access
pub async fn save_quick_access(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<SaveQuickAccessRequest>,
) -> AppResult<Json<QuickAccessResponse>> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    let entries: Vec<_> = body
        .items
        .iter()
        .map(
            |item| crate::services::user_preferences_service::QuickAccessEntry {
                kind: &item.kind,
                id: &item.id,
            },
        )
        .collect();
    let items = crate::services::user_preferences_service::parse_quick_access(&entries)?;
    let saved = crate::services::user_preferences_service::save_quick_access(
        &state.db,
        &auth_user.user_id.to_string(),
        items,
    )
    .await?;
    Ok(Json(quick_access_response(Some(saved))))
}

/// DELETE /api/v1/users/me/quick-access: back to the default list.
pub async fn reset_quick_access(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<QuickAccessResponse>> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    crate::services::user_preferences_service::reset_quick_access(
        &state.db,
        &auth_user.user_id.to_string(),
    )
    .await?;
    Ok(Json(quick_access_response(None)))
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct UserCapabilitiesResponse {
    pub billing_available: bool,
    /// Whether the caller may issue and revoke one-off credit grants
    /// (Admin, or Operator with the Credits Manager role).
    pub manage_credit_grants: bool,
    /// Whether the caller may create providers and catalog services
    /// (Admin, or Operator with the Catalog Manager role).
    pub manage_catalog: bool,
    pub manage_tools: bool,
    /// Whether the caller may read platform-wide admin usage (Admin,
    /// Operator, or a role carrying `nyxid:admin:usage:read`).
    pub read_admin_usage: bool,
    pub read_feature_flags: bool,
    pub create_feature_flags: bool,
    pub manage_all_feature_flags: bool,
    /// Feature-flag keys enabled for this user on personal (non-org)
    /// surfaces, resolved server-side with specificity precedence:
    /// default -> global -> matching org -> user. Org-scoped pages
    /// still use `OrgResponse.enabled_features` for that org's own context.
    pub enabled_features: Vec<String>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct UserProfileResponse {
    /// Authoritative subject type for downstream organization ownership.
    pub user_type: crate::models::user::UserType,
    pub id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub email_verified: bool,
    pub mfa_enabled: bool,
    pub is_admin: bool,
    pub is_operator: bool,
    /// Resolved platform role: `"admin"`, `"operator"`, or `"user"`.
    pub role: String,
    pub is_active: bool,
    pub social_provider: Option<String>,
    pub has_password: bool,
    pub created_at: String,
    pub updated_at: String,
    pub last_login_at: Option<String>,
    pub profile_config: ProfileConfigResponse,
    pub capabilities: UserCapabilitiesResponse,
}

/// Secret-free, free-text-free account state for assistant postconditions.
///
/// The full profile response contains user-controlled display text and is not
/// safe for recursive evidence scanning. This projection is derived from that
/// response and deliberately exposes only primitive state.
#[derive(Debug, Serialize)]
pub struct AccountAuthorizationEvidenceResponse {
    pub id: String,
    pub is_active: bool,
    pub mfa_enabled: bool,
    pub display_name_length: Option<usize>,
    pub avatar_url_length: Option<usize>,
    pub updated_at: String,
}

fn javascript_string_length(value: &str) -> usize {
    value.encode_utf16().count()
}

impl AccountAuthorizationEvidenceResponse {
    fn from_profile_response(profile: &UserProfileResponse) -> Self {
        Self {
            id: profile.id.clone(),
            is_active: profile.is_active,
            mfa_enabled: profile.mfa_enabled,
            display_name_length: profile
                .display_name
                .as_deref()
                .map(javascript_string_length),
            avatar_url_length: profile.avatar_url.as_deref().map(javascript_string_length),
            updated_at: profile.updated_at.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateProfileRequest {
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UpdateProfileResponse {
    pub id: String,
    pub email: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub message: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct DeleteAccountResponse {
    pub job_id: String,
    pub status: crate::models::personal_erasure::ErasureStatus,
    pub accepted_at: String,
    pub completed_at: Option<String>,
    pub domains: Vec<ErasureDomainResponse>,
    /// Registry policy for retained collections, independent of this job's progress.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retained: Option<Vec<ErasureRetainedCollectionResponse>>,
    pub effects: Vec<super::admin::ErasureEffectResponse>,
    pub next_effect_after: Option<String>,
}
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ErasureRetainedCollectionResponse {
    pub collection: &'static str,
    pub reason: &'static str,
}
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ErasureDomainResponse {
    pub retry_generation: i64,
    pub domain: String,
    pub status: crate::models::personal_erasure::DomainStatus,
    pub reason: Option<String>,
    pub completed_at: Option<String>,
}
#[derive(Default, Deserialize)]
pub struct ErasureResponseQuery {
    #[serde(default)]
    pub include_retained: bool,
}

impl DeleteAccountResponse {
    pub(crate) async fn from_job(
        db: &mongodb::Database,
        job: crate::models::personal_erasure::PersonalErasureJob,
        include_retained: bool,
    ) -> AppResult<Self> {
        let effects =
            crate::services::personal_erasure_service::issuance::outcomes(db, &job.user_id, None)
                .await?;
        let next_effect_after = (effects.len() == 64).then(|| effects.last().unwrap().id.clone());
        let retained = include_retained.then(|| {
            personal_data_registry::entries()
                .iter()
                .filter_map(|entry| match entry.erasure {
                    personal_data_registry::Erasure::Retained(category) => {
                        Some(ErasureRetainedCollectionResponse {
                            collection: entry.collection,
                            reason: category.disclosure_phrase(),
                        })
                    }
                    _ => None,
                })
                .collect()
        });
        Ok(Self {
            effects: effects
                .into_iter()
                .map(super::admin::ErasureEffectResponse::from)
                .collect(),
            next_effect_after,
            retained,
            job_id: job.id,
            status: job.status,
            accepted_at: job.accepted_at.to_rfc3339(),
            completed_at: job.completed_at.map(|v| v.to_rfc3339()),
            domains: job
                .domains
                .into_iter()
                .map(|d| ErasureDomainResponse {
                    retry_generation: d.retry_generation,
                    domain: d.domain,
                    status: d.status,
                    reason: d.reason,
                    completed_at: d.completed_at.map(|v| v.to_rfc3339()),
                })
                .collect(),
        })
    }
}

/// Apply the same deployment constraints to a profile and its admin preview.
pub(super) fn retain_available_features(state: &AppState, enabled_features: &mut Vec<String>) {
    if state.workspaces.is_none() {
        enabled_features
            .retain(|key| key != crate::services::feature_flag_service::WORKSPACES_FLAG_KEY);
    }
}

// --- Handlers ---

/// GET /api/v1/users/me
///
/// Returns the profile of the currently authenticated user.
pub async fn get_me(
    State(state): State<AppState>,
    ProfileAccount(user_model): ProfileAccount,
) -> AppResult<Json<UserProfileResponse>> {
    let user_id = &user_model.id;
    use crate::models::role::{
        ADMIN_USAGE_READ_PERMISSION, CATALOG_SERVICES_WRITE_PERMISSION,
        CREDIT_GRANTS_WRITE_PERMISSION, TOOLS_WRITE_PERMISSION,
    };
    let roles = async {
        let role = role_service::profile_role(&state.db, &user_model).await?;
        let permissions = role_service::profile_permissions(&state.db, &user_model, role).await?;
        Ok((role, permissions))
    };
    let ((platform_role, permissions), mut enabled_features) = tokio::try_join!(
        roles,
        crate::services::feature_flag_service::resolve_personal_features(&state.db, user_id)
    )?;
    retain_available_features(&state, &mut enabled_features);
    let role = platform_role.as_str().to_owned();
    let (is_admin, is_operator) = platform_role.legacy_flags();
    let operator_holds =
        |permission| role_service::operator_has_permission(platform_role, &permissions, permission);
    let manage_credit_grants = operator_holds(CREDIT_GRANTS_WRITE_PERMISSION);
    let manage_tools = operator_holds(TOOLS_WRITE_PERMISSION);
    let manage_catalog = operator_holds(CATALOG_SERVICES_WRITE_PERMISSION);
    let read_admin_usage = platform_role.has_admin_read()
        || permissions.iter().any(|p| p == ADMIN_USAGE_READ_PERMISSION);
    let feature_flags = role_service::feature_flags_for_permissions(platform_role, &permissions);
    Ok(Json(UserProfileResponse {
        user_type: user_model.user_type,
        id: user_model.id,
        email: user_model.email,
        display_name: user_model.display_name,
        avatar_url: user_model.avatar_url,
        email_verified: user_model.email_verified,
        mfa_enabled: user_model.mfa_enabled,
        is_admin,
        is_operator,
        role,
        is_active: user_model.is_active,
        has_password: user_model.password_hash.is_some(),
        social_provider: user_model.social_provider,
        created_at: user_model.created_at.to_rfc3339(),
        updated_at: user_model.updated_at.to_rfc3339(),
        last_login_at: user_model.last_login_at.map(|t| t.to_rfc3339()),
        profile_config: ProfileConfigResponse {
            analytics: AnalyticsPreferencesResponse {
                prompt_seen: crate::services::analytics_consent_service::prompt_seen(
                    &user_model.profile_config.analytics,
                ),
            },
            security: user_model.profile_config.security.into(),
            services_view: user_model.profile_config.services_view.map(Into::into),
            service_views: user_model.profile_config.service_views.map(Into::into),
            onboarding: OnboardingStateResponse {
                ai_services_completed_at: user_model
                    .profile_config
                    .onboarding
                    .ai_services_completed_at
                    .map(|t| t.to_rfc3339()),
            },
        },
        capabilities: UserCapabilitiesResponse {
            billing_available: state.billing.billing_enabled()
                && state.billing.lago_configured()
                && enabled_features
                    .iter()
                    .any(|key| key == crate::services::feature_flag_service::BILLING_FLAG_KEY),
            manage_credit_grants,
            manage_catalog,
            manage_tools,
            read_admin_usage,
            read_feature_flags: feature_flags.read_all || feature_flags.manage_own,
            create_feature_flags: feature_flags.manage_own,
            manage_all_feature_flags: feature_flags.manage_all,
            enabled_features,
        },
    }))
}

/// GET /api/v1/users/me/authorization
///
/// Authoritative account postcondition projection. This must be mounted next
/// to `GET /users/me` in both the normal and delegated `account:read` route
/// inventories; it must never be served from the assistant-effect nest.
pub async fn get_account_authorization(
    State(state): State<AppState>,
    account: ProfileAccount,
) -> AppResult<Json<AccountAuthorizationEvidenceResponse>> {
    let Json(profile) = get_me(State(state), account).await?;
    Ok(Json(
        AccountAuthorizationEvidenceResponse::from_profile_response(&profile),
    ))
}

#[derive(Debug, Deserialize)]
pub struct CompleteOnboardingRequest {
    /// Onboarding flow identifier. Currently only `"ai_services"`.
    pub key: String,
}

/// POST /api/v1/users/me/onboarding/complete
///
/// Marks a first-run onboarding flow as completed (or skipped) for the
/// caller, so the post-login wizard redirect stops firing. Idempotent:
/// re-stamping an already-completed flow just refreshes the timestamp.
pub async fn complete_onboarding(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(req): Json<CompleteOnboardingRequest>,
) -> AppResult<Json<OnboardingStateResponse>> {
    let user_id = auth_user.user_id.to_string();

    let field = match req.key.as_str() {
        "ai_services" => "profile_config.onboarding.ai_services_completed_at",
        other => {
            return Err(AppError::BadRequest(format!(
                "Unknown onboarding key: {other}"
            )));
        }
    };

    let now = Utc::now();
    // Build the `$set` doc explicitly: `field` is a dynamic dotted path, not
    // a literal, so insert it rather than relying on `doc!` key parsing.
    let mut set_doc = bson::Document::new();
    set_doc.insert(field, bson::DateTime::from_chrono(now));
    let result = state
        .db
        .collection::<User>(USERS)
        .update_one(doc! { "_id": &user_id }, doc! { "$set": set_doc })
        .await?;

    if result.matched_count == 0 {
        return Err(AppError::NotFound("User not found".to_string()));
    }

    Ok(Json(OnboardingStateResponse {
        ai_services_completed_at: Some(now.to_rfc3339()),
    }))
}

/// PUT /api/v1/users/me
///
/// Update the profile of the currently authenticated user.
pub async fn update_me(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<UpdateProfileRequest>,
) -> AppResult<Json<UpdateProfileResponse>> {
    let user_id = auth_user.user_id.to_string();

    // Verify user exists
    let _existing = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": &user_id })
        .await?
        .ok_or_else(|| AppError::NotFound("User not found".to_string()))?;

    let mut set_doc = doc! {};

    crate::services::auth_service::set_display_name(&mut set_doc, body.display_name.as_deref())?;

    if let Some(ref url) = body.avatar_url {
        if url.len() > 2048 {
            return Err(AppError::ValidationError(
                "Avatar URL must be 2048 characters or less".to_string(),
            ));
        }
        // Validate URL scheme to prevent javascript: and data: URI injection
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(AppError::ValidationError(
                "Avatar URL must use https:// or http:// scheme".to_string(),
            ));
        }
        set_doc.insert("avatar_url", url);
    }

    let now = chrono::Utc::now();
    set_doc.insert("updated_at", bson::DateTime::from_chrono(now));

    state
        .db
        .collection::<User>(USERS)
        .update_one(doc! { "_id": &user_id }, doc! { "$set": set_doc })
        .await?;

    // Re-fetch the updated user
    let updated = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": &user_id })
        .await?
        .ok_or_else(|| AppError::Internal("User disappeared after update".to_string()))?;

    Ok(Json(UpdateProfileResponse {
        id: updated.id,
        email: updated.email,
        display_name: updated.display_name,
        avatar_url: updated.avatar_url,
        message: "Profile updated successfully".to_string(),
    }))
}

/// DELETE /api/v1/users/me
///
/// Permanently delete the currently authenticated user and related credentials/sessions.
pub async fn delete_me(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    headers: HeaderMap,
    Query(query): Query<ErasureResponseQuery>,
    body: axum::body::Body,
) -> AppResult<Json<DeleteAccountResponse>> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    let deletion_policy = headers
        .get(admin_user_service::ACCOUNT_DELETION_POLICY_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    admin_user_service::validate_account_deletion_policy(deletion_policy)?;
    let user_id = auth_user.user_id.to_string();
    super::assistant_nyxagent::survivor::cancel_before_revocation(
        &state,
        &user_id,
        mongodb::bson::doc! {"user_id":&user_id},
    )
    .await;

    use crate::services::assistant_workspaces::Person;
    let job = Box::pin(
        crate::services::personal_erasure_service::accept_with_workspaces(
            &state.db,
            &user_id,
            &user_id,
            Some(deletion_policy),
            Person::authenticated(&auth_user)
                .ok()
                .map(|person| (&state, person)),
            super::assistant_workspaces::deletion_plan(&state, body, false).await,
        ),
    )
    .await?;
    // Acceptance closes authority immediately. Remote/local work continues
    // durably; analytics must not describe this transition as completed.
    let _ = tele;
    Ok(Json(
        DeleteAccountResponse::from_job(&state.db, job, query.include_retained).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn profile(
        state: State<AppState>,
        auth: AuthUser,
    ) -> AppResult<Json<UserProfileResponse>> {
        let account = ProfileAccount::load(&state, &auth).await?;
        get_me(state, account).await
    }

    use crate::models::user::UserType;
    use crate::services::role_service;
    use crate::test_utils::{connect_test_database, test_app_state, test_auth_user, test_user};
    use uuid::Uuid;

    #[tokio::test]
    async fn profile_reports_stored_password_independently_of_social_provider() {
        let db = connect_test_database("profile_password").await.unwrap();
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        for (has_password, provider) in [
            (false, None),
            (false, Some("google")),
            (true, None),
            (true, Some("google")),
        ] {
            let user_id = Uuid::new_v4().to_string();
            let mut user = test_user(&user_id, UserType::Person);
            user.password_hash = has_password.then(|| "$argon2id$test-hash".to_string());
            user.social_provider = provider.map(str::to_owned);
            db.collection::<User>(USERS)
                .insert_one(&user)
                .await
                .unwrap();

            let Json(profile) = profile(State(state.clone()), test_auth_user(&user_id))
                .await
                .unwrap();
            let json = serde_json::to_value(profile).unwrap();
            assert_eq!(json["has_password"], has_password);
            assert!(json.get("password_hash").is_none());
        }
        db.drop().await.unwrap();
    }

    fn service_view_request() -> SaveServiceViewRequest {
        SaveServiceViewRequest {
            organization_ids: vec!["org-selection".into(), "org-second".into()],
            service_group_ids: vec!["catalog:service-selection".into(), "catalog:second".into()],
            search: "team".into(),
            source: ServiceViewSource::Org,
            state: ServiceViewState::Enabled,
            service_type: ServiceViewType::Http,
            show_auto_connected: false,
        }
    }

    #[tokio::test]
    async fn named_service_views_round_trip_and_clear_deleted_default() {
        let db = connect_test_database("named_service_views").await.unwrap();
        let user_id = Uuid::new_v4().to_string();
        let other_id = Uuid::new_v4().to_string();
        let mut user = test_user(&user_id, UserType::Person);
        user.profile_config.onboarding.ai_services_completed_at =
            Some(bson::DateTime::now().to_chrono());
        db.collection::<User>(USERS)
            .insert_many([user.clone(), test_user(&other_id, UserType::Person)])
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let response = save_service_views(
            State(state.clone()),
            test_auth_user(&user_id),
            Json(SaveServiceViewsRequest {
                views: vec![
                    SavedServiceViewRequest {
                        id: "first".into(),
                        name: " First ".into(),
                        filters: service_view_request(),
                    },
                    SavedServiceViewRequest {
                        id: "second".into(),
                        name: "Second".into(),
                        filters: service_view_request(),
                    },
                ],
                default_id: Some("second".into()),
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(response.views.len(), 2);
        assert_eq!(response.views[0].name, "First");
        let persisted = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &user_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            persisted
                .profile_config
                .service_views
                .unwrap()
                .default_id
                .as_deref(),
            Some("second")
        );
        assert_eq!(
            persisted.profile_config.services_view.unwrap().search,
            "team"
        );
        assert_eq!(
            persisted.profile_config.onboarding,
            user.profile_config.onboarding
        );
        let other = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &other_id })
            .await
            .unwrap()
            .unwrap();
        assert!(other.profile_config.service_views.is_none());
        let mut legacy_update = service_view_request();
        legacy_update.search = "$literal search".into();
        let legacy_response = save_services_view(
            State(state.clone()),
            test_auth_user(&user_id),
            Json(legacy_update),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(legacy_response.search, "$literal search");
        let updated = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &user_id })
            .await
            .unwrap()
            .unwrap();
        let views = updated.profile_config.service_views.unwrap().views;
        assert_eq!(views[0].filters.search, "team");
        assert_eq!(views[1].filters.search, "$literal search");
        assert_eq!(
            updated.profile_config.services_view.unwrap().search,
            "$literal search"
        );
        let deleted = save_service_views(
            State(state),
            test_auth_user(&user_id),
            Json(SaveServiceViewsRequest {
                views: vec![SavedServiceViewRequest {
                    id: "first".into(),
                    name: "First".into(),
                    filters: service_view_request(),
                }],
                default_id: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert!(deleted.default_id.is_none());
        assert_eq!(deleted.views.len(), 1);
        let persisted = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &user_id })
            .await
            .unwrap()
            .unwrap();
        assert!(persisted.profile_config.services_view.is_none());
        assert_eq!(
            persisted.profile_config.service_views.unwrap().views.len(),
            1
        );
    }

    #[tokio::test]
    async fn services_view_round_trips_without_overwriting_other_settings_or_users() {
        let db = connect_test_database("services_view_round_trip")
            .await
            .unwrap();
        let user_id = Uuid::new_v4().to_string();
        let other_id = Uuid::new_v4().to_string();
        let mut user = test_user(&user_id, UserType::Person);
        user.profile_config.onboarding.ai_services_completed_at =
            chrono::DateTime::from_timestamp_millis(Utc::now().timestamp_millis());
        user.profile_config
            .release_integrity
            .remote_credential_integrity_verification_opt_out = true;
        db.collection::<User>(USERS)
            .insert_many([user.clone(), test_user(&other_id, UserType::Person)])
            .await
            .unwrap();
        db.collection::<User>(USERS)
            .update_one(
                doc! { "_id": &user_id },
                doc! { "$set": { "profile_config.future_setting": "preserve" } },
            )
            .await
            .unwrap();
        role_service::seed_system_roles(&db).await.unwrap();
        let state = test_app_state(db.clone());
        let before = profile(State(state.clone()), test_auth_user(&user_id))
            .await
            .unwrap()
            .0;
        assert!(before.profile_config.services_view.is_none());
        let saved = save_services_view(
            State(state.clone()),
            test_auth_user(&user_id),
            Json(service_view_request()),
        )
        .await
        .unwrap()
        .0;
        let loaded = profile(State(state.clone()), test_auth_user(&user_id))
            .await
            .unwrap()
            .0;
        assert_eq!(
            serde_json::to_value(&saved).unwrap(),
            serde_json::to_value(loaded.profile_config.services_view.unwrap()).unwrap()
        );
        let persisted = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &user_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            persisted.profile_config.onboarding,
            user.profile_config.onboarding
        );
        assert_eq!(
            persisted.profile_config.release_integrity,
            user.profile_config.release_integrity
        );
        let raw = db
            .collection::<bson::Document>(USERS)
            .find_one(doc! { "_id": &user_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            raw.get_document("profile_config")
                .unwrap()
                .get_str("future_setting")
                .unwrap(),
            "preserve"
        );
        let other = profile(State(state.clone()), test_auth_user(&other_id))
            .await
            .unwrap()
            .0;
        assert!(other.profile_config.services_view.is_none());

        let mut clear = service_view_request();
        clear.search.clear();
        clear.organization_ids.clear();
        clear.service_group_ids.clear();
        clear.source = ServiceViewSource::All;
        clear.state = ServiceViewState::All;
        clear.service_type = ServiceViewType::All;
        clear.show_auto_connected = true;
        let _ = save_services_view(State(state.clone()), test_auth_user(&user_id), Json(clear))
            .await
            .unwrap();
        let reset = profile(State(state), test_auth_user(&user_id))
            .await
            .unwrap()
            .0;
        assert_eq!(
            reset.profile_config.services_view.unwrap().source,
            ServiceViewSource::All
        );
    }

    #[tokio::test]
    async fn services_view_validates_and_supports_legacy_profiles() {
        let db = connect_test_database("services_view_legacy").await.unwrap();
        let user_id = Uuid::new_v4().to_string();
        let mut raw = bson::to_document(&test_user(&user_id, UserType::Person)).unwrap();
        raw.remove("profile_config");
        db.collection::<bson::Document>(USERS)
            .insert_one(raw)
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let mut invalid = service_view_request();
        invalid.search = "x".repeat(201);
        assert!(matches!(
            save_services_view(
                State(state.clone()),
                test_auth_user(&user_id),
                Json(invalid)
            )
            .await,
            Err(AppError::ValidationError(_))
        ));
        for (organizations, services) in [
            (vec!["org".to_string(); 101], vec![]),
            (vec![], vec![" ".to_string()]),
            (vec![], vec!["x".repeat(129)]),
        ] {
            let mut invalid = service_view_request();
            invalid.organization_ids = organizations;
            invalid.service_group_ids = services;
            assert!(matches!(
                save_services_view(
                    State(state.clone()),
                    test_auth_user(&user_id),
                    Json(invalid)
                )
                .await,
                Err(AppError::ValidationError(_))
            ));
        }
        let unchanged = db
            .collection::<bson::Document>(USERS)
            .find_one(doc! { "_id": &user_id })
            .await
            .unwrap()
            .unwrap();
        assert!(!unchanged.contains_key("profile_config"));
        let _ = save_services_view(
            State(state.clone()),
            test_auth_user(&user_id),
            Json(service_view_request()),
        )
        .await
        .unwrap();
        let loaded = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &user_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(loaded.profile_config.services_view.unwrap().search, "team");
        assert!(matches!(
            save_services_view(
                State(state),
                test_auth_user(&Uuid::new_v4().to_string()),
                Json(service_view_request())
            )
            .await,
            Err(AppError::NotFound(_))
        ));
    }

    #[test]
    fn services_view_reads_legacy_selections_and_writes_arrays() {
        let legacy = serde_json::json!({ "search": "", "organization_id": "org-1", "service_group_id": null,
            "source": "all", "state": "all", "service_type": "all", "show_auto_connected": true });
        let persisted: ServiceViewPreferences = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(persisted.organization_ids, vec!["org-1"]);
        assert!(persisted.service_group_ids.is_empty());
        let request: SaveServiceViewRequest = serde_json::from_value(legacy).unwrap();
        assert_eq!(request.organization_ids, vec!["org-1"]);
        let response = serde_json::to_value(ServiceViewResponse::from(persisted)).unwrap();
        assert_eq!(response["organization_ids"], serde_json::json!(["org-1"]));
        assert_eq!(response["service_group_ids"], serde_json::json!([]));
        assert!(response.get("organization_id").is_none());
    }

    #[test]
    fn services_view_rejects_unknown_filter_values_and_owner_injection() {
        let body = serde_json::json!({ "search": "", "source": "all", "state": "all",
            "service_type": "all", "show_auto_connected": true });
        for (field, value) in [
            ("source", "admin"),
            ("state", "healthy"),
            ("service_type", "ftp"),
            ("user_id", "someone-else"),
        ] {
            let mut invalid = body.clone();
            invalid[field] = value.into();
            assert!(serde_json::from_value::<SaveServiceViewRequest>(invalid).is_err());
        }
        assert!(serde_json::from_value::<SaveServiceViewRequest>(body).is_ok());
    }

    #[tokio::test]
    async fn get_me_derives_platform_role_fields_from_rbac_membership() {
        let Some(db) = connect_test_database("users_me_platform_role").await else {
            eprintln!("skipping users/me role test: no local MongoDB available");
            return;
        };
        role_service::seed_system_roles(&db)
            .await
            .expect("seed platform roles");
        let platform_role_ids = role_service::get_platform_role_ids(&db)
            .await
            .expect("platform role ids");

        let user_id = Uuid::new_v4().to_string();
        let mut user = test_user(&user_id, UserType::Person);
        user.role_ids.push(platform_role_ids.operator);
        db.collection::<User>(USERS)
            .insert_one(&user)
            .await
            .expect("insert user");
        let state = test_app_state(db);

        let response = profile(State(state), test_auth_user(&user_id))
            .await
            .expect("get profile");

        assert_eq!(response.0.role, "operator");
        assert!(!response.0.is_admin);
        assert!(response.0.is_operator);
    }

    #[tokio::test]
    async fn get_me_marks_billing_unavailable_without_lago() {
        let Some(db) = connect_test_database("users_me_billing_unavailable").await else {
            eprintln!("skipping users/me billing capability test: no local MongoDB available");
            return;
        };

        let user_id = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .expect("insert user");
        role_service::seed_system_roles(&db)
            .await
            .expect("seed platform roles");

        let response = profile(State(test_app_state(db)), test_auth_user(&user_id))
            .await
            .expect("get profile");

        assert!(!response.0.capabilities.billing_available);
    }

    #[tokio::test]
    async fn get_me_billing_follows_org_and_user_precedence() {
        use crate::handlers::billing::ensure_billing_rollout;
        use crate::models::org_membership::{
            COLLECTION_NAME as MEMBERSHIPS, OrgMembership, OrgRole,
        };
        use crate::services::feature_flag_service::{self as flags, BILLING_FLAG_KEY, FlagTarget};
        use crate::test_utils::{test_app_config, test_app_state_with_config, test_membership};

        let db = connect_test_database("users_me_billing_precedence")
            .await
            .unwrap();
        role_service::seed_system_roles(&db).await.unwrap();
        let user_id = Uuid::new_v4().to_string();
        let org_id = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&user_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .unwrap();
        let membership = test_membership(&org_id, &user_id, OrgRole::Member, None);
        db.collection::<OrgMembership>(MEMBERSHIPS)
            .insert_one(&membership)
            .await
            .unwrap();
        let lago = wiremock::MockServer::start().await;
        let mut config = test_app_config();
        config.billing_enabled = true;
        config.lago_api_url = Some(lago.uri());
        config.lago_api_key = Some("test-key".to_string());
        let state = test_app_state_with_config(db.clone(), config);
        flags::set_platform_override(&db, BILLING_FLAG_KEY, &FlagTarget::Global, true, &user_id)
            .await
            .unwrap();

        for (case, org_value, user_value, active_member, expected) in [
            (
                "org disable beats global enable",
                Some(false),
                None,
                true,
                false,
            ),
            (
                "user enable beats org disable",
                Some(false),
                Some(true),
                true,
                true,
            ),
            (
                "cleared user inherits org disable",
                Some(false),
                None,
                true,
                false,
            ),
            ("cleared org inherits global enable", None, None, true, true),
            (
                "user disable beats org enable",
                Some(true),
                Some(false),
                true,
                false,
            ),
            (
                "revoked membership ignores org disable",
                Some(false),
                None,
                false,
                true,
            ),
        ] {
            if let Some(value) = org_value {
                flags::set_platform_org_override(&db, &org_id, BILLING_FLAG_KEY, value, &user_id)
                    .await
                    .unwrap();
            } else {
                flags::clear_platform_org_override(&db, &org_id, BILLING_FLAG_KEY)
                    .await
                    .unwrap();
            }
            let user_target = FlagTarget::User(user_id.clone());
            if let Some(value) = user_value {
                flags::set_platform_override(&db, BILLING_FLAG_KEY, &user_target, value, &user_id)
                    .await
                    .unwrap();
            } else {
                flags::clear_platform_override(&db, BILLING_FLAG_KEY, &user_target)
                    .await
                    .unwrap();
            }
            let revoked_at = if active_member {
                bson::Bson::Null
            } else {
                bson::Bson::DateTime(bson::DateTime::now())
            };
            db.collection::<OrgMembership>(MEMBERSHIPS)
                .update_one(
                    doc! { "_id": &membership.id },
                    doc! { "$set": { "revoked_at": revoked_at } },
                )
                .await
                .unwrap();

            let response = profile(State(state.clone()), test_auth_user(&user_id))
                .await
                .unwrap()
                .0;
            assert_eq!(response.capabilities.billing_available, expected, "{case}");
            assert_eq!(
                response
                    .capabilities
                    .enabled_features
                    .iter()
                    .any(|key| key == BILLING_FLAG_KEY),
                expected,
                "{case}"
            );
            let gate = ensure_billing_rollout(&state, &user_id, &user_id).await;
            if expected {
                gate.expect(case);
            } else {
                assert!(matches!(gate, Err(AppError::Forbidden(_))), "{case}");
            }
            if active_member {
                assert_eq!(
                    flags::billing_rollout_enabled(&db, &org_id, &user_id)
                        .await
                        .unwrap(),
                    expected,
                    "{case}"
                );
            }
        }
        db.drop().await.unwrap();
    }

    // --- Serialization tests: UserProfileResponse ---

    #[test]
    fn user_profile_response_serialization_full() {
        let resp = UserProfileResponse {
            user_type: crate::models::user::UserType::Person,
            id: "user-1".to_string(),
            email: "test@example.com".to_string(),
            display_name: Some("Alice".to_string()),
            avatar_url: Some("https://example.com/avatar.png".to_string()),
            email_verified: true,
            mfa_enabled: false,
            is_admin: true,
            is_operator: false,
            role: "admin".to_string(),
            is_active: true,
            social_provider: Some("google".to_string()),
            has_password: false,
            created_at: "2025-01-01T00:00:00+00:00".to_string(),
            updated_at: "2025-01-01T00:00:00+00:00".to_string(),
            last_login_at: Some("2025-06-01T12:00:00+00:00".to_string()),
            profile_config: ProfileConfigResponse {
                analytics: AnalyticsPreferencesResponse::default(),
                security: SecurityPreferencesResponse::default(),
                services_view: None,
                service_views: None,
                onboarding: OnboardingStateResponse {
                    ai_services_completed_at: Some("2025-03-15T10:00:00+00:00".to_string()),
                },
            },
            capabilities: UserCapabilitiesResponse {
                billing_available: true,
                manage_credit_grants: false,
                manage_catalog: false,
                manage_tools: false,
                read_admin_usage: false,
                read_feature_flags: false,
                create_feature_flags: false,
                manage_all_feature_flags: false,
                enabled_features: vec![],
            },
        };
        let json = serde_json::to_value(&resp).unwrap();

        assert_eq!(json["id"], "user-1");
        assert_eq!(json["email"], "test@example.com");
        assert_eq!(json["display_name"], "Alice");
        assert_eq!(json["avatar_url"], "https://example.com/avatar.png");
        assert_eq!(json["email_verified"], true);
        assert_eq!(json["mfa_enabled"], false);
        assert_eq!(json["is_admin"], true);
        assert_eq!(json["is_operator"], false);
        assert_eq!(json["role"], "admin");
        assert_eq!(json["is_active"], true);
        assert_eq!(json["social_provider"], "google");
        assert_eq!(json["created_at"], "2025-01-01T00:00:00+00:00");
        assert_eq!(json["last_login_at"], "2025-06-01T12:00:00+00:00");
        assert_eq!(
            json["profile_config"]["onboarding"]["ai_services_completed_at"],
            "2025-03-15T10:00:00+00:00"
        );
        assert_eq!(json["capabilities"]["billing_available"], true);
    }

    #[test]
    fn user_profile_response_serialization_minimal() {
        let resp = UserProfileResponse {
            user_type: crate::models::user::UserType::Person,
            id: "user-2".to_string(),
            email: "minimal@example.com".to_string(),
            display_name: None,
            avatar_url: None,
            email_verified: false,
            mfa_enabled: false,
            is_admin: false,
            is_operator: false,
            role: "user".to_string(),
            is_active: true,
            social_provider: None,
            has_password: false,
            created_at: "2025-06-01T00:00:00+00:00".to_string(),
            updated_at: "2025-06-01T00:00:00+00:00".to_string(),
            last_login_at: None,
            profile_config: ProfileConfigResponse {
                analytics: AnalyticsPreferencesResponse::default(),
                security: SecurityPreferencesResponse::default(),
                services_view: None,
                service_views: None,
                onboarding: OnboardingStateResponse {
                    ai_services_completed_at: None,
                },
            },
            capabilities: UserCapabilitiesResponse {
                billing_available: false,
                manage_credit_grants: false,
                manage_catalog: false,
                manage_tools: false,
                read_admin_usage: false,
                read_feature_flags: false,
                create_feature_flags: false,
                manage_all_feature_flags: false,
                enabled_features: vec![],
            },
        };
        let json = serde_json::to_value(&resp).unwrap();

        assert!(json["display_name"].is_null());
        assert!(json["avatar_url"].is_null());
        assert!(json["social_provider"].is_null());
        assert!(json["last_login_at"].is_null());
        assert!(json["profile_config"]["onboarding"]["ai_services_completed_at"].is_null());
        assert_eq!(json["capabilities"]["billing_available"], false);
        assert_eq!(json["role"], "user");
    }

    #[test]
    fn profile_update_verification_accepts_multibyte_display_name() {
        // Falsifier: replace `javascript_string_length` with `str::len` and
        // this reports UTF-8 bytes (10) instead of JavaScript code units (7).
        let profile = UserProfileResponse {
            user_type: crate::models::user::UserType::Person,
            id: "user-multibyte".to_string(),
            email: "multibyte@example.com".to_string(),
            display_name: Some("café 🧭".to_string()),
            avatar_url: None,
            email_verified: true,
            mfa_enabled: false,
            is_admin: false,
            is_operator: false,
            role: "user".to_string(),
            is_active: true,
            social_provider: None,
            has_password: false,
            created_at: "2026-01-01T00:00:00Z".to_string(),
            updated_at: "2026-01-01T00:00:01Z".to_string(),
            last_login_at: None,
            profile_config: ProfileConfigResponse {
                analytics: AnalyticsPreferencesResponse::default(),
                security: SecurityPreferencesResponse::default(),
                services_view: None,
                service_views: None,
                onboarding: OnboardingStateResponse {
                    ai_services_completed_at: None,
                },
            },
            capabilities: UserCapabilitiesResponse {
                billing_available: false,
                manage_credit_grants: false,
                manage_catalog: false,
                manage_tools: false,
                read_admin_usage: false,
                read_feature_flags: false,
                create_feature_flags: false,
                manage_all_feature_flags: false,
                enabled_features: vec![],
            },
        };

        let evidence = AccountAuthorizationEvidenceResponse::from_profile_response(&profile);
        assert_eq!(evidence.display_name_length, Some(7));
        assert_ne!(evidence.display_name_length, Some("café 🧭".len()));
    }

    // --- Serialization tests: OnboardingStateResponse ---

    #[test]
    fn onboarding_state_response_serialization_with_timestamp() {
        let resp = OnboardingStateResponse {
            ai_services_completed_at: Some("2025-05-20T08:30:00+00:00".to_string()),
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(
            json["ai_services_completed_at"],
            "2025-05-20T08:30:00+00:00"
        );
    }

    #[test]
    fn onboarding_state_response_serialization_without_timestamp() {
        let resp = OnboardingStateResponse {
            ai_services_completed_at: None,
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert!(json["ai_services_completed_at"].is_null());
    }

    // --- Serialization tests: ProfileConfigResponse ---

    #[test]
    fn profile_config_response_serialization() {
        let resp = ProfileConfigResponse {
            analytics: AnalyticsPreferencesResponse::default(),
            security: SecurityPreferencesResponse::default(),
            services_view: None,
            service_views: None,
            onboarding: OnboardingStateResponse {
                ai_services_completed_at: Some("2025-01-01T00:00:00+00:00".to_string()),
            },
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert!(json["onboarding"].is_object());
        assert_eq!(json["analytics"]["prompt_seen"], false);
        assert_eq!(
            json["onboarding"]["ai_services_completed_at"],
            "2025-01-01T00:00:00+00:00"
        );
    }

    // --- Serialization tests: UpdateProfileResponse ---

    #[test]
    fn update_profile_response_serialization_full() {
        let resp = UpdateProfileResponse {
            id: "user-1".to_string(),
            email: "updated@example.com".to_string(),
            display_name: Some("Bob".to_string()),
            avatar_url: Some("https://cdn.example.com/bob.jpg".to_string()),
            message: "Profile updated successfully".to_string(),
        };
        let json = serde_json::to_value(&resp).unwrap();

        assert_eq!(json["id"], "user-1");
        assert_eq!(json["email"], "updated@example.com");
        assert_eq!(json["display_name"], "Bob");
        assert_eq!(json["avatar_url"], "https://cdn.example.com/bob.jpg");
        assert_eq!(json["message"], "Profile updated successfully");
    }

    #[test]
    fn update_profile_response_serialization_with_nulls() {
        let resp = UpdateProfileResponse {
            id: "user-2".to_string(),
            email: "test@example.com".to_string(),
            display_name: None,
            avatar_url: None,
            message: "Profile updated successfully".to_string(),
        };
        let json = serde_json::to_value(&resp).unwrap();

        assert!(json["display_name"].is_null());
        assert!(json["avatar_url"].is_null());
    }

    // --- Serialization tests: DeleteAccountResponse ---

    #[test]
    fn delete_account_response_serialization() {
        let resp = DeleteAccountResponse {
            job_id: uuid::Uuid::new_v4().to_string(),
            status: crate::models::personal_erasure::ErasureStatus::Accepted,
            accepted_at: "2025-06-15T14:00:00+00:00".to_string(),
            completed_at: None,
            domains: vec![],
            retained: None,
            effects: vec![],
            next_effect_after: None,
        };
        let json = serde_json::to_value(&resp).unwrap();

        assert_eq!(json["status"], "accepted");
        assert!(json["completed_at"].is_null());
        assert_eq!(json["accepted_at"], "2025-06-15T14:00:00+00:00");
        assert!(json.get("retained").is_none());
    }

    // --- Deserialization tests: UpdateProfileRequest ---

    #[test]
    fn update_profile_request_deserialization_all_fields() {
        let json = serde_json::json!({
            "display_name": "New Name",
            "avatar_url": "https://example.com/new-avatar.png"
        });
        let req: UpdateProfileRequest = serde_json::from_value(json).unwrap();

        assert_eq!(req.display_name.as_deref(), Some("New Name"));
        assert_eq!(
            req.avatar_url.as_deref(),
            Some("https://example.com/new-avatar.png")
        );
    }

    #[test]
    fn update_profile_request_deserialization_empty_body() {
        let json = serde_json::json!({});
        let req: UpdateProfileRequest = serde_json::from_value(json).unwrap();

        assert!(req.display_name.is_none());
        assert!(req.avatar_url.is_none());
    }

    #[test]
    fn update_profile_request_deserialization_partial() {
        let json = serde_json::json!({
            "display_name": "Only Name"
        });
        let req: UpdateProfileRequest = serde_json::from_value(json).unwrap();

        assert_eq!(req.display_name.as_deref(), Some("Only Name"));
        assert!(req.avatar_url.is_none());
    }

    // --- Deserialization tests: CompleteOnboardingRequest ---

    #[test]
    fn complete_onboarding_request_deserialization() {
        let json = serde_json::json!({ "key": "ai_services" });
        let req: CompleteOnboardingRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.key, "ai_services");
    }

    #[test]
    fn complete_onboarding_request_deserialization_unknown_key_accepted() {
        // Deserialization accepts any string; validation happens in handler
        let json = serde_json::json!({ "key": "unknown_flow" });
        let req: CompleteOnboardingRequest = serde_json::from_value(json).unwrap();
        assert_eq!(req.key, "unknown_flow");
    }

    // --- Structural tests: response field coverage ---

    #[test]
    fn user_profile_response_has_all_expected_json_keys() {
        let resp = UserProfileResponse {
            user_type: crate::models::user::UserType::Person,
            id: "u1".to_string(),
            email: "e@e.com".to_string(),
            display_name: None,
            avatar_url: None,
            email_verified: false,
            mfa_enabled: false,
            is_admin: false,
            is_operator: false,
            role: "user".to_string(),
            is_active: true,
            social_provider: None,
            has_password: false,
            created_at: "2025-01-01T00:00:00+00:00".to_string(),
            updated_at: "2025-01-01T00:00:00+00:00".to_string(),
            last_login_at: None,
            profile_config: ProfileConfigResponse {
                analytics: AnalyticsPreferencesResponse::default(),
                security: SecurityPreferencesResponse::default(),
                services_view: None,
                service_views: None,
                onboarding: OnboardingStateResponse {
                    ai_services_completed_at: None,
                },
            },
            capabilities: UserCapabilitiesResponse {
                billing_available: false,
                manage_credit_grants: false,
                manage_catalog: false,
                manage_tools: false,
                read_admin_usage: false,
                read_feature_flags: false,
                create_feature_flags: false,
                manage_all_feature_flags: false,
                enabled_features: vec![],
            },
        };
        let json = serde_json::to_value(&resp).unwrap();
        let obj = json.as_object().unwrap();

        let expected_keys = vec![
            "user_type",
            "id",
            "email",
            "display_name",
            "avatar_url",
            "email_verified",
            "mfa_enabled",
            "is_admin",
            "is_operator",
            "role",
            "is_active",
            "social_provider",
            "has_password",
            "created_at",
            "updated_at",
            "last_login_at",
            "profile_config",
            "capabilities",
        ];
        for key in &expected_keys {
            assert!(obj.contains_key(*key), "Missing expected key: {}", key);
        }
        assert_eq!(obj.len(), expected_keys.len());
    }
}

#[cfg(test)]
#[path = "account_deletion_policy_tests.rs"]
mod account_deletion_policy_tests;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnalyticsConsentRequest {
    #[serde(default)]
    pub policy_version: Option<String>,
    pub account_id: String,
    pub enabled: bool,
}

#[derive(Serialize)]
pub struct WebPageviewPreferenceResponse {
    account_id: String,
    enabled: bool,
    revision: Option<String>,
}

impl WebPageviewPreferenceResponse {
    fn new(account_id: &str, choice: Option<crate::models::user::WebPageviewConsent>) -> Self {
        Self {
            account_id: account_id.to_owned(),
            enabled: choice.as_ref().is_some_and(|choice| choice.enabled),
            revision: choice.map(|choice| choice.revision),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebPageviewPreferenceRequest {
    account_id: String,
    enabled: bool,
    expected_revision: Option<String>,
}

#[derive(serde::Serialize)]
pub struct AnalyticsConsentResponse {
    pub current_policy_version: String,
    pub diagnostics_offered: bool,
    pub diagnostics_available: bool,
    pub diagnostics_status: crate::services::crash_report_service::DiagnosticsStatus,
    pub account_id: String,
    pub prompt_seen: bool,
    pub policy_version: Option<String>,
    pub revision: String,
    pub enabled: bool,
    pub changed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_pageview_session: Option<crate::telemetry::web_pageview::SessionOffer>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_pageviews: Option<WebPageviewPreferenceResponse>,
}

async fn analytics_consent_response(
    db: &mongodb::Database,
    account_id: &str,
    value: crate::models::user::AnalyticsConsent,
) -> (HeaderMap, Json<AnalyticsConsentResponse>) {
    let status = crate::services::crash_report_service::policy_status(db, account_id, &value).await;
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        "no-store".parse().unwrap(),
    );
    (
        headers,
        Json(AnalyticsConsentResponse {
            current_policy_version: if status.offered() { "2" } else { "1" }.into(),
            diagnostics_offered: status.offered(),
            diagnostics_available: status
                == crate::services::crash_report_service::DiagnosticsStatus::Available,
            diagnostics_status: status,
            account_id: account_id.to_owned(),
            prompt_seen: crate::services::analytics_consent_service::prompt_seen(&value),
            policy_version: value.policy_version,
            revision: value.revision,
            enabled: value.enabled,
            changed_at: value.changed_at.map(|time| time.to_rfc3339()),
            web_pageview_session: None,
            web_pageviews: None,
        }),
    )
}

pub async fn get_analytics_consent(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    request_headers: HeaderMap,
) -> AppResult<(HeaderMap, Json<AnalyticsConsentResponse>)> {
    use crate::telemetry::web_pageview::SessionAuthority;

    super::login_client_context::require_first_party_human(&auth_user)?;
    let actor = auth_user.user_id.to_string();
    let profile =
        crate::services::analytics_consent_service::read_preferences(&state.db, &actor).await?;
    let (headers, Json(mut response)) =
        analytics_consent_response(&state.db, &actor, profile.analytics).await;
    if auth_user.auth_method == crate::mw::auth::AuthMethod::Session {
        let choice = WebPageviewPreferenceResponse::new(&actor, profile.web_pageviews);
        if state.telemetry.is_some()
            && response.enabled
            && !response.revision.is_empty()
            && choice.enabled
            && let Some(pageview_revision) = choice.revision.as_deref()
            && let Some(issuer) = SessionAuthority::for_request(
                &auth_user,
                &tele,
                &actor,
                &response.revision,
                pageview_revision,
                state.auth_device_hmac_key.as_slice(),
            )
        {
            response.web_pageview_session = Some(issuer.offer(chrono::Utc::now()));
            use crate::services::job_health::analytics::{Stage, Stream};
            if request_headers
                .get("x-nyxid-web-pageview")
                .is_some_and(|value| value == "1")
            {
                state.jobs.analytics.record(Stream::Pageview, Stage::Offer);
            } else {
                state
                    .jobs
                    .analytics
                    .record(Stream::Pageview, Stage::EligiblePreference);
            }
        }
        response.web_pageviews = Some(choice);
    }
    Ok((headers, Json(response)))
}

pub async fn set_web_pageview_consent(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<WebPageviewPreferenceRequest>,
) -> AppResult<(HeaderMap, Json<WebPageviewPreferenceResponse>)> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    if auth_user.auth_method != crate::mw::auth::AuthMethod::Session
        || auth_user.session_id.is_none()
    {
        return Err(AppError::Forbidden("A browser login is required".into()));
    }
    let actor = auth_user.user_id.to_string();
    if body.account_id != actor {
        return Err(AppError::Forbidden("Analytics account changed".into()));
    }
    if body
        .expected_revision
        .as_deref()
        .is_some_and(|value| uuid::Uuid::try_parse(value).is_err())
    {
        return Err(AppError::ValidationError(
            "Invalid web pageview choice revision".into(),
        ));
    }
    let saved = crate::services::analytics_consent_service::set_web_pageviews(
        &state.db,
        &actor,
        body.enabled,
        body.expected_revision.as_deref(),
    )
    .await?;
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok((
        headers,
        Json(WebPageviewPreferenceResponse::new(&actor, Some(saved))),
    ))
}

pub async fn set_analytics_consent(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<AnalyticsConsentRequest>,
) -> AppResult<(HeaderMap, Json<AnalyticsConsentResponse>)> {
    super::login_client_context::require_first_party_human(&auth_user)?;
    let actor = auth_user.user_id.to_string();
    if body.account_id != actor {
        return Err(AppError::Forbidden(
            "Account changed; reload before changing analytics permission".into(),
        ));
    }
    use crate::services::analytics_consent_service::{self as consent, PolicyVersion};
    let value = match PolicyVersion::parse(body.policy_version.as_deref())? {
        PolicyVersion::V1 => consent::set(&state.db, &actor, body.enabled).await?,
        policy => consent::set_acknowledging(&state.db, &actor, body.enabled, policy).await?,
    };
    Ok(analytics_consent_response(&state.db, &actor, value).await)
}

#[cfg(test)]
mod quick_access_tests {
    use super::*;
    use crate::{models::user::UserType, test_utils::*};

    fn item(kind: &str, id: &str) -> QuickAccessItemRequest {
        QuickAccessItemRequest {
            kind: kind.into(),
            id: id.into(),
        }
    }

    fn pairs(response: &QuickAccessResponse) -> Vec<(&'static str, String)> {
        response
            .items
            .iter()
            .map(|item| (item.kind, item.id.clone()))
            .collect()
    }

    #[tokio::test]
    async fn quick_access_defaults_saves_validates_resets_and_is_human_only() {
        let db = connect_test_database("quick_access")
            .await
            .expect("MongoDB required");
        let person = uuid::Uuid::new_v4().to_string();
        let other = uuid::Uuid::new_v4().to_string();
        for id in [&person, &other] {
            db.collection::<User>(USERS)
                .insert_one(test_user(id, UserType::Person))
                .await
                .unwrap();
        }
        let state = test_app_state(db.clone());
        let default = vec![
            ("destination", "new_chat".to_string()),
            ("destination", "notifications".to_string()),
            ("destination", "scan_qr".to_string()),
            ("destination", "recent_chats".to_string()),
            ("destination", "settings".to_string()),
        ];
        // Never customised: the default list, marked as such.
        let Json(fresh) = get_quick_access(State(state.clone()), test_auth_user(&person))
            .await
            .unwrap();
        assert!(!fresh.customized);
        assert_eq!(pairs(&fresh), default);

        // Saved in order; ids canonical; `group` reads back as `crew`.
        let agent = uuid::Uuid::new_v4().to_string();
        let crew = format!("nyxg-{}", uuid::Uuid::new_v4().simple());
        let Json(saved) = save_quick_access(
            State(state.clone()),
            test_auth_user(&person),
            Json(SaveQuickAccessRequest {
                items: vec![
                    item("agent", &agent.to_ascii_uppercase()),
                    item("destination", "automations"),
                    item("group", &crew),
                ],
            }),
        )
        .await
        .unwrap();
        let expected = vec![
            ("agent", agent.clone()),
            ("destination", "automations".to_string()),
            ("crew", crew.clone()),
        ];
        assert!(saved.customized);
        assert_eq!(pairs(&saved), expected);
        let Json(read) = get_quick_access(State(state.clone()), test_auth_user(&person))
            .await
            .unwrap();
        assert!(read.customized);
        assert_eq!(pairs(&read), expected);
        // Another account is untouched.
        let Json(theirs) = get_quick_access(State(state.clone()), test_auth_user(&other))
            .await
            .unwrap();
        assert_eq!(pairs(&theirs), default);

        // Unknown, duplicate, malformed and oversized lists are 400s that
        // leave the saved list as it was.
        let thirteen: Vec<_> = (0..13)
            .map(|_| item("agent", &uuid::Uuid::new_v4().to_string()))
            .collect();
        for items in [
            vec![item("destination", "billing")],
            vec![item("pin", "notifications")],
            vec![item("crew", "nope")],
            vec![item("crew", &agent)],
            vec![
                item("destination", "plugins"),
                item("destination", "plugins"),
            ],
            thirteen,
        ] {
            let error = save_quick_access(
                State(state.clone()),
                test_auth_user(&person),
                Json(SaveQuickAccessRequest { items }),
            )
            .await
            .unwrap_err();
            assert_eq!(error.status_code(), axum::http::StatusCode::BAD_REQUEST);
        }
        let Json(unchanged) = get_quick_access(State(state.clone()), test_auth_user(&person))
            .await
            .unwrap();
        assert_eq!(pairs(&unchanged), expected);

        // API keys and delegated callers can neither read nor change it.
        let mut agent_key = test_auth_user(&person);
        agent_key.auth_method = crate::mw::auth::AuthMethod::ApiKey;
        agent_key.api_key_id = Some(uuid::Uuid::new_v4().to_string());
        assert!(
            get_quick_access(State(state.clone()), agent_key.clone())
                .await
                .is_err()
        );
        assert!(
            save_quick_access(
                State(state.clone()),
                agent_key.clone(),
                Json(SaveQuickAccessRequest { items: vec![] }),
            )
            .await
            .is_err()
        );
        assert!(
            reset_quick_access(State(state.clone()), agent_key)
                .await
                .is_err()
        );
        let mut delegated = test_auth_user(&person);
        delegated.auth_method = crate::mw::auth::AuthMethod::Delegated;
        assert!(
            get_quick_access(State(state.clone()), delegated)
                .await
                .is_err()
        );
        let Json(still) = get_quick_access(State(state.clone()), test_auth_user(&person))
            .await
            .unwrap();
        assert_eq!(pairs(&still), expected);

        // An empty list is a deliberate choice, distinct from the default.
        let Json(empty) = save_quick_access(
            State(state.clone()),
            test_auth_user(&person),
            Json(SaveQuickAccessRequest { items: vec![] }),
        )
        .await
        .unwrap();
        assert!(empty.customized);
        assert!(empty.items.is_empty());

        // Reset returns to the default (and follows future default changes).
        let Json(reset) = reset_quick_access(State(state.clone()), test_auth_user(&person))
            .await
            .unwrap();
        assert!(!reset.customized);
        assert_eq!(pairs(&reset), default);
        let stored = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &person })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.profile_config.quick_access, None);
    }
}

#[cfg(test)]
mod analytics_tests {
    use super::*;
    use crate::services::analytics_consent_service as consent;
    use crate::{models::user::UserType, test_utils::*};

    #[tokio::test]
    async fn mismatched_subject_cannot_change_either_account_and_agent_cannot_opt_in() {
        let db = connect_test_database("analytics_intent")
            .await
            .expect("MongoDB required");
        let first = uuid::Uuid::new_v4().to_string();
        let second = uuid::Uuid::new_v4().to_string();
        for id in [&first, &second] {
            db.collection::<User>(USERS)
                .insert_one(test_user(id, UserType::Person))
                .await
                .unwrap();
        }
        let a = consent::set(&db, &first, false).await.unwrap();
        let b = consent::set(&db, &second, false).await.unwrap();
        let state = test_app_state(db.clone());
        assert!(
            set_analytics_consent(
                State(state.clone()),
                test_auth_user(&second),
                Json(AnalyticsConsentRequest {
                    policy_version: None,
                    account_id: first.clone(),
                    enabled: true
                })
            )
            .await
            .is_err()
        );
        assert_eq!(consent::read(&db, &first).await.unwrap(), a);
        assert_eq!(consent::read(&db, &second).await.unwrap(), b);
        let mut agent = test_auth_user(&first);
        agent.auth_method = crate::mw::auth::AuthMethod::ApiKey;
        agent.api_key_id = Some(uuid::Uuid::new_v4().to_string());
        assert!(
            set_analytics_consent(
                State(state.clone()),
                agent,
                Json(AnalyticsConsentRequest {
                    policy_version: None,
                    account_id: first.clone(),
                    enabled: true
                })
            )
            .await
            .is_err()
        );
        assert_eq!(consent::read(&db, &first).await.unwrap(), a);
        let (headers, Json(saved)) = set_analytics_consent(
            State(state),
            test_auth_user(&first),
            Json(AnalyticsConsentRequest {
                policy_version: None,
                account_id: first.clone(),
                enabled: true,
            }),
        )
        .await
        .unwrap();
        assert!(saved.enabled);
        assert!(saved.prompt_seen);
        assert_eq!(saved.account_id, first);
        assert_eq!(
            saved.policy_version.as_deref(),
            Some(consent::POLICY_VERSION)
        );
        assert!(!saved.revision.is_empty());
        assert_eq!(headers.get("cache-control").unwrap(), "no-store");
        assert_eq!(consent::read(&db, &second).await.unwrap(), b);
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientAnalyticsRequest {
    pub account_id: String,
    pub revision: String,
    pub event: ClientAnalyticsEvent,
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub enum ClientAnalyticsEvent {
    WebPageview(crate::telemetry::web_pageview::WebPageviewEvent),
    Custom(crate::telemetry::client_event::ClientEvent),
}

impl ClientAnalyticsEvent {
    fn validate(&self) -> AppResult<()> {
        match self {
            Self::WebPageview(event) => event.props.validate(),
            Self::Custom(event) => event.properties().map(|_| ()),
        }
    }
}

/// Limits the raw relay body before Json buffers/deserializes it. The event
/// itself has a stricter 4KiB limit after decoding; this includes its envelope.
pub fn analytics_body_limit() -> axum::extract::DefaultBodyLimit {
    axum::extract::DefaultBodyLimit::max(8 * 1024)
}

/// The authenticated subject and captured revision fence cross-tab cookie
/// switches and queued work. Device headers never grant account permission.
pub async fn capture_analytics(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Json(body): Json<ClientAnalyticsRequest>,
) -> AppResult<axum::http::StatusCode> {
    use crate::services::job_health::analytics::{Stage, Stream};
    let stream = match &body.event {
        ClientAnalyticsEvent::WebPageview(_) => Stream::Pageview,
        ClientAnalyticsEvent::Custom(_) => Stream::Custom,
    };
    let metrics = &state.jobs.analytics;
    metrics.record(stream, Stage::Received);
    let actor = auth_user.user_id.to_string();
    let event = prepare_analytics_event(&state, &auth_user, &tele, &actor, body);
    match event {
        Ok(Some(event)) => {
            if state.telemetry.is_none() {
                metrics.record(stream, Stage::AdmissionDropped);
            }
            emit_event(state.telemetry.as_deref(), &actor, None, &tele, event).await;
            Ok(axum::http::StatusCode::NO_CONTENT)
        }
        Ok(None) => {
            metrics.record(stream, Stage::Rejected);
            Ok(axum::http::StatusCode::NO_CONTENT)
        }
        Err(error) => {
            metrics.record(stream, Stage::Rejected);
            Err(error)
        }
    }
}

fn prepare_analytics_event(
    state: &AppState,
    auth_user: &AuthUser,
    tele: &TelemetryContext,
    actor: &str,
    body: ClientAnalyticsRequest,
) -> AppResult<Option<TelemetryEvent>> {
    super::login_client_context::require_first_party_human(auth_user)?;
    if body.account_id != actor {
        return Err(AppError::Forbidden("Analytics account changed".into()));
    }
    if body.revision.len() > 64 || body.revision.is_empty() {
        return Err(AppError::ValidationError(
            "Analytics revision missing or invalid".into(),
        ));
    }
    body.event.validate()?;
    let revision = body.revision;
    let event = match body.event {
        ClientAnalyticsEvent::Custom(event) => TelemetryEvent::ClientOriginated { event, revision },
        ClientAnalyticsEvent::WebPageview(event) => {
            use crate::telemetry::web_pageview::SessionAuthority;

            let Some(authority) = SessionAuthority::for_request(
                auth_user,
                tele,
                actor,
                &revision,
                &event.props.pageview_revision,
                state.auth_device_hmac_key.as_slice(),
            ) else {
                return Ok(None);
            };
            let Some(pageview) =
                authority.verify(&event.props, &state.config.frontend_url, chrono::Utc::now())?
            else {
                return Ok(None);
            };
            TelemetryEvent::WebPageview {
                pageview,
                revision,
                pageview_revision: event.props.pageview_revision,
            }
        }
    };
    Ok(Some(event))
}

#[cfg(test)]
mod analytics_ingress_tests {
    use super::*;
    use axum::{
        Router,
        body::Body,
        http::{Request, StatusCode},
        routing::post,
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn relay_json_ingress_bounds_body_and_rejects_vendor_controls() {
        // The same DTO, validator and pre-deserialization limit used by the
        // authenticated route, isolated here from authentication for ingress.
        let app = Router::new().route(
            "/",
            post(|Json(body): Json<ClientAnalyticsRequest>| async move {
                body.event.validate().map(|_| StatusCode::NO_CONTENT)
            })
            .layer(analytics_body_limit()),
        );
        let send = |body: String| {
            app.clone().oneshot(
                Request::post("/")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
        };
        let envelope = |event: serde_json::Value| {
            serde_json::json!({
            "account_id": uuid::Uuid::new_v4().to_string(), "revision": "revision", "event": event
        }).to_string()
        };
        assert_eq!(
            send(envelope(
                serde_json::json!({"name":"ui.docs_opened", "props":{"page":"encryption"}})
            ))
            .await
            .unwrap()
            .status(),
            StatusCode::NO_CONTENT
        );
        for event in [
            serde_json::json!({"name":"$identify", "props":{}}),
            serde_json::json!({"name":"ui.docs_opened", "props":{}, "distinct_id":"other"}),
        ] {
            assert_eq!(
                send(envelope(event)).await.unwrap().status(),
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
        for key in [
            "$set",
            "$set_once",
            "$groups",
            "$process_person_profile",
            "$current_url",
            "$host",
            "$pathname",
            "$session_id",
        ] {
            let mut props = serde_json::Map::new();
            props.insert(
                key.into(),
                serde_json::json!({"secret":"distinctive-value"}),
            );
            assert_eq!(
                send(envelope(
                    serde_json::json!({"name":"ui.docs_opened", "props": props})
                ))
                .await
                .unwrap()
                .status(),
                StatusCode::BAD_REQUEST
            );
        }
        let valid_session_shape = format!("{}.{}", uuid::Uuid::now_v7(), "0".repeat(64));
        let pageview_revision = uuid::Uuid::new_v4().to_string();
        assert_eq!(
            send(envelope(serde_json::json!({
                "name":"web.page_view", "props":{"route":"assistant", "session":valid_session_shape, "pageview_revision":pageview_revision}
            })))
            .await
            .unwrap()
            .status(),
            StatusCode::NO_CONTENT
        );
        for props in [
            serde_json::json!({"route":"assistant", "session":valid_session_shape, "pageview_revision":pageview_revision, "$host":"forged"}),
            serde_json::json!({"route":"assistant", "session":valid_session_shape, "pageview_revision":pageview_revision, "pathname":"/secret"}),
            serde_json::json!({"route":"/settings/private", "session":valid_session_shape, "pageview_revision":pageview_revision}),
        ] {
            assert_eq!(
                send(envelope(
                    serde_json::json!({"name":"web.page_view", "props":props})
                ))
                .await
                .unwrap()
                .status(),
                StatusCode::UNPROCESSABLE_ENTITY
            );
        }
        for props in [
            serde_json::json!({"route":"assistant", "session":"bad", "pageview_revision":pageview_revision}),
            serde_json::json!({"route":"assistant", "locale":"zh", "session":valid_session_shape, "pageview_revision":pageview_revision}),
            serde_json::json!({"route":"public_home", "session":valid_session_shape, "pageview_revision":pageview_revision}),
        ] {
            assert_eq!(
                send(envelope(
                    serde_json::json!({"name":"web.page_view", "props":props})
                ))
                .await
                .unwrap()
                .status(),
                StatusCode::BAD_REQUEST
            );
        }
        let oversized = envelope(
            serde_json::json!({"name":"ui.docs_opened", "props":{"page":"x".repeat(9000)}}),
        );
        assert_eq!(
            send(oversized).await.unwrap().status(),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        // Chunked streams with no Content-Length are bounded too.
        let stream = futures::stream::iter(
            (0..10).map(|_| Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b' '; 1024]))),
        );
        let response = app
            .oneshot(
                Request::post("/")
                    .header("content-type", "application/json")
                    .body(Body::from_stream(stream))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    }
}

#[cfg(test)]
#[path = "analytics_route_tests.rs"]
mod analytics_route_tests;

#[cfg(test)]
mod export_http_tests {
    use super::*;
    use crate::{
        crypto::{jwt, token::hash_token},
        models::user::{User, UserType},
        services::service_account_service,
        test_utils::{connect_transaction_test_database, test_app_state, test_user},
    };
    use axum::{
        Router,
        body::to_bytes,
        http::{Request, StatusCode},
    };
    use mongodb::bson::{Document, doc};
    use tower::ServiceExt;
    use uuid::Uuid;

    struct Fixture {
        state: AppState,
        app: Router,
        owner: String,
        human_token: String,
    }

    impl Fixture {
        async fn new(label: &str) -> Self {
            let db = connect_transaction_test_database(label).await;
            crate::test_utils::init_test_audit_chain_hmac_key();
            let owner = Uuid::new_v4().to_string();
            db.collection::<User>(crate::models::user::COLLECTION_NAME)
                .insert_one(test_user(&owner, UserType::Person))
                .await
                .unwrap();
            let state = test_app_state(db);
            let human_token = jwt::generate_access_token(
                &state.jwt_keys,
                &state.config,
                &Uuid::parse_str(&owner).unwrap(),
                "openid account:read",
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let (public, private) = crate::routes::build_router_with_state(state.clone());
            Self {
                state: state.clone(),
                app: public.merge(private).with_state(state),
                owner,
                human_token,
            }
        }

        async fn request(&self, headers: &[(&str, String)]) -> (StatusCode, HeaderMap, Vec<u8>) {
            let mut request = Request::post("/api/v1/users/me/export");
            for (name, value) in headers {
                request = request.header(*name, value);
            }
            let response = self
                .app
                .clone()
                .oneshot(request.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let headers = response.headers().clone();
            let body = to_bytes(response.into_body(), 64 * 1024 * 1024)
                .await
                .unwrap()
                .to_vec();
            (status, headers, body)
        }
    }

    fn bearer(token: &str) -> (&'static str, String) {
        ("authorization", format!("Bearer {token}"))
    }

    #[tokio::test]
    async fn export_disconnect_refunds_but_twelve_attempts_bound_repeated_disconnects() {
        let fixture = Fixture::new("export_disconnect").await;
        let attempts = crate::mw::rate_limit::create_per_key_rate_limiter(
            fixture.state.db.clone(),
            "account_export_attempts",
            12,
            3600,
        );
        // Exercise real response-body cancellation once, then cancellation at
        // the reserved-build boundary without repeating expensive source reads.
        let response = fixture
            .app
            .clone()
            .oneshot(
                Request::post("/api/v1/users/me/export")
                    .header("authorization", format!("Bearer {}", fixture.human_token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        drop(response);
        fixture.state.shutdown.idle().await;
        for _ in 1..12 {
            assert!(attempts.reserve(&fixture.owner).await.unwrap().0.is_some());
            let reservation = fixture
                .state
                .account_export_limiter
                .reserve(&fixture.owner)
                .await
                .unwrap()
                .0
                .unwrap();
            let permit = fixture
                .state
                .account_export_semaphore
                .clone()
                .try_acquire_owned()
                .unwrap();
            drop(ExportReservationGuard {
                limiter: fixture.state.account_export_limiter.clone(),
                reservation: Some(reservation),
                shutdown: fixture.state.shutdown.clone(),
                _permit: permit,
            });
            fixture.state.shutdown.idle().await;
        }
        assert!(attempts.reserve(&fixture.owner).await.unwrap().0.is_none());
        assert!(
            fixture
                .state
                .account_export_limiter
                .reserve(&fixture.owner)
                .await
                .unwrap()
                .0
                .is_some()
        );
        assert_eq!(
            fixture.request(&[bearer(&fixture.human_token)]).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn export_body_delivers_identical_bytes_in_bounded_slices() {
        use futures::StreamExt;
        let fixture = Fixture::new("export_sliced_reader").await;
        let expected: Vec<u8> = (0..EXPORT_CHUNK_BYTES * 20 + 13)
            .map(|i| (i % 251) as u8)
            .collect();
        let guard = ExportReservationGuard {
            limiter: fixture.state.account_export_limiter.clone(),
            reservation: fixture
                .state
                .account_export_limiter
                .reserve(&fixture.owner)
                .await
                .unwrap()
                .0,
            shutdown: fixture.state.shutdown.clone(),
            _permit: fixture
                .state
                .account_export_semaphore
                .clone()
                .try_acquire_owned()
                .unwrap(),
        };
        let mut stream =
            export_body_with_deadline(expected.clone().into(), guard, EXPORT_BODY_DEADLINE)
                .into_data_stream();
        let mut received = Vec::new();
        let mut slices = 0;
        // HTTP/1 stops polling when Content-Length bytes have been emitted;
        // emulate that drop without an extra EOF poll.
        while slices < expected.len().div_ceil(EXPORT_CHUNK_BYTES) {
            let chunk = stream.next().await.unwrap().unwrap();
            assert!(chunk.len() <= EXPORT_CHUNK_BYTES);
            received.extend_from_slice(&chunk);
            slices += 1;
        }
        drop(stream);
        assert_eq!(slices, 21);
        assert_eq!(received, expected);
        assert_eq!(
            fixture.state.account_export_semaphore.available_permits(),
            2
        );
        fixture.state.shutdown.idle().await;
        for _ in 0..2 {
            assert!(
                fixture
                    .state
                    .account_export_limiter
                    .reserve(&fixture.owner)
                    .await
                    .unwrap()
                    .0
                    .is_some()
            );
        }
        assert!(
            fixture
                .state
                .account_export_limiter
                .reserve(&fixture.owner)
                .await
                .unwrap()
                .0
                .is_none(),
            "a fully handed-off response must stay charged even without an EOF poll"
        );
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn stalled_export_readers_expire_release_permits_and_refund_only_delivery_slots() {
        assert_eq!(EXPORT_BODY_DEADLINE, std::time::Duration::from_secs(120));
        let fixture = Fixture::new("export_stalled_reader").await;
        let attempts = crate::mw::rate_limit::create_per_key_rate_limiter(
            fixture.state.db.clone(),
            "account_export_attempts",
            12,
            3600,
        );
        let mut guards = Vec::new();
        for _ in 0..2 {
            assert!(attempts.reserve(&fixture.owner).await.unwrap().0.is_some());
            let reservation = fixture
                .state
                .account_export_limiter
                .reserve(&fixture.owner)
                .await
                .unwrap()
                .0
                .unwrap();
            let permit = fixture
                .state
                .account_export_semaphore
                .clone()
                .try_acquire_owned()
                .unwrap();
            guards.push(ExportReservationGuard {
                limiter: fixture.state.account_export_limiter.clone(),
                reservation: Some(reservation),
                shutdown: fixture.state.shutdown.clone(),
                _permit: permit,
            });
        }
        struct OwnedBuffer(std::sync::Arc<Vec<u8>>);
        impl AsRef<[u8]> for OwnedBuffer {
            fn as_ref(&self) -> &[u8] {
                &self.0
            }
        }
        let owner = std::sync::Arc::new(vec![42_u8; EXPORT_CHUNK_BYTES * 5]);
        let weak = std::sync::Arc::downgrade(&owner);
        let mut bodies: Vec<_> = guards
            .into_iter()
            .map(|guard| {
                export_body_with_deadline(
                    axum::body::Bytes::from_owner(OwnedBuffer(owner.clone())),
                    guard,
                    std::time::Duration::from_millis(30),
                )
            })
            .collect();
        assert_eq!(
            fixture.state.account_export_semaphore.available_permits(),
            0
        );
        drop(owner);
        // One reader stops before polling; the other stops after one slice.
        use http_body_util::BodyExt;
        let first = bodies[0]
            .frame()
            .await
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap();
        assert_eq!(first.len(), EXPORT_CHUNK_BYTES);
        drop(first);
        assert!(weak.upgrade().is_some());
        // Keep both bodies alive, exactly as stalled readers do.
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        fixture.state.shutdown.idle().await;
        assert_eq!(
            fixture.state.account_export_semaphore.available_permits(),
            2
        );
        assert!(
            weak.upgrade().is_none(),
            "timer drops the owning buffer before another body poll"
        );
        for body in bodies {
            assert!(
                to_bytes(body, EXPORT_CHUNK_BYTES * 5).await.is_err(),
                "expiry aborts instead of clean EOF"
            );
        }
        assert_eq!(
            fixture.request(&[bearer(&fixture.human_token)]).await.0,
            StatusCode::OK
        );
        // The delivered request used one of three slots; both timed-out slots
        // were refunded, while all three attempts remain charged.
        for _ in 0..2 {
            assert!(
                fixture
                    .state
                    .account_export_limiter
                    .reserve(&fixture.owner)
                    .await
                    .unwrap()
                    .0
                    .is_some()
            );
        }
        assert!(
            fixture
                .state
                .account_export_limiter
                .reserve(&fixture.owner)
                .await
                .unwrap()
                .0
                .is_none()
        );
        for _ in 0..9 {
            assert!(attempts.reserve(&fixture.owner).await.unwrap().0.is_some());
        }
        assert!(attempts.reserve(&fixture.owner).await.unwrap().0.is_none());
        fixture.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn mostly_unavailable_exports_refund_the_delivery_slot() {
        let fixture = Fixture::new("export_mostly_unavailable").await;
        let db = &fixture.state.db;
        db.collection::<Document>("invalid_export_source")
            .insert_one(doc! {"_id":"bad","bad":"not-an-integer"})
            .await
            .unwrap();
        let collections = crate::services::personal_data_registry::entries()
            .iter()
            .filter(|entry| {
                matches!(
                    entry.export,
                    crate::services::personal_data_registry::Export::Section(_)
                ) && entry.collection != "users"
            })
            .map(|entry| entry.collection)
            .collect::<Vec<_>>();
        for collection in collections {
            db.run_command(doc! {"create":collection,"viewOn":"invalid_export_source","pipeline":[{"$set":{"user_id":{"$toString":{"$toInt":"$bad"}}}}]}).await.unwrap();
        }
        for _ in 0..4 {
            let (status, _, body) = fixture.request(&[bearer(&fixture.human_token)]).await;
            assert_eq!(status, StatusCode::OK);
            let export: serde_json::Value = serde_json::from_slice(&body).unwrap();
            let count: usize = export["sections"]
                .as_object()
                .unwrap()
                .values()
                .map(|section| section.as_object().unwrap().len())
                .sum();
            assert!(export["unavailable_sections"].as_array().unwrap().len() * 2 > count);
        }
        assert!(
            fixture
                .state
                .account_export_limiter
                .reserve(&fixture.owner)
                .await
                .unwrap()
                .0
                .is_some()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn export_http_human_response_headers_and_credential_refusals() {
        let fixture = Fixture::new("account_export_http").await;
        let (status, headers, body) = fixture.request(&[bearer(&fixture.human_token)]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers.get("content-type").unwrap(), "application/json");
        assert!(
            headers
                .get("content-disposition")
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with("attachment; filename=\"nyxid-account-export-")
        );
        assert_eq!(
            headers
                .get("content-length")
                .unwrap()
                .to_str()
                .unwrap()
                .parse::<usize>()
                .unwrap(),
            body.len()
        );
        assert!(!headers.contains_key("content-encoding"));
        assert_eq!(headers.get("cache-control").unwrap(), "no-store");
        assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap()["format"],
            "nyxid.account-export"
        );
        let audit = fixture
            .state
            .db
            .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! {
                "event_type": "user.data_exported",
                "user_id": &fixture.owner,
            })
            .await
            .unwrap()
            .expect("export audit event");
        let metadata = audit
            .get_document("event_data")
            .expect("metadata-only event data");
        assert_eq!(metadata.get_str("format").unwrap(), "nyxid.account-export");
        let version = metadata
            .get("version")
            .and_then(|value| value.as_i32().or_else(|| value.as_i64().map(|v| v as i32)))
            .expect("integer export version");
        assert_eq!(version, 1);
        assert!(metadata.get_array("sections").is_ok());
        assert!(metadata.get_array("truncated_sections").is_ok());
        assert!(metadata.get("byte_size").is_some());
        assert!(!metadata.contains_key("content"));
        assert!(
            !serde_json::to_vec(&metadata)
                .unwrap()
                .windows("EXPORT_SECRET_SENTINEL".len())
                .any(|window| window == b"EXPORT_SECRET_SENTINEL")
        );

        let raw_key = format!("nyxid_{}", Uuid::new_v4().simple());
        let key_id = Uuid::new_v4().to_string();
        fixture
            .state
            .db
            .collection::<Document>(crate::models::api_key::COLLECTION_NAME)
            .insert_one(doc! {
                "_id": &key_id,
                "user_id": &fixture.owner,
                "name": "export test key",
                "key_prefix": "nyxid_test",
                "key_hash": hash_token(&raw_key),
                "scopes": "account:read",
                "is_active": true,
                "created_at": mongodb::bson::DateTime::now(),
            })
            .await
            .unwrap();
        let delegated = jwt::generate_delegated_access_token(
            &fixture.state.jwt_keys,
            &fixture.state.config,
            &Uuid::parse_str(&fixture.owner).unwrap(),
            "account:read",
            "export-client",
            60,
            None,
        )
        .unwrap();
        let relay = jwt::generate_relay_access_token(
            &fixture.state.jwt_keys,
            &fixture.state.config,
            &Uuid::parse_str(&fixture.owner).unwrap(),
            "account:read",
            None,
            &jwt::RelayAgentScope {
                api_key_id: key_id,
                api_key_name: "export test key".into(),
                allowed_service_ids: vec![],
                allowed_node_ids: vec![],
                allow_all_services: true,
                allow_all_nodes: true,
            },
        )
        .unwrap();
        let oauth = jwt::generate_oauth_access_token(
            &fixture.state.jwt_keys,
            &fixture.state.config,
            &Uuid::parse_str(&fixture.owner).unwrap(),
            "account:read",
            None,
            None,
            None,
            None,
            None,
            "export-oauth-client",
        )
        .unwrap();
        let refused = [
            ("api_key", vec![("x-api-key", raw_key)]),
            ("delegated", vec![bearer(&delegated)]),
            ("relay", vec![bearer(&relay)]),
            ("oauth_client", vec![bearer(&oauth)]),
        ];
        for (kind, headers) in refused {
            let (status, _, _) = fixture.request(&headers).await;
            assert!(
                matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN),
                "{kind} unexpectedly reached export: {status}"
            );
        }

        let (service_account, secret) = service_account_service::create_service_account(
            &fixture.state.db,
            "export test service account",
            None,
            "account:read",
            &[],
            None,
            &fixture.owner,
        )
        .await
        .unwrap();
        let service_token = service_account_service::authenticate_client_credentials(
            &fixture.state.db,
            &fixture.state.config,
            &fixture.state.jwt_keys,
            &service_account.client_id,
            &secret,
            Some("account:read"),
        )
        .await
        .unwrap()
        .access_token;
        let (status, _, _) = fixture.request(&[bearer(&service_token)]).await;
        assert!(matches!(
            status,
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ));
    }

    #[tokio::test]
    async fn export_http_busy_does_not_consume_rate_limit_budget() {
        let fixture = Fixture::new("account_export_busy").await;
        let permit_a = fixture
            .state
            .account_export_semaphore
            .clone()
            .acquire_owned()
            .await
            .unwrap();
        let permit_b = fixture
            .state
            .account_export_semaphore
            .clone()
            .acquire_owned()
            .await
            .unwrap();
        let (status, _, _) = fixture.request(&[bearer(&fixture.human_token)]).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        drop((permit_a, permit_b));
        let (status, _, _) = fixture.request(&[bearer(&fixture.human_token)]).await;
        assert_eq!(status, StatusCode::OK);
        for _ in 0..2 {
            let (status, _, _) = fixture.request(&[bearer(&fixture.human_token)]).await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, headers, _) = fixture.request(&[bearer(&fixture.human_token)]).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(
            headers
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse::<u64>().ok())
                .is_some_and(|value| value > 0)
        );
    }
    #[tokio::test]
    async fn export_http_audit_lists_byte_share_truncation_exactly() {
        use crate::models::assistant_message::{AssistantMessage, MessageAuthor};
        let fixture = Fixture::new("export_truncation_audit").await;
        let inputs: std::collections::BTreeMap<String, Vec<Document>> = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("test_data/account-export-models.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let mut message: AssistantMessage =
            bson::from_document(inputs["assistant_messages"][0].clone()).unwrap();
        message.user_id = fixture.owner.clone();
        message.role = "user".into();
        message.author = Some(MessageAuthor::Owner);
        message.text = "x".repeat(512 * 1024);
        fixture
            .state
            .db
            .collection::<AssistantMessage>("assistant_messages")
            .insert_many((0..80).map(|index| {
                let mut row = message.clone();
                row.id = format!("message-{index}");
                row.seq = 80 - index;
                row.created_at = chrono::Utc::now() - chrono::Duration::seconds(index);
                row.text = format!("{index}:{}", row.text);
                row
            }))
            .await
            .unwrap();
        let (status, _, body) = fixture.request(&[bearer(&fixture.human_token)]).await;
        assert_eq!(status, StatusCode::OK);
        let export: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            export["truncated_sections"],
            serde_json::json!(["assistant.assistant_messages"])
        );
        let messages = &export["sections"]["assistant"]["assistant_messages"];
        assert_eq!(messages["total_count"], 80);
        assert!(messages["items"].as_array().unwrap().len() > 40);
        assert!(
            messages["items"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("0:")
        );
        assert!(body.len() <= crate::services::account_export_service::MAX_BYTES);
        assert_eq!(export["unavailable_sections"], serde_json::json!([]));
        let audit = fixture
            .state
            .db
            .collection::<Document>("audit_log")
            .find_one(doc! {"event_type": "user.data_exported"})
            .await
            .unwrap()
            .unwrap();
        let metadata = audit.get_document("event_data").unwrap();
        assert_eq!(
            serde_json::to_value(metadata.get_array("truncated_sections").unwrap()).unwrap(),
            export["truncated_sections"]
        );
        assert!(audit.get("entry_hash").is_some());
        fixture.state.db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn export_http_continues_failed_source_and_refunds_server_failures() {
        let fixture = Fixture::new("export_unavailable_refund").await;
        let db = &fixture.state.db;
        db.collection::<Document>("invalid_session_source")
            .insert_one(doc! {"_id":"bad", "bad":"not-an-integer"})
            .await
            .unwrap();
        db.run_command(
            doc! {"create":"sessions", "viewOn":"invalid_session_source", "pipeline":[
                {"$set": {"user_id": {"$toString": {"$toInt": "$bad"}}}}
            ]},
        )
        .await
        .unwrap();
        let (status, _, body) = fixture.request(&[bearer(&fixture.human_token)]).await;
        assert_eq!(status, StatusCode::OK);
        let export: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(
            export["sections"]["security"]["sessions"]["unavailable"],
            true
        );
        assert_eq!(
            export["sections"]["security"]["sessions"]["items"],
            serde_json::json!([])
        );
        assert_eq!(
            export["sections"]["account"]["profile"]["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            export["unavailable_sections"],
            serde_json::json!(["security.sessions"])
        );
        let audit = db
            .collection::<Document>("audit_log")
            .find_one(doc! {"event_type":"user.data_exported"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            audit
                .get_document("event_data")
                .unwrap()
                .get_array("unavailable_sections")
                .unwrap(),
            &vec![bson::Bson::String("security.sessions".into())]
        );
        db.collection::<Document>("sessions").drop().await.unwrap();
        // The export's audit append is mandatory. A view rejects writes and
        // supplies a real server failure after rate admission, without changing
        // infrastructure or affecting another source/database.
        db.collection::<Document>("audit_log").drop().await.unwrap();
        db.run_command(doc! {"create":"audit_log", "viewOn":"empty_audit_source"})
            .await
            .unwrap();
        for _ in 0..4 {
            assert_eq!(
                fixture.request(&[bearer(&fixture.human_token)]).await.0,
                StatusCode::INTERNAL_SERVER_ERROR
            );
        }
        db.collection::<Document>("audit_log").drop().await.unwrap();
        // One successful export above consumed one slot. Four failed attempts
        // consumed none; exactly two remaining successes are admitted.
        assert_eq!(
            fixture.request(&[bearer(&fixture.human_token)]).await.0,
            StatusCode::OK
        );
        assert_eq!(
            fixture.request(&[bearer(&fixture.human_token)]).await.0,
            StatusCode::OK
        );
        assert_eq!(
            fixture.request(&[bearer(&fixture.human_token)]).await.0,
            StatusCode::TOO_MANY_REQUESTS
        );
        db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn p6_existing_preference_writers_preserve_quick_access_and_future_fields() {
        use crate::models::user::{
            SavedServiceView, ServiceViewPreferences, ServiceViewsPreferences,
        };
        use crate::services::{analytics_consent_service, user_preferences_service as preferences};
        use mongodb::bson::{Document, doc};
        let db = crate::test_utils::connect_test_database("quick_access_rolling_writers")
            .await
            .expect("Mongo required");
        let owner = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        let expected = doc! {"items":[{"kind":"agent","id":Uuid::new_v4().to_string()}], "future_rail_setting":"keep"};
        db.collection::<Document>(USERS)
            .update_one(
                doc! {"_id": &owner},
                doc! {"$set":{
                    "profile_config.quick_access": &expected, "profile_config.future_setting":"keep"
                }},
            )
            .await
            .unwrap();
        let filters: ServiceViewPreferences = serde_json::from_value(serde_json::json!({
        "search":"$literal", "organization_ids":[], "service_group_ids":[], "source":"all", "state":"all", "service_type":"all", "show_auto_connected":false
    })).unwrap();
        preferences::save_service_views(
            &db,
            &owner,
            ServiceViewsPreferences {
                views: vec![SavedServiceView {
                    id: "one".into(),
                    name: "One".into(),
                    filters: filters.clone(),
                }],
                default_id: Some("one".into()),
            },
        )
        .await
        .unwrap();
        preferences::save_services_view(&db, &owner, filters)
            .await
            .unwrap();
        analytics_consent_service::set(&db, &owner, false)
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let _ = crate::handlers::users::complete_onboarding(
            axum::extract::State(state),
            crate::test_utils::test_auth_user(&owner),
            axum::Json(crate::handlers::users::CompleteOnboardingRequest {
                key: "ai_services".into(),
            }),
        )
        .await
        .unwrap();
        let row = db
            .collection::<Document>(USERS)
            .find_one(doc! {"_id":&owner})
            .await
            .unwrap()
            .unwrap();
        let profile = row.get_document("profile_config").unwrap();
        assert_eq!(profile.get_document("quick_access").unwrap(), &expected);
        assert_eq!(profile.get_str("future_setting").unwrap(), "keep");
        db.drop().await.unwrap();
    }
}

#[cfg(test)]
mod mixed_version_quick_access_tests {
    use super::*;
    use crate::test_utils::*;
    use mongodb::bson::{self, Document, doc};

    #[tokio::test]
    async fn m2622_08_partial_read_refuses_replacement_preserves_raw_unknowns_and_allows_reset() {
        let db = connect_test_database("quick_access_mixed_version")
            .await
            .expect("MongoDB required");
        let id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&id, crate::models::user::UserType::Person))
            .await
            .unwrap();
        let raw = doc! { "items": [
            { "kind": "destination", "id": "plugins" },
            { "kind": "destination", "id": "future_destination" },
            { "kind": "future_workflow", "id": "opaque", "future_config": { "preserve": true } }
        ] };
        let bytes = bson::to_vec(&raw).unwrap();
        db.collection::<Document>(USERS)
            .update_one(
                doc! {"_id": &id},
                doc! {"$set":{"profile_config.quick_access": &raw}},
            )
            .await
            .unwrap();
        // Actual model serde is intentionally tolerant; it silently hides both
        // future entries, so the HTTP flag must be grounded in raw BSON.
        let typed = db
            .collection::<User>(USERS)
            .find_one(doc! {"_id": &id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(typed.profile_config.quick_access.unwrap().items.len(), 1);
        let state = test_app_state(db.clone());
        let Json(read) = get_quick_access(State(state.clone()), test_auth_user(&id))
            .await
            .unwrap();
        assert_eq!(read.items.len(), 1);
        assert_eq!(
            serde_json::to_value(&read).unwrap()["has_unsupported_entries"],
            true
        );
        let result = save_quick_access(
            State(state.clone()),
            test_auth_user(&id),
            Json(SaveQuickAccessRequest { items: vec![] }),
        )
        .await;
        assert!(matches!(result, Err(AppError::Conflict(_))));
        let stored = db
            .collection::<Document>(USERS)
            .find_one(doc! {"_id": &id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            bson::to_vec(
                stored
                    .get_document("profile_config")
                    .unwrap()
                    .get_document("quick_access")
                    .unwrap()
            )
            .unwrap(),
            bytes
        );
        let Json(reset) = reset_quick_access(State(state.clone()), test_auth_user(&id))
            .await
            .unwrap();
        assert!(!reset.customized);
        assert_eq!(
            serde_json::to_value(&reset).unwrap()["has_unsupported_entries"],
            false
        );
        let Json(saved) = save_quick_access(
            State(state.clone()),
            test_auth_user(&id),
            Json(SaveQuickAccessRequest { items: vec![] }),
        )
        .await
        .unwrap();
        assert!(saved.customized);
        db.drop().await.unwrap();
    }
}

//! Central admin billing surface: environment mirror, global defaults,
//! cached rates, and every billed service's effective prices with sources.
//! Reads are admin/operator; writes are admin-only.

use crate::services::billing::config::{
    self, BillingConfigSource, EffectiveServiceBilling, GlobalBillingPatch, ResolverEnv,
};
use crate::services::{
    audit_service::AuditActor,
    billing::{model_resolution, sandbox_usage::summary},
    platform_model_execution::{self, PendingPage},
};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    handlers::admin_helpers::{require_admin, require_admin_or_operator},
    mw::auth::AuthUser,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};

pub(crate) async fn sandbox_usage_summary(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<summary::Query>,
) -> AppResult<Json<summary::Summary>> {
    crate::mw::auth::require_first_party_human(&auth)?;
    require_admin_or_operator(&state, &auth, "admin.billing.sandbox_usage.summary").await?;
    Ok(Json(summary::read(&state.db, query).await?))
}

#[derive(Deserialize, utoipa::IntoParams)]
pub struct ModelAttemptQuery {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

#[utoipa::path(get,path="/api/v1/admin/billing/model-attempts",tag="Admin",params(ModelAttemptQuery),responses((status=200,body=PendingPage)),security(("bearer_auth"=[])))]
pub async fn list_model_attempts(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ModelAttemptQuery>,
) -> AppResult<Json<PendingPage>> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    require_admin_or_operator(&state, &auth, "admin.billing.model_attempts.read").await?;
    Ok(Json(
        platform_model_execution::list_pending(
            &state.db,
            query.limit.unwrap_or(20),
            query.cursor.as_deref(),
        )
        .await?,
    ))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteOffModelAttempt {
    pub reason: String,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct ModelWriteOffResponse {
    pub attempt_id: String,
    pub held_credits: String,
}

#[utoipa::path(post,path="/api/v1/admin/billing/model-attempts/{id}/write-off",tag="Admin",params(("id"=String,Path)),request_body=WriteOffModelAttempt,responses((status=200,body=ModelWriteOffResponse),(status=409,description="Attempt no longer eligible")),security(("bearer_auth"=[])))]
pub async fn write_off_model_attempt(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<WriteOffModelAttempt>,
) -> AppResult<Json<ModelWriteOffResponse>> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    require_admin(&state, &auth).await?;
    let held = model_resolution::write_off(
        &state.db,
        &id,
        &body.reason,
        &AuditActor::from_auth_user(&auth),
        state.audit_chain_hmac_key.as_slice(),
    )
    .await?;
    Ok(Json(ModelWriteOffResponse {
        attempt_id: id,
        held_credits: held.to_string(),
    }))
}

#[derive(Debug, Serialize)]
pub struct OverdraftCapResponse {
    /// Applied to newly provisioned wallets, top-up provisioning and backfill.
    pub effective: i64,
    pub source: BillingConfigSource,
    /// Stored global value; `None` falls back to the environment default.
    pub global: Option<i64>,
    pub env: i64,
}

#[derive(Debug, Serialize)]
pub struct BillingConfigResponse {
    pub billing_enabled: bool,
    pub lago_configured: bool,
    pub resale_enabled: bool,
    pub default_overdraft_cap_credits: OverdraftCapResponse,
    pub max_default_overdraft_cap_credits: i64,
    /// Read-only deployment values. Secrets are presence flags only.
    pub environment: Vec<ConfigValue>,
}

#[derive(Debug, Serialize)]
pub struct ConfigValue {
    pub key: &'static str,
    pub value: Option<String>,
    pub source: BillingConfigSource,
    pub secret_set: Option<bool>,
}

fn env_value(key: &'static str, value: Option<String>) -> ConfigValue {
    ConfigValue {
        key,
        value,
        source: BillingConfigSource::Env,
        secret_set: None,
    }
}

fn env_secret(key: &'static str, set: bool) -> ConfigValue {
    ConfigValue {
        key,
        value: None,
        source: BillingConfigSource::Env,
        secret_set: Some(set),
    }
}

fn config_response(
    state: &AppState,
    global: Option<&crate::models::platform_settings::BillingSettings>,
) -> BillingConfigResponse {
    let c = &state.config;
    let env_cap = c.billing_default_overdraft_cap_credits;
    let (effective, source) = config::effective_overdraft_cap(global, env_cap);
    BillingConfigResponse {
        billing_enabled: state.billing.billing_enabled(),
        lago_configured: state.billing.lago_configured(),
        resale_enabled: state.billing.resale_enabled(),
        default_overdraft_cap_credits: OverdraftCapResponse {
            effective,
            source,
            global: global.and_then(|g| g.default_overdraft_cap_credits),
            env: env_cap,
        },
        max_default_overdraft_cap_credits: config::MAX_DEFAULT_OVERDRAFT_CAP_CREDITS,
        environment: vec![
            env_value("BILLING_ENABLED", Some(c.billing_enabled.to_string())),
            env_value(
                "BILLING_RESALE_ENABLED",
                Some(c.billing_resale_enabled.to_string()),
            ),
            env_value("LAGO_API_URL", c.lago_api_url.clone()),
            env_value("LAGO_PLAN_CODE", Some(c.lago_plan_code.clone())),
            env_value(
                "LAGO_PAYMENT_PROVIDER_CODE",
                c.lago_payment_provider_code.clone(),
            ),
            env_value(
                "BILLING_RECONCILE_INTERVAL_SECS",
                Some(c.billing_reconcile_interval_secs.to_string()),
            ),
            env_value(
                "BILLING_RATE_CACHE_TTL_SECS",
                Some(c.billing_rate_cache_ttl_secs.to_string()),
            ),
            env_value(
                "BILLING_RESERVATION_ABANDON_SECS",
                Some(c.billing_reservation_abandon_secs.to_string()),
            ),
            env_value(
                "BILLING_DEFAULT_OVERDRAFT_CAP_CREDITS",
                Some(env_cap.to_string()),
            ),
            env_value(
                "BILLING_FAIL_CLOSED",
                Some(c.billing_fail_closed.to_string()),
            ),
            env_value(
                "BILLING_EXACT_CUTOVER_DRAINED",
                Some(c.billing_exact_cutover_drained.to_string()),
            ),
            env_secret("LAGO_API_KEY", c.lago_api_key.is_some()),
            env_secret("LAGO_WEBHOOK_SECRET", c.lago_webhook_secret.is_some()),
            env_secret(
                "BILLING_LEDGER_HMAC_KEY",
                c.billing_ledger_hmac_key.is_some(),
            ),
        ],
    }
}

/// GET /api/v1/admin/billing/config
pub async fn get_config(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<BillingConfigResponse>> {
    require_admin_or_operator(&state, &auth, "admin.billing.config").await?;
    let global = config::load_settings(&state.db).await?;
    Ok(Json(config_response(&state, global.as_ref())))
}

/// Per-field patch: an absent field keeps its value, `null` clears it to the
/// environment default, a number sets it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateBillingConfigRequest {
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub default_overdraft_cap_credits: Option<Option<i64>>,
}

/// PUT /api/v1/admin/billing/config
pub async fn put_config(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(input): Json<UpdateBillingConfigRequest>,
) -> AppResult<Json<BillingConfigResponse>> {
    require_admin(&state, &auth).await?;
    let patch = GlobalBillingPatch {
        default_overdraft_cap_credits: input.default_overdraft_cap_credits,
    };
    let saved = config::update_global_defaults(
        &state.db,
        &patch,
        &crate::services::audit_service::AuditActor::from_auth_user(&auth),
        state.audit_chain_hmac_key.as_slice(),
    )
    .await?;
    Ok(Json(config_response(&state, Some(&saved))))
}

#[derive(Debug, Serialize)]
pub struct BillingRateResponse {
    pub id: String,
    pub lago_metric_code: String,
    pub model: Option<String>,
    /// Exact decimal credits per unit.
    pub credits_per_unit: String,
    pub synced_at: chrono::DateTime<chrono::Utc>,
    pub stale_after: chrono::DateTime<chrono::Utc>,
    pub stale: bool,
    pub retired_at: Option<chrono::DateTime<chrono::Utc>>,
}

fn rate_ttl_secs(state: &AppState) -> AppResult<i64> {
    i64::try_from(state.config.billing_rate_cache_ttl_secs).map_err(|_| {
        crate::errors::AppError::Internal("billing rate cache TTL is too large".into())
    })
}

/// GET /api/v1/admin/billing/rates
pub async fn get_rates(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<Vec<BillingRateResponse>>> {
    require_admin_or_operator(&state, &auth, "admin.billing.rates").await?;
    let ttl = chrono::Duration::seconds(rate_ttl_secs(&state)?);
    let now = chrono::Utc::now();
    let rows = config::load_rates(&state.db).await?;
    rows.into_iter()
        .map(|r| {
            let pico = crate::services::billing::amounts::rate_pico(
                r.credits_per_unit_pico,
                r.credits_per_unit_micros,
            );
            let credits = crate::models::credits::Credits::from_pico(pico).map_err(|_| {
                crate::errors::AppError::Internal("cached rate is out of range".into())
            })?;
            Ok(BillingRateResponse {
                id: r.id,
                lago_metric_code: r.lago_metric_code,
                model: r.model,
                credits_per_unit: credits.to_string(),
                synced_at: r.synced_at,
                stale_after: r.synced_at + ttl,
                stale: r.synced_at + ttl < now,
                retired_at: r.retired_at,
            })
        })
        .collect::<AppResult<Vec<_>>>()
        .map(Json)
}

#[derive(Debug, Serialize)]
pub struct BillingServiceResponse {
    pub id: String,
    pub slug: String,
    pub name: String,
    pub is_active: bool,
    /// Unit used by allowances and catalog summaries.
    pub effective_metric: crate::models::service_billing::BillingMetric,
    pub allowance_metrics: Vec<crate::models::service_billing::BillingMetric>,
    pub effective: EffectiveServiceBilling,
}

fn service_rows(
    state: &AppState,
    services: &[crate::models::downstream_service::DownstreamService],
    rates: &std::collections::HashMap<String, crate::models::billing_rate_cache::BillingRateCache>,
    model_tariffs: &[crate::models::platform_model_tariff::ModelTariff],
) -> AppResult<Vec<BillingServiceResponse>> {
    let env = ResolverEnv {
        model_tariffs,
        billing_enabled: state.billing.billing_enabled(),
        resale_enabled: state.billing.resale_enabled(),
        rate_ttl_secs: rate_ttl_secs(state)?,
        now: chrono::Utc::now(),
        rates,
    };
    Ok(services
        .iter()
        .map(|s| BillingServiceResponse {
            id: s.id.clone(),
            slug: s.slug.clone(),
            name: s.name.clone(),
            is_active: s.is_active,
            effective_metric:
                crate::services::billing::metric_resolution::effective_platform_metric(s),
            allowance_metrics: crate::services::billing::metric_resolution::allowance_metrics(s),
            effective: config::resolve_service_billing(&env, s),
        })
        .collect())
}

async fn service_row(state: &AppState, id: &str) -> AppResult<BillingServiceResponse> {
    let service = config::load_service(&state.db, id)
        .await?
        .ok_or_else(|| crate::errors::AppError::NotFound("service not found".into()))?;
    let services = [service];
    let rates = config::load_rates_for(&state.db, &services).await?;
    let model_tariffs =
        crate::services::billing::model_tariffs::load_for(&state.db, &services).await?;
    Ok(service_rows(state, &services, &rates, &model_tariffs)?.remove(0))
}

/// GET /api/v1/admin/billing/overview
pub async fn get_overview(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<Vec<BillingServiceResponse>>> {
    require_admin_or_operator(&state, &auth, "admin.billing.overview").await?;
    let services = config::load_billed_services(&state.db).await?;
    let rates = config::load_rates_for(&state.db, &services).await?;
    let model_tariffs =
        crate::services::billing::model_tariffs::load_for(&state.db, &services).await?;
    Ok(Json(service_rows(
        &state,
        &services,
        &rates,
        &model_tariffs,
    )?))
}

/// GET /api/v1/admin/billing/services/{id}
pub async fn get_service(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<BillingServiceResponse>> {
    require_admin_or_operator(&state, &auth, "admin.billing.service").await?;
    Ok(Json(service_row(&state, &id).await?))
}

#[derive(Debug, Serialize)]
pub struct ResyncResponse {
    pub synced: bool,
    pub service: BillingServiceResponse,
}

/// POST /api/v1/admin/billing/services/{id}/resync
pub async fn resync_service(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<ResyncResponse>> {
    require_admin(&state, &auth).await?;
    let outcome = config::resync_service(
        &state.db,
        &state.billing,
        &crate::services::audit_service::AuditActor::from_auth_user(&auth),
        &id,
    )
    .await?;
    let services = [outcome.service];
    let rates = config::load_rates_for(&state.db, &services).await?;
    let model_tariffs =
        crate::services::billing::model_tariffs::load_for(&state.db, &services).await?;
    Ok(Json(ResyncResponse {
        synced: outcome.synced,
        service: service_rows(&state, &services, &rates, &model_tariffs)?.remove(0),
    }))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BillingOnlyRequest {
    billing: crate::handlers::services::BillingUpdate,
}

/// PUT /api/v1/admin/billing/services/{id}
///
/// Billing-only writes share `PUT /services/{id}`'s write path and audit.
pub async fn update_service_billing(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: crate::telemetry::TelemetryContext,
    Path(service_id): Path<String>,
    Json(body): Json<BillingOnlyRequest>,
) -> AppResult<Json<BillingServiceResponse>> {
    require_admin(&state, &auth_user).await?;
    let body = crate::handlers::services::UpdateServiceRequest::billing_only(body.billing);
    let _service = Box::pin(crate::handlers::services::update_service_inner(
        state.clone(),
        auth_user,
        tele,
        service_id.clone(),
        body,
    ))
    .await?;
    Ok(Json(service_row(&state, &service_id).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StripeEnrollmentRequest {
    owner_id: uuid::Uuid,
    stripe_customer_id: String,
}

pub async fn enroll_stripe_wallet(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(input): Json<StripeEnrollmentRequest>,
) -> AppResult<StatusCode> {
    require_admin(&state, &auth).await?;
    state
        .billing
        .enroll_stripe_wallet(
            &input.owner_id.to_string(),
            &input.stripe_customer_id,
            &crate::services::audit_service::AuditActor::from_auth_user(&auth),
            state.audit_chain_hmac_key.as_slice(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub struct StripeReversalResponse {
    provider_id: String,
    status: String,
    amount_minor: i64,
    decision: Option<StripeReversalDecisionResponse>,
    finance_correction_required: bool,
    finance_correction: Option<StripeFinanceCorrectionResponse>,
}

#[derive(Serialize)]
pub struct StripeFinanceCorrectionResponse {
    reference: String,
    acknowledged_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize)]
pub struct StripeReversalDecisionResponse {
    decision_id: String,
    action: crate::models::billing_topup_session::StripeReversalAction,
    credits: i64,
    reason: String,
    state: crate::models::billing_topup_session::StripeReversalState,
    lago_void_transaction_id: Option<String>,
}

pub async fn list_stripe_reversals(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(purchase_id): Path<String>,
) -> AppResult<Json<Vec<StripeReversalResponse>>> {
    require_admin(&state, &auth).await?;
    let events = state.billing.stripe_reversals(&purchase_id).await?;
    Ok(Json(
        events
            .into_iter()
            .map(|event| StripeReversalResponse {
                finance_correction_required:
                    crate::services::billing::purchases::reversals::requires_finance_correction(
                        &event,
                    ),
                finance_correction: event.finance_correction.map(|correction| {
                    StripeFinanceCorrectionResponse {
                        reference: correction.reference,
                        acknowledged_at: correction.acknowledged_at,
                    }
                }),
                provider_id: event.provider_id,
                status: event.status,
                amount_minor: event.amount_minor,
                decision: event
                    .decision
                    .map(|decision| StripeReversalDecisionResponse {
                        decision_id: decision.decision_id,
                        action: decision.action,
                        credits: decision.credits,
                        reason: decision.reason,
                        state: decision.state,
                        lago_void_transaction_id: decision.lago_void_transaction_id,
                    }),
            })
            .collect(),
    ))
}

pub async fn acknowledge_stripe_finance_correction(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((purchase_id, provider_id)): Path<(String, String)>,
    Json(input): Json<crate::services::billing::purchases::reversals::FinanceCorrection>,
) -> AppResult<StatusCode> {
    require_admin(&state, &auth).await?;
    state
        .billing
        .acknowledge_stripe_finance_correction(
            &purchase_id,
            &provider_id,
            input,
            &crate::services::audit_service::AuditActor::from_auth_user(&auth),
            state.audit_chain_hmac_key.as_slice(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn resolve_stripe_reversal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((purchase_id, provider_id)): Path<(String, String)>,
    Json(input): Json<crate::services::billing::purchases::reversals::Resolution>,
) -> AppResult<StatusCode> {
    require_admin(&state, &auth).await?;
    state
        .billing
        .resolve_stripe_reversal(
            &purchase_id,
            &provider_id,
            input,
            &crate::services::audit_service::AuditActor::from_auth_user(&auth),
            state.audit_chain_hmac_key.as_slice(),
        )
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct FxRateResponse {
    pub id: String,
    pub base_currency: String,
    pub quote_currency: String,
    pub rate_decimal: String,
    pub effective_date: String,
    pub source: String,
    pub status: String,
    pub superseded_by_id: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}
impl From<crate::models::billing_fx::BillingFxRate> for FxRateResponse {
    fn from(r: crate::models::billing_fx::BillingFxRate) -> Self {
        Self {
            id: r.id,
            base_currency: r.base_currency,
            quote_currency: r.quote_currency,
            rate_decimal: r.rate.to_string(),
            effective_date: r.effective_date,
            source: r.source,
            status: r.status,
            superseded_by_id: r.superseded_by_id,
            created_at: r.created_at,
        }
    }
}
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct FxSupersedeResponse {
    pub superseded_rate_id: String,
    pub replacement_rate: FxRateResponse,
    pub affected_snapshot_invoice_ids: Vec<String>,
}
#[utoipa::path(get,path="/api/v1/admin/billing/fx-rates",tag="Admin",responses((status=200,body=Vec<FxRateResponse>)),security(("bearer_auth"=[])))]
pub async fn list_fx_rates(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<Vec<FxRateResponse>>> {
    require_admin(&state, &auth).await?;
    Ok(Json(
        crate::services::billing::invoice_fx::list(&state.db)
            .await?
            .into_iter()
            .map(Into::into)
            .collect(),
    ))
}
#[utoipa::path(post,path="/api/v1/admin/billing/fx-rates",tag="Admin",request_body=crate::services::billing::invoice_fx::CreateRate,responses((status=201,body=FxRateResponse)),security(("bearer_auth"=[])))]
pub async fn create_fx_rate(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<crate::services::billing::invoice_fx::CreateRate>,
) -> AppResult<(StatusCode, Json<FxRateResponse>)> {
    require_admin(&state, &auth).await?;
    let value = crate::services::billing::invoice_fx::create(
        &state.db,
        body,
        &crate::services::audit_service::AuditActor::from_auth_user(&auth),
        state.audit_chain_hmac_key.as_slice(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(value.into())))
}
#[utoipa::path(post,path="/api/v1/admin/billing/fx-rates/{id}/supersede",tag="Admin",params(("id"=String,Path)),request_body=crate::services::billing::invoice_fx::SupersedeRate,responses((status=200,body=FxSupersedeResponse)),security(("bearer_auth"=[])))]
pub async fn supersede_fx_rate(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<crate::services::billing::invoice_fx::SupersedeRate>,
) -> AppResult<Json<FxSupersedeResponse>> {
    require_admin(&state, &auth).await?;
    let r = crate::services::billing::invoice_fx::supersede(
        &state.db,
        &id,
        body,
        &crate::services::audit_service::AuditActor::from_auth_user(&auth),
        state.audit_chain_hmac_key.as_slice(),
    )
    .await?;
    Ok(Json(FxSupersedeResponse {
        superseded_rate_id: r.superseded_rate_id,
        replacement_rate: r.replacement_rate.into(),
        affected_snapshot_invoice_ids: r.affected_snapshot_invoice_ids,
    }))
}
#[utoipa::path(post,path="/api/v1/admin/billing/fx-snapshots/rederive",tag="Admin",request_body=crate::services::billing::invoice_fx::Rederive,responses((status=200,body=Vec<String>)),security(("bearer_auth"=[])))]
pub async fn rederive_fx(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<crate::services::billing::invoice_fx::Rederive>,
) -> AppResult<Json<Vec<String>>> {
    require_admin(&state, &auth).await?;
    let lago = state
        .billing
        .lago_client()
        .ok_or_else(|| crate::errors::AppError::BillingNotConfigured("Lago unavailable".into()))?;
    Ok(Json(
        crate::services::billing::invoice_fx::rederive(
            &state.db,
            lago.as_ref(),
            &state.config,
            body,
            &crate::services::audit_service::AuditActor::from_auth_user(&auth),
            state.audit_chain_hmac_key.as_slice(),
        )
        .await?,
    ))
}

#[utoipa::path(post,path="/api/v1/admin/billing/profiles/{owner_id}/release-tax-guard",tag="Admin",params(("owner_id"=String,Path)),request_body=crate::services::billing::profile::ReleaseTaxGuard,responses((status=204,description="Hold released for guarded retry")),security(("bearer_auth"=[])))]
pub async fn release_profile_tax_guard(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(owner): Path<String>,
    Json(body): Json<crate::services::billing::profile::ReleaseTaxGuard>,
) -> AppResult<StatusCode> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    require_admin(&state, &auth).await?;
    crate::services::billing::profile::release_tax_guard(
        &state.db,
        &owner,
        body,
        &crate::services::audit_service::AuditActor::from_auth_user(&auth),
        state.audit_chain_hmac_key.as_slice(),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(post,path="/api/v1/admin/billing/country-tax/{owner_id}/reverify",tag="Admin",params(("owner_id"=String,Path)),request_body=crate::services::billing::country_tax::ReverifyCountryTax,responses((status=204,description="Country tax re-verification requested")),security(("bearer_auth"=[])))]
pub async fn reverify_country_tax(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(owner): Path<String>,
    Json(body): Json<crate::services::billing::country_tax::ReverifyCountryTax>,
) -> AppResult<StatusCode> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    require_admin(&state, &auth).await?;
    let lago = state
        .billing
        .lago_client()
        .ok_or_else(|| AppError::BillingNotConfigured("Lago client is not configured".into()))?;
    crate::services::billing::country_tax::reverify(
        &state.db,
        lago.as_ref(),
        &owner,
        body,
        crate::services::billing::country_tax::ReverifyContext {
            actor: &crate::services::audit_service::AuditActor::from_auth_user(&auth),
            key: state.audit_chain_hmac_key.as_slice(),
            policy: &state.config.billing_country_tax,
            ttl: state.config.billing_rate_cache_ttl_secs,
        },
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

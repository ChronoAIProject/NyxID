use crate::{
    AppState,
    errors::AppResult,
    mw::auth::AuthUser,
    services::{audit_service::AuditActor, skill_template_catalog_service as catalog},
};
use axum::{
    Json,
    extract::{ConnectInfo, Path, Query, State},
    http::{HeaderMap, header},
};
use serde::Deserialize;
use serde_json::Value;

pub async fn person_list(
    State(state): State<AppState>,
    auth: AuthUser,
) -> AppResult<Json<Vec<catalog::CardView>>> {
    super::login_client_context::require_first_party_human(&auth)?;
    crate::services::assistant_nyxagent::require_enabled(&state.db, &auth.user_id.to_string())
        .await?;
    Ok(Json(catalog::list(&state.db).await?))
}

pub async fn public_list(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
) -> AppResult<impl axum::response::IntoResponse> {
    // Share the existing public-request IP budget and trusted-proxy attribution.
    crate::mw::rate_limit::enforce_public_ip_rate_limit(
        &state.public_proxy_limiter,
        &headers,
        Some(peer),
        &state.config.trusted_proxy_ips,
        "/api/v1/public/skill-templates",
    )
    .await?;
    let cards: Vec<catalog::PublicCardView> = catalog::list(&state.db)
        .await?
        .into_iter()
        .map(Into::into)
        .collect();
    Ok((
        axum::Extension(crate::mw::security_headers::SharedCacheAllowed),
        [(header::CACHE_CONTROL, "public, max-age=60")],
        Json(cards),
    ))
}

async fn admin(state: &AppState, auth: &AuthUser, write: bool) -> AppResult<()> {
    super::login_client_context::require_first_party_human(auth)?;
    super::admin_helpers::require_admin(state, auth).await?;
    if write {
        crate::services::security_readiness_service::require_serving(&state.db, catalog::READINESS)
            .await?;
    }
    Ok(())
}
pub async fn list(State(state): State<AppState>, auth: AuthUser) -> AppResult<Json<Value>> {
    admin(&state, &auth, false).await?;
    Ok(Json(catalog::admin::list(&state.db).await?))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewQuery {
    kind: String,
    id: String,
    version: String,
}
pub async fn preview(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(slug): Path<String>,
    Query(query): Query<PreviewQuery>,
) -> AppResult<Json<Value>> {
    admin(&state, &auth, false).await?;
    Ok(Json(
        catalog::admin::source_preview(
            &state.db,
            &slug,
            catalog::admin::BindingInput {
                kind: query.kind,
                id: query.id,
                version: query.version,
            },
        )
        .await?,
    ))
}
pub async fn set(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(slug): Path<String>,
    Json(request): Json<catalog::admin::Update>,
) -> AppResult<Json<Value>> {
    admin(&state, &auth, true).await?;
    Ok(Json(
        catalog::admin::set(
            &state.db,
            &slug,
            &AuditActor::from_auth_user(&auth),
            request,
        )
        .await?,
    ))
}
pub async fn publish(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(slug): Path<String>,
    Json(request): Json<catalog::admin::Publish>,
) -> AppResult<Json<Value>> {
    admin(&state, &auth, true).await?;
    Ok(Json(
        catalog::admin::publish(
            &state.db,
            &slug,
            &AuditActor::from_auth_user(&auth),
            request,
        )
        .await?,
    ))
}
pub async fn reconcile(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(request): Json<catalog::admin::Reconcile>,
) -> AppResult<Json<Value>> {
    admin(&state, &auth, true).await?;
    let slug = request.slug.clone();
    let result = catalog::admin::reconcile_now(&state.db, request).await?;
    let _ = crate::services::audit_service::log_actor_event(
        state.db.clone(),
        &AuditActor::from_auth_user(&auth),
        "assistant_skill_template_reconciled",
        Some(serde_json::json!({"slug":slug})),
    )
    .await;
    Ok(Json(result))
}

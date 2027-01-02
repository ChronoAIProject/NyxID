use super::billing_offers::Admin;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        billing_target::BillingTargetKind,
        credit_refill::{CreditRefill, RefillMode, RefillState},
        credits::Credits,
    },
    services::billing::{
        offers::admin::{Page, timestamp},
        refills::{self, CreateRefill},
    },
};
use axum::{
    Json, Router,
    extract::{
        FromRequestParts, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::request::Parts,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/credits/refills", get(list_refills).post(create_refill))
        .route("/credits/refills/{id}", get(get_refill))
        .route("/credits/refills/{id}/confirm", post(confirm_refill))
        .route("/credits/refills/{id}/stop", post(stop_refill))
}

pub(crate) struct RefillAdmin(Admin);

impl FromRequestParts<AppState> for RefillAdmin {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> AppResult<Self> {
        let admin = Admin::from_request_parts(parts, state).await?;
        refills::require_ready(&state.db).await?;
        Ok(Self(admin))
    }
}

fn invalid<E>(_: E) -> AppError {
    AppError::ValidationError("Invalid credit refill request".into())
}

fn id(raw: String) -> AppResult<String> {
    Ok(Uuid::parse_str(&raw).map_err(invalid)?.to_string())
}

// A flattened map rejects positional JSON arrays, including [] for an empty command.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RefillBody<T> {
    #[serde(flatten)]
    fields: T,
}

#[derive(Serialize, ToSchema)]
pub struct RefillJob {
    id: String,
    created_by: String,
    created_at: String,
    confirmed_at: Option<String>,
    schedule_id: String,
    mode: RefillMode,
    target_kind: BillingTargetKind,
    target_user_ids: Vec<String>,
    target_org_ids: Vec<String>,
    target_group_ids: Vec<String>,
    state: RefillState,
    people: i64,
    missing: i64,
    nothing: i64,
    maximum: Credits,
    processed: i64,
    skipped: i64,
    issued: Credits,
    confirm_by: Option<String>,
}

impl From<CreditRefill> for RefillJob {
    fn from(job: CreditRefill) -> Self {
        Self {
            id: job.id,
            created_by: job.created_by,
            created_at: timestamp(job.created_at),
            confirmed_at: job.confirmed_at.map(timestamp),
            schedule_id: job.schedule_id,
            mode: job.mode,
            target_kind: job.target_kind,
            target_user_ids: job.target_user_ids,
            target_org_ids: job.target_org_ids,
            target_group_ids: job.target_group_ids,
            state: job.state,
            people: job.people,
            missing: job.missing,
            nothing: job.nothing,
            maximum: job.maximum,
            processed: job.processed,
            skipped: job.skipped,
            issued: job.issued,
            confirm_by: job.confirm_by.map(timestamp),
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct RefillJobs {
    items: Vec<RefillJob>,
    next: Option<String>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RefillCommand {}

#[utoipa::path(
    get, path = "/api/v1/admin/credits/refills", tag = "Billing",
    params(("after" = Option<String>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = RefillJobs)),
    security(("session_cookie" = []))
)]
pub(crate) async fn list_refills(
    _: RefillAdmin,
    State(state): State<AppState>,
    query: Result<Query<Page>, QueryRejection>,
) -> AppResult<Json<RefillJobs>> {
    let Query(page) = query.map_err(invalid)?;
    let (items, next) = refills::list(&state.db, page).await?;
    Ok(Json(RefillJobs {
        items: items.into_iter().map(Into::into).collect(),
        next,
    }))
}

#[utoipa::path(
    post, path = "/api/v1/admin/credits/refills", tag = "Billing",
    request_body = CreateRefill,
    responses((status = 200, body = RefillJob)),
    security(("session_cookie" = []))
)]
pub(crate) async fn create_refill(
    RefillAdmin(Admin(actor)): RefillAdmin,
    State(state): State<AppState>,
    body: Result<Json<RefillBody<CreateRefill>>, JsonRejection>,
) -> AppResult<Json<RefillJob>> {
    Ok(Json(
        refills::create(&state.db, &actor, body.map_err(invalid)?.0.fields)
            .await?
            .into(),
    ))
}

#[utoipa::path(
    get, path = "/api/v1/admin/credits/refills/{id}", tag = "Billing",
    params(("id" = String, Path)),
    responses((status = 200, body = RefillJob)),
    security(("session_cookie" = []))
)]
pub(crate) async fn get_refill(
    _: RefillAdmin,
    State(state): State<AppState>,
    Path(raw): Path<String>,
) -> AppResult<Json<RefillJob>> {
    Ok(Json(refills::get(&state.db, &id(raw)?).await?.into()))
}

#[utoipa::path(
    post, path = "/api/v1/admin/credits/refills/{id}/confirm", tag = "Billing",
    params(("id" = String, Path)),
    request_body = RefillCommand,
    responses((status = 200, body = RefillJob)),
    security(("session_cookie" = []))
)]
pub(crate) async fn confirm_refill(
    RefillAdmin(Admin(actor)): RefillAdmin,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    body: Result<Json<RefillBody<RefillCommand>>, JsonRejection>,
) -> AppResult<Json<RefillJob>> {
    let Json(RefillBody {
        fields: RefillCommand {},
    }) = body.map_err(invalid)?;
    Ok(Json(
        refills::confirm(&state.db, &actor, &id(raw)?).await?.into(),
    ))
}

#[utoipa::path(
    post, path = "/api/v1/admin/credits/refills/{id}/stop", tag = "Billing",
    params(("id" = String, Path)),
    request_body = RefillCommand,
    responses((status = 200, body = RefillJob)),
    security(("session_cookie" = []))
)]
pub(crate) async fn stop_refill(
    RefillAdmin(Admin(actor)): RefillAdmin,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    body: Result<Json<RefillBody<RefillCommand>>, JsonRejection>,
) -> AppResult<Json<RefillJob>> {
    let Json(RefillBody {
        fields: RefillCommand {},
    }) = body.map_err(invalid)?;
    Ok(Json(
        refills::stop(&state.db, &actor, &id(raw)?).await?.into(),
    ))
}

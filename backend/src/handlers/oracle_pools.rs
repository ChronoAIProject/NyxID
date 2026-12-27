//! Oracle pool management endpoints (`/api/v1/oracle/pools`).
//!
//! Consumer-authenticated (JWT or API key). The worker-facing endpoints
//! live in `handlers::oracle_worker` behind the pool worker token.

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::oracle_pool::{OraclePool, OraclePoolVisibility};
use crate::mw::auth::AuthUser;
use crate::services::oracle_task_service::WORKER_RECENT_SECS;
use crate::services::{audit_service, oracle_pool_service, oracle_worker_service, org_service};

#[derive(Deserialize)]
pub struct CreateOraclePoolRequest {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    /// "private" (default) | "org" | "platform"
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub chatgpt_project_url: Option<String>,
    #[serde(default)]
    pub default_model_label: Option<String>,
    #[serde(default)]
    pub require_model_match: Option<bool>,
    pub allow_extract: Option<bool>,
    #[serde(default)]
    pub max_workers: Option<u32>,
    #[serde(default)]
    pub max_queue_length: Option<u32>,
    #[serde(default)]
    pub per_user_max_inflight: Option<u32>,
    #[serde(default)]
    pub task_timeout_secs: Option<u64>,
    /// Create the pool under this org (caller must be an org admin).
    #[serde(default)]
    pub target_org_id: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateOraclePoolRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub visibility: Option<String>,
    #[serde(default)]
    pub chatgpt_project_url: Option<String>,
    #[serde(default)]
    pub default_model_label: Option<String>,
    #[serde(default)]
    pub require_model_match: Option<bool>,
    pub allow_extract: Option<bool>,
    #[serde(default)]
    pub max_workers: Option<u32>,
    #[serde(default)]
    pub max_queue_length: Option<u32>,
    #[serde(default)]
    pub per_user_max_inflight: Option<u32>,
    #[serde(default)]
    pub task_timeout_secs: Option<u64>,
    #[serde(default)]
    pub is_active: Option<bool>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OraclePoolInfo {
    pub id: String,
    pub slug: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub visibility: String,
    pub owner_user_id: String,
    /// True when the caller may manage this pool.
    pub can_manage: bool,
    pub can_enroll: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chatgpt_project_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model_label: Option<String>,
    pub require_model_match: bool,
    pub allow_extract: bool,
    pub max_workers: u32,
    /// Workers whose heartbeat is within the pool-status recency window.
    pub online_workers: u32,
    pub max_queue_length: u32,
    pub per_user_max_inflight: u32,
    pub task_timeout_secs: u64,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Serialize)]
pub struct CreateOraclePoolResponse {
    #[serde(flatten)]
    pub pool: OraclePoolInfo,
    /// Shown exactly once; only the SHA-256 hash is stored.
    pub worker_token: String,
}

#[derive(Serialize)]
pub struct RotateTokenResponse {
    pub id: String,
    pub slug: String,
    /// Shown exactly once; all worker tabs must be re-paired.
    pub worker_token: String,
}

#[derive(Serialize)]
pub struct ListOraclePoolsResponse {
    pub pools: Vec<OraclePoolInfo>,
}

fn parse_visibility(value: &str) -> AppResult<OraclePoolVisibility> {
    match value {
        "private" => Ok(OraclePoolVisibility::Private),
        "org" => Ok(OraclePoolVisibility::Org),
        "platform" => Ok(OraclePoolVisibility::Platform),
        other => Err(AppError::ValidationError(format!(
            "visibility must be private|org|platform, got '{other}'"
        ))),
    }
}

fn pool_info(
    pool: &OraclePool,
    can_manage: bool,
    can_enroll: bool,
    online_workers: u32,
) -> OraclePoolInfo {
    OraclePoolInfo {
        id: pool.id.clone(),
        slug: pool.slug.clone(),
        name: pool.name.clone(),
        description: pool.description.clone(),
        visibility: pool.visibility.as_str().to_string(),
        owner_user_id: pool.user_id.clone(),
        can_manage,
        can_enroll,
        chatgpt_project_url: pool.chatgpt_project_url.clone(),
        default_model_label: pool.default_model_label.clone(),
        require_model_match: pool.require_model_match,
        allow_extract: pool.allow_extract,
        max_workers: pool.max_workers,
        online_workers,
        max_queue_length: pool.max_queue_length,
        per_user_max_inflight: pool.per_user_max_inflight,
        task_timeout_secs: pool.task_timeout_secs,
        is_active: pool.is_active,
        created_at: pool.created_at.to_rfc3339(),
        updated_at: pool.updated_at.to_rfc3339(),
    }
}

async fn can_manage(state: &AppState, actor: &str, pool: &OraclePool) -> bool {
    oracle_pool_service::ensure_can_manage(&state.db, actor, pool)
        .await
        .is_ok()
}

pub async fn create_pool(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<CreateOraclePoolRequest>,
) -> AppResult<impl IntoResponse> {
    let actor = auth_user.user_id.to_string();
    let owner = match body.target_org_id.as_deref() {
        Some(org_id) => {
            let access = org_service::resolve_owner_access(&state.db, &actor, org_id).await?;
            if !access.can_write() {
                return Err(AppError::OrgRoleInsufficient(
                    "you must be an admin of the target org to create a pool under it".to_string(),
                ));
            }
            org_id.to_string()
        }
        None => actor.clone(),
    };

    let visibility = body
        .visibility
        .as_deref()
        .map(parse_visibility)
        .transpose()?;
    let (pool, worker_token) = oracle_pool_service::create_pool_for_manager(
        &state.db,
        &actor,
        &owner,
        oracle_pool_service::CreatePoolInput {
            slug: body.slug,
            name: body.name,
            description: body.description,
            visibility,
            chatgpt_project_url: body.chatgpt_project_url,
            default_model_label: body.default_model_label,
            require_model_match: body.require_model_match,
            allow_extract: body.allow_extract,
            max_workers: body.max_workers,
            max_queue_length: body.max_queue_length,
            per_user_max_inflight: body.per_user_max_inflight,
            task_timeout_secs: body.task_timeout_secs,
        },
    )
    .await?;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "oracle_pool_created",
        Some(serde_json::json!({
            "pool_id": &pool.id,
            "slug": &pool.slug,
            "visibility": pool.visibility.as_str(),
            "owner_user_id": &pool.user_id,
        })),
    );

    let info = pool_info(
        &pool,
        true,
        crate::services::oracle_worker_enrollment_service::can_enroll(&state.db, &actor, &pool)
            .await,
        oracle_worker_service::count_online_workers(&state.db, &pool.id, WORKER_RECENT_SECS)
            .await?,
    );
    Ok((
        StatusCode::CREATED,
        Json(CreateOraclePoolResponse {
            pool: info,
            worker_token,
        }),
    ))
}

pub async fn list_pools(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<ListOraclePoolsResponse>> {
    let actor = auth_user.user_id.to_string();
    let pools = oracle_pool_service::list_visible_pools(&state.db, &actor).await?;
    let pool_ids: Vec<String> = pools.iter().map(|pool| pool.id.clone()).collect();
    let online = oracle_worker_service::count_online_workers_by_pool(
        &state.db,
        &pool_ids,
        WORKER_RECENT_SECS,
    )
    .await?;
    let mut infos = Vec::with_capacity(pools.len());
    for pool in &pools {
        let manage = can_manage(&state, &actor, pool).await;
        infos.push(pool_info(
            pool,
            manage,
            crate::services::oracle_worker_enrollment_service::can_enroll(&state.db, &actor, pool)
                .await,
            online.get(&pool.id).copied().unwrap_or(0),
        ));
    }
    Ok(Json(ListOraclePoolsResponse { pools: infos }))
}

pub async fn get_pool(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id_or_slug): Path<String>,
) -> AppResult<Json<OraclePoolInfo>> {
    let actor = auth_user.user_id.to_string();
    let pool = oracle_pool_service::get_pool(&state.db, &id_or_slug).await?;
    oracle_pool_service::ensure_can_view(&state.db, &actor, &pool).await?;
    let manage = can_manage(&state, &actor, &pool).await;
    Ok(Json(pool_info(
        &pool,
        manage,
        crate::services::oracle_worker_enrollment_service::can_enroll(&state.db, &actor, &pool)
            .await,
        oracle_worker_service::count_online_workers(&state.db, &pool.id, WORKER_RECENT_SECS)
            .await?,
    )))
}

pub async fn update_pool(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id_or_slug): Path<String>,
    Json(body): Json<UpdateOraclePoolRequest>,
) -> AppResult<Json<OraclePoolInfo>> {
    let actor = auth_user.user_id.to_string();
    let visibility = body
        .visibility
        .as_deref()
        .map(parse_visibility)
        .transpose()?;
    let pool = oracle_pool_service::update_pool(
        &state.db,
        &actor,
        &id_or_slug,
        oracle_pool_service::UpdatePoolInput {
            name: body.name,
            description: body.description,
            visibility,
            chatgpt_project_url: body.chatgpt_project_url,
            default_model_label: body.default_model_label,
            require_model_match: body.require_model_match,
            allow_extract: body.allow_extract,
            max_workers: body.max_workers,
            max_queue_length: body.max_queue_length,
            per_user_max_inflight: body.per_user_max_inflight,
            task_timeout_secs: body.task_timeout_secs,
            is_active: body.is_active,
        },
    )
    .await?;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "oracle_pool_updated",
        Some(serde_json::json!({
            "pool_id": &pool.id,
            "slug": &pool.slug,
            "is_active": pool.is_active,
            "visibility": pool.visibility.as_str(),
        })),
    );

    Ok(Json(pool_info(
        &pool,
        true,
        crate::services::oracle_worker_enrollment_service::can_enroll(&state.db, &actor, &pool)
            .await,
        oracle_worker_service::count_online_workers(&state.db, &pool.id, WORKER_RECENT_SECS)
            .await?,
    )))
}

pub async fn rotate_token(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(id_or_slug): Path<String>,
) -> AppResult<Json<RotateTokenResponse>> {
    let actor = auth_user.user_id.to_string();
    let (pool, worker_token) =
        oracle_pool_service::rotate_worker_token(&state.db, &actor, &id_or_slug).await?;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "oracle_pool_token_rotated",
        Some(serde_json::json!({
            "pool_id": &pool.id,
            "slug": &pool.slug,
        })),
    );

    Ok(Json(RotateTokenResponse {
        id: pool.id,
        slug: pool.slug,
        worker_token,
    }))
}

#[derive(Deserialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TransferOraclePoolRequest {
    pub owner_user_id: String,
    #[serde(default)]
    pub rotate_worker_token: bool,
    pub visibility: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct TransferOraclePoolResponse {
    pub pool: OraclePoolInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worker_token: Option<String>,
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct DeleteOraclePoolResponse {
    pub id: String,
    pub slug: String,
    pub status: &'static str,
    pub cleanup: &'static str,
    pub deleted_at: String,
}

/// Transfer an Oracle pool between owners without replacing its identity.
/// Available in the first tagged release containing #1527/#1542. The body is
/// limited to 4096 bytes; every response uses Cache-Control: no-store.
#[utoipa::path(post, path = "/api/v1/oracle/pools/{id_or_slug}/transfer",
    params(("id_or_slug" = String, Path)), request_body = TransferOraclePoolRequest,
    responses((status = 200, body = TransferOraclePoolResponse, description = "Updated pool and optional one-time replacement worker token; Cache-Control: no-store"),
        (status = 400, description = "Invalid owner UUID or incompatible visibility"),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Active source and destination management required"),
        (status = 404, description = "Pool not found"),
        (status = 409, description = "Destination pool limit reached"),
        (status = 413, description = "Body exceeds 4096 bytes")),
    security(("bearer_auth" = [])), tag = "Oracle")]
pub async fn transfer_pool(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(pool): Path<String>,
    Json(body): Json<TransferOraclePoolRequest>,
) -> AppResult<impl IntoResponse> {
    let actor = audit_service::AuditActor::from_auth_user(&auth);
    let visibility = body
        .visibility
        .as_deref()
        .map(parse_visibility)
        .transpose()?;
    let outcome = oracle_pool_service::transfer_pool(
        &state.db,
        &actor,
        &pool,
        oracle_pool_service::TransferPoolInput {
            owner_user_id: body.owner_user_id,
            rotate_worker_token: body.rotate_worker_token,
            visibility,
        },
    )
    .await?;
    let info = pool_info(
        &outcome.pool,
        true,
        outcome.can_enroll,
        outcome.online_workers,
    );
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(TransferOraclePoolResponse {
            pool: info,
            worker_token: outcome.worker_token.map(|value| value.to_string()),
        }),
    ))
}

/// Logically delete an idle pool and schedule durable bounded physical cleanup.
/// Authorized retries return the same acknowledgement; cleanup: asynchronous
/// describes the policy and does not assert that physical cleanup has finished.
#[utoipa::path(delete, operation_id = "oracle_pools_delete_pool", path = "/api/v1/oracle/pools/{id_or_slug}",
    params(("id_or_slug" = String, Path)),
    responses((status = 200, body = DeleteOraclePoolResponse),
        (status = 401, description = "Authentication required"),
        (status = 403, description = "Active pool management required"),
        (status = 404, description = "Pool not found"),
        (status = 409, description = "oracle_pool_active_work: queued/dispatched tasks or queued/delivered commands")),
    security(("bearer_auth" = [])), tag = "Oracle")]
pub async fn delete_pool(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(pool): Path<String>,
) -> AppResult<Json<DeleteOraclePoolResponse>> {
    let actor = audit_service::AuditActor::from_auth_user(&auth);
    let result = oracle_pool_service::delete_pool(&state.db, &actor, &pool).await?;
    Ok(Json(DeleteOraclePoolResponse {
        id: result.id,
        slug: result.slug,
        status: "deleted",
        cleanup: "asynchronous",
        deleted_at: result.deleted_at.to_rfc3339(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_parsing() {
        assert!(matches!(
            parse_visibility("private"),
            Ok(OraclePoolVisibility::Private)
        ));
        assert!(matches!(
            parse_visibility("org"),
            Ok(OraclePoolVisibility::Org)
        ));
        assert!(matches!(
            parse_visibility("platform"),
            Ok(OraclePoolVisibility::Platform)
        ));
        assert!(parse_visibility("public").is_err());
        assert!(parse_visibility("").is_err());
    }

    #[test]
    fn pool_info_redacts_nothing_but_token() {
        // The response struct has no token/hash field at all — the only
        // way a worker token leaves the server is the one-shot create /
        // rotate response.
        let now = chrono::Utc::now();
        let pool = OraclePool {
            deleted_at: None,
            lifecycle_version: 0,
            installation_epoch: 0,
            deletion_cleanup_pending: false,
            require_model_match: true,
            id: "p1".to_string(),
            user_id: "u1".to_string(),
            slug: "s".to_string(),
            name: "n".to_string(),
            description: None,
            visibility: OraclePoolVisibility::Platform,
            worker_token_hash: "secret-hash".to_string(),
            chatgpt_project_url: None,
            default_model_label: None,
            allow_extract: false,
            max_workers: 3,
            max_queue_length: 50,
            per_user_max_inflight: 2,
            task_timeout_secs: 14_400,
            is_active: true,
            created_at: now,
            updated_at: now,
        };
        let json = serde_json::to_string(&pool_info(&pool, false, false, 0)).unwrap();
        assert!(!json.contains("secret-hash"));
        assert!(!json.contains("worker_token"));
        assert!(json.contains("\"can_manage\":false"));
    }
}

#[cfg(test)]
mod retirement_tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    use crate::handlers::curation_tests::{fixture, token};

    /// The consumer routes sit behind the JWT layer, so a signed-in service
    /// account proves the retirement layer answers once authentication is
    /// through: 410 `oracle_retired` for pools, tasks and sessions alike.
    #[tokio::test]
    async fn builtin_oracle_consumer_routes_answer_410_oracle_retired() {
        let f = fixture("oracle_retired_consumer_routes", false).await;
        let (_, private) = crate::routes::build_router_with_state(f.state.clone());
        let app = private.with_state(f.state.clone());
        let bearer = token(&f, None).await;
        for (method, path) in [
            ("GET", "/api/v1/oracle/pools"),
            ("POST", "/api/v1/oracle/pools"),
            ("GET", "/api/v1/oracle/pools/chatgpt-pro"),
            ("DELETE", "/api/v1/oracle/pools/chatgpt-pro"),
            ("POST", "/api/v1/oracle/pools/chatgpt-pro/tasks"),
            ("GET", "/api/v1/oracle/pools/chatgpt-pro/status"),
            ("GET", "/api/v1/oracle/tasks/t1"),
            ("GET", "/api/v1/oracle/sessions"),
        ] {
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header("authorization", format!("Bearer {bearer}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::GONE, "{method} {path}");
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(payload["error"], "oracle_retired", "{method} {path}");
            assert_eq!(payload["error_code"], 11099, "{method} {path}");
        }
        f.state.db.drop().await.unwrap();
    }
}

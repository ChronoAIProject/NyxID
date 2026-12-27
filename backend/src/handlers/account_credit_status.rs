use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::{AuthMethod, AuthUser},
    services::account_credit_status,
};
use axum::{
    Json,
    extract::{Query, State},
    response::IntoResponse,
};
use serde::Deserialize;

#[derive(Default, Deserialize, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub struct AccountQuery {
    pub owner_id: Option<String>,
}

pub async fn no_store(
    request: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    response
}

#[utoipa::path(get, operation_id = "account_credit_status_get", path = "/api/v1/billing/credit-status", tag = "Billing",
    params(AccountQuery), responses((status = 200, body = account_credit_status::Observation),
    (status = 403, description = "Account credit read authority required"),
    (status = 503, description = "Current account observation unavailable")), security(("bearer_auth" = [])))]
pub async fn get(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<AccountQuery>,
) -> AppResult<impl IntoResponse> {
    if auth.auth_method == AuthMethod::Delegated {
        if !auth
            .scope
            .split_whitespace()
            .any(|s| s == account_credit_status::READ_SCOPE)
        {
            return Err(AppError::insufficient_scope(
                "Account credit read permission required",
            ));
        }
    } else {
        super::login_client_context::require_first_party_human(&auth)?;
    }
    if query
        .owner_id
        .as_ref()
        .is_some_and(|id| uuid::Uuid::parse_str(id).is_err())
    {
        return Err(AppError::ValidationError("owner_id must be a UUID".into()));
    }
    let actor = auth.user_id.to_string();
    // The same owner/admin boundary as wallet management; members cannot see balances.
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let owner = state
            .billing
            .owner_resolver()
            .resolve_for_wallet_management(&actor, query.owner_id.as_deref())
            .await?;
        super::billing::ensure_billing_rollout(&state, &owner.owner_id, &actor).await?;
        account_credit_status::observe(&state.db, &owner.owner_id).await
    })
    .await;
    match result {
        Ok(Ok(value)) => Ok((
            axum::http::StatusCode::OK,
            Json(
                serde_json::to_value(value)
                    .map_err(|_| AppError::Internal("Credit observation encoding failed".into()))?,
            ),
        )),
        Ok(Err(
            error @ (AppError::Forbidden(_)
            | AppError::ForbiddenWithGuidance { .. }
            | AppError::ValidationError(_)),
        )) => Err(error),
        _ => Ok((
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "version": 1, "freshness": "unavailable", "reason": "account_status_unavailable",
                "observed_at": chrono::Utc::now(), "available": null
            })),
        )),
    }
}

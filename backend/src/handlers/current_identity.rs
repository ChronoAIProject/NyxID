use axum::{
    Json,
    extract::State,
    http::header,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use utoipa::ToSchema;

use super::users::{self, UserProfileResponse};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::{auth::CurrentIdentity, rate_limit::check_agent_rate_limit},
};

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum AgentKeyCredentialType {
    AgentKey,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum IdentityStatus {
    Active,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentKeyIdentityResponse {
    id: String,
    credential_type: AgentKeyCredentialType,
    agent_key_id: String,
    scopes: Vec<String>,
    allow_all_services: bool,
    allowed_service_ids: Vec<String>,
    status: IdentityStatus,
}

#[derive(Serialize, ToSchema)]
#[serde(untagged)]
pub(crate) enum CurrentIdentityResponse {
    Human(Box<UserProfileResponse>),
    AgentKey(AgentKeyIdentityResponse),
}

#[utoipa::path(
    get,
    path = "/api/v1/users/me",
    tag = "Users",
    params(
        ("view" = Option<String>, Query, description = "Use view=identity for the minimal Agent Key identity. Human and delegated callers receive their account profile for any value.")
    ),
    responses(
        (status = 200, description = "Full account profile or an opted-in minimal Agent Key identity", body = CurrentIdentityResponse,
            headers(("Cache-Control" = String, description = "private, no-store for Agent Key identities"))),
        (status = 401, description = "Missing or invalid credentials"),
        (status = 403, description = "Credential refused, including Agent Keys without view=identity"),
        (status = 429, description = "Rate limit exceeded")
    )
)]
pub(crate) async fn get_me(
    State(state): State<AppState>,
    identity: CurrentIdentity,
) -> AppResult<Response> {
    match identity {
        CurrentIdentity::Human(account) => {
            let Json(profile) = users::get_me(State(state), *account).await?;
            Ok(Json(CurrentIdentityResponse::Human(Box::new(profile))).into_response())
        }
        CurrentIdentity::AgentKey(auth) => {
            auth.ensure_live_assistant_turn(&state.db, "users.me")
                .await?;
            check_agent_rate_limit(&state.per_agent_limiter, &auth).await?;
            let agent_key_id = auth.api_key_id.ok_or_else(|| {
                AppError::Internal("Authenticated Agent Key has no parent identity".into())
            })?;
            let mut scopes: Vec<_> = auth.scope.split_whitespace().map(str::to_owned).collect();
            scopes.sort_unstable();
            scopes.dedup();
            let mut allowed_service_ids = if auth.allow_all_services {
                Vec::new()
            } else {
                auth.allowed_service_ids
            };
            allowed_service_ids.sort_unstable();
            allowed_service_ids.dedup();
            let response = AgentKeyIdentityResponse {
                id: auth.user_id.to_string(),
                credential_type: AgentKeyCredentialType::AgentKey,
                agent_key_id,
                scopes,
                allow_all_services: auth.allow_all_services,
                allowed_service_ids,
                status: IdentityStatus::Active,
            };
            Ok((
                [(header::CACHE_CONTROL, "private, no-store")],
                Json(CurrentIdentityResponse::AgentKey(response)),
            )
                .into_response())
        }
    }
}

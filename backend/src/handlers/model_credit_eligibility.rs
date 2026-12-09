use crate::{
    AppState,
    errors::AppResult,
    mw::auth::{AuthMethod, AuthUser},
    services::model_credit_eligibility::{self, Observation, Query, Status},
};
use axum::{Json, extract::State};

#[derive(serde::Serialize)]
pub struct Response {
    version: u32,
    status: Status,
    reason: &'static str,
    observed_at: chrono::DateTime<chrono::Utc>,
    maximum_credits: crate::models::credits::Credits,
    pricing_revision: Option<String>,
}
impl From<Observation> for Response {
    fn from(value: Observation) -> Self {
        Self {
            version: value.version,
            status: value.status,
            reason: value.reason,
            observed_at: value.observed_at,
            maximum_credits: value.maximum_credits,
            pricing_revision: value.pricing_revision,
        }
    }
}

/// A funding signal is never an execution capability or a reservation.
pub async fn observe(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(query): Json<Query>,
) -> AppResult<Json<Response>> {
    auth.ensure_rest_proxy_access()?;
    query.validate()?;
    if !matches!(
        auth.auth_method,
        AuthMethod::Session | AuthMethod::AccessToken | AuthMethod::ApiKey | AuthMethod::Delegated
    ) || auth.assistant_chat.is_some()
        || auth.org_agent_access.is_some()
        || auth.execution_permission.is_some()
        || !auth.assistant_operation_scopes.is_empty()
    {
        return Ok(Json(
            Observation::new(&query, Status::Unsupported, "credential_route_unsupported").into(),
        ));
    }
    let actor = auth.user_id.to_string();
    let credential = auth
        .api_key_id
        .as_deref()
        .or(auth.acting_client_id.as_deref())
        .or(auth.oauth_client_id.as_deref())
        .unwrap_or("first_party");
    // Fail closed if the shared limiter cannot be read; never reach funding.
    match tokio::time::timeout(
        std::time::Duration::from_secs(2),
        model_credit_eligibility::enforce_observation_limit(&state.db, &actor, credential),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(crate::errors::AppError::RateLimited)) => {
            return Err(crate::errors::AppError::RateLimited);
        }
        _ => {
            return Ok(Json(
                Observation::new(
                    &query,
                    Status::TemporarilyUnverifiable,
                    "observation_limit_unavailable",
                )
                .into(),
            ));
        }
    }
    let scope = (!auth.allow_all_services).then_some(auth.allowed_service_ids.as_slice());
    Ok(Json(
        model_credit_eligibility::observe(
            &state.db,
            &state.billing,
            &actor,
            scope,
            auth.api_key_id.as_deref(),
            &query,
        )
        .await?
        .into(),
    ))
}

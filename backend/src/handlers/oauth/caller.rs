use super::*;
use crate::{
    crypto::dpop,
    models::oauth_client::OauthClient,
    services::oauth_broker_service::caller::{self, Refusal},
};
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    subject_token_type: String,
    subject_token: Zeroizing<String>,
}

fn refusal(state: &AppState, client: &OauthClient, reason: Refusal) -> Response {
    use Refusal::*;
    use StatusCode as S;
    match reason {
        InvalidClient => invalid_client(),
        InvalidProof => error(S::BAD_REQUEST, "invalid_proof"),
        Ended => error(S::BAD_REQUEST, "invalid_grant"),
        Used => error(S::CONFLICT, "proof_used"),
        Inactive => error(S::CONFLICT, "account_inactive"),
        NotAllowed => error(S::FORBIDDEN, "exchange_not_allowed"),
        Consent | Person => {
            let (status, code) = if reason == Person {
                (S::FORBIDDEN, "person_required")
            } else {
                (S::CONFLICT, "consent_required")
            };
            let Ok(mut url) = url::Url::parse(&format!(
                "{}/oauth-consent",
                state.config.frontend_url.trim_end_matches('/')
            )) else {
                return unavailable();
            };
            url.query_pairs_mut().append_pair("app", &client.id);
            (
                status,
                Json(json!({"error":code,"consent_url":url.as_str()})),
            )
                .into_response()
        }
        Unavailable => unavailable(),
    }
}

async fn proof(
    state: &AppState,
    headers: &HeaderMap,
    method: &str,
    path: &str,
) -> Result<String, Response> {
    let bad = || error(StatusCode::BAD_REQUEST, "invalid_proof");
    let mut values = headers.get_all("dpop").iter();
    let raw = values
        .next()
        .and_then(|v| v.to_str().ok())
        .ok_or_else(bad)?;
    if values.next().is_some() {
        return Err(bad());
    }
    dpop::validate_configured_proof(raw, method, path, &state.config, &state.db)
        .await
        .map_err(|e| {
            if is_unanswered(&e) {
                unavailable()
            } else {
                bad()
            }
        })
}

async fn client(state: &AppState, headers: &HeaderMap) -> Result<OauthClient, Response> {
    let app = confidential_client(state, headers).await?;
    limit_client(state, &app.id, "oauth_caller_bindings").await?;
    Ok(app)
}

pub(crate) async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<Input>, JsonRejection>,
) -> Response {
    let result = async {
        let app = client(&state, &headers).await?;
        let fail = |reason| refusal(&state, &app, reason);
        caller::enabled(&state.db, &app).await.map_err(fail)?;
        let Json(input) = body.map_err(|_| error(StatusCode::BAD_REQUEST, "invalid_request"))?;
        let key = proof(&state, &headers, "POST", "/oauth/bindings").await?;
        let subject = Box::pin(caller::Subject::read(
            &state,
            &app,
            &input.subject_token_type,
            &input.subject_token,
        ))
        .await
        .map_err(fail)?;
        let request = caller::Request::new(&state, &app, key, subject);
        let issued = Box::pin(request.issue()).await.map_err(fail)?;
        Ok((StatusCode::CREATED, Json(issued)).into_response())
    }
    .await;
    no_store(result.unwrap_or_else(|r: Response| r))
}

pub(super) async fn exchange(
    state: &AppState,
    headers: &HeaderMap,
    body: &TokenRequest,
    raw: &str,
) -> Response {
    let result = async {
        let app = client(state, headers).await?;
        if body.client_id.as_ref().is_some_and(|id| id != &app.id)
            || body.client_secret.is_some()
            || body.scope.as_deref().is_some_and(|s| {
                consent_service::normalize_scope_set(s)
                    != consent_service::normalize_scope_set(caller::SCOPE)
            })
            || !body.resource.is_empty()
            || body.allow_all_services.is_some()
            || !body.allowed_service_ids.is_empty()
            || body.allow_all_nodes.is_some()
            || !body.allowed_node_ids.is_empty()
        {
            return Err(error(StatusCode::BAD_REQUEST, "invalid_request"));
        }
        let proof = proof(state, headers, "POST", "/oauth/token").await?;
        let req = caller::Request {
            state,
            client: &app,
            proof,
            raw: raw.into(),
            subject: None,
        };
        let issued = Box::pin(req.issue())
            .await
            .map_err(|r| refusal(state, &app, r))?;
        Ok(Json(
            json!({"access_token":issued.access_token,"token_type":issued.token_type,
            "expires_in":issued.expires_in,"scope":issued.scope,
            "issued_token_type":oauth_broker_service::ISSUED_TOKEN_TYPE_ACCESS_TOKEN}),
        )
        .into_response())
    }
    .await;
    no_store(result.unwrap_or_else(|r| r))
}

pub(crate) async fn delete(
    ip: AuditIp,
    state: State<AppState>,
    headers: HeaderMap,
    path: Path<String>,
    query: Query<GetBindingQuery>,
) -> Response {
    if !path.0.starts_with(caller::PREFIX) {
        return delete_binding(ip, state, headers, path, query)
            .await
            .into_response();
    }
    let result = async {
        let raw = &path.0;
        let app = client(&state, &headers).await?;
        let Some(binding) = caller::find(&state.db, raw)
            .await
            .map_err(|_| unavailable())?
        else {
            return Ok(StatusCode::NO_CONTENT.into_response());
        };
        if binding.client_id != app.id {
            return Err(invalid_client());
        }
        let proof = proof(
            &state,
            &headers,
            "DELETE",
            &format!("/oauth/bindings/{raw}"),
        )
        .await?;
        caller::owner(&binding, &app, &proof).map_err(|r| refusal(&state, &app, r))?;
        oauth_broker_service::revoke_binding_by_client_as(
            &state.db,
            &app.id,
            raw,
            "client_revoked",
            ip.0.as_deref(),
            extract_user_agent(&headers).as_deref(),
        )
        .await
        .map_err(|_| unavailable())?;
        Ok(StatusCode::NO_CONTENT.into_response())
    }
    .await;
    no_store(result.unwrap_or_else(|r| r))
}

#[cfg(test)]
mod tests;

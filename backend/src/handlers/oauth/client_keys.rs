use super::*;
use crate::services::key_service::client_keys::{self as keys, Operation, Reply};
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attempt {
    attempt: i64,
}

fn idempotency_hash(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all("idempotency-key").iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() || value.trim().is_empty() {
        return None;
    }
    Some(crate::crypto::token::hash_token(value))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateRequest {
    token: String,
    attempt: i64,
    name: String,
    scopes: String,
    allowed_service_ids: Vec<String>,
    #[serde(default)]
    allowed_node_ids: Vec<String>,
    description: Option<String>,
    platform: Option<String>,
    rate_limit_per_second: Option<u32>,
    rate_limit_burst: Option<u32>,
}

pub(crate) async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<CreateRequest>, JsonRejection>,
) -> Response {
    let result = async {
        let client = caller(&state, &headers).await?;
        if !client.client_key_renewal_enabled {
            return Ok(answer(Reply::Forbidden));
        }
        let Json(input) = body.map_err(|_| answer(Reply::InvalidRequest))?;
        let hash = idempotency_hash(&headers)
            .filter(|_| input.attempt > 0)
            .ok_or_else(|| answer(Reply::InvalidRequest))?;
        let token = Zeroizing::new(input.token);
        let auth = AuthUser::personal_key_token(&state, &token)
            .await
            .map_err(|err| {
                if is_unanswered(&err) {
                    unavailable()
                } else {
                    answer(Reply::InvalidToken)
                }
            })?;
        // Caller tokens have one app-owned issuance path, fenced by their
        // binding. They cannot be presented as another client's body token.
        if auth
            .token_jti
            .as_deref()
            .and_then(oauth_broker_service::caller::binding_hash)
            .is_some()
        {
            return Err(answer(Reply::InvalidToken));
        }
        let selection = keys::Selection {
            name: input.name,
            description: input.description,
            scopes: input.scopes,
            services: input.allowed_service_ids,
            nodes: input.allowed_node_ids,
            platform: input.platform,
            rate_limit_per_second: input.rate_limit_per_second,
            rate_limit_burst: input.rate_limit_burst,
        };
        let op = Operation::Create(Box::new(keys::Creation {
            auth,
            selection,
            attempt: input.attempt,
            hash,
        }));
        dispatch(&state, &client, op).await
    }
    .await;
    no_store(result.unwrap_or_else(|response| response))
}

async fn caller(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::models::oauth_client::OauthClient, Response> {
    let client = confidential_client(state, headers).await?;
    limit_client(state, &client.id, "oauth_client_keys").await?;
    Ok(client)
}

async fn dispatch(
    state: &AppState,
    client: &crate::models::oauth_client::OauthClient,
    op: Operation,
) -> Result<Response, Response> {
    keys::execute(&state.db, client, op)
        .await
        .map(answer)
        .map_err(|_| unavailable())
}

pub(crate) async fn renew(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<Attempt>, JsonRejection>,
) -> Response {
    let op = body.ok().and_then(|Json(Attempt { attempt })| {
        if attempt < 1 {
            return None;
        }
        Some(Operation::Renew {
            id,
            attempt,
            hash: idempotency_hash(&headers)?,
        })
    });
    handle(&state, &headers, op).await
}

pub(crate) async fn confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    handle(&state, &headers, Some(Operation::Confirm(id))).await
}

pub(crate) async fn end(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    handle(&state, &headers, Some(Operation::End(id))).await
}

async fn handle(state: &AppState, headers: &HeaderMap, op: Option<Operation>) -> Response {
    let response = async {
        let client = caller(state, headers).await?;
        let op = op.ok_or_else(|| answer(Reply::InvalidRequest))?;
        dispatch(state, &client, op).await
    }
    .await;
    no_store(response.unwrap_or_else(|response| response))
}

fn answer(reply: Reply) -> Response {
    use StatusCode as S;
    let conflict = |body| (S::CONFLICT, Json(body)).into_response();
    match reply {
        Reply::Issued {
            id,
            secret,
            expiry,
            attempt,
        } => {
            let body = json!({"key_id":id,"key":secret,"expires_at":expiry,"attempt":attempt});
            (S::CREATED, Json(body)).into_response()
        }
        Reply::Confirmed => Json(json!({})).into_response(),
        Reply::Ended(at) => Json(json!({"ended_at":at})).into_response(),
        Reply::AlreadyConfirmed {
            id,
            expiry,
            attempt,
        } => conflict(json!({
            "error":"renewal_confirmed", "key_id":id, "expires_at":expiry, "attempt":attempt,
        })),
        Reply::Used => error(S::CONFLICT, "attempt_used"),
        Reply::Superseded(n) => conflict(json!({"error":"attempt_superseded","last_attempt":n})),
        Reply::Mismatch => error(S::CONFLICT, "idempotency_key_mismatch"),
        Reply::Consent(services) => {
            conflict(json!({"error":"consent_required","services":services}))
        }
        Reply::KeyEnded => error(S::CONFLICT, "key_ended"),
        Reply::Inactive => error(S::CONFLICT, "account_inactive"),
        Reply::WindowOver => error(S::GONE, "renewal_window_over"),
        Reply::Forbidden => error(S::FORBIDDEN, "renewal_not_allowed"),
        Reply::Missing => error(S::NOT_FOUND, "key_not_found"),
        Reply::InvalidClient => invalid_client(),
        Reply::InvalidRequest => error(S::BAD_REQUEST, "invalid_request"),
        Reply::InvalidToken => error(S::UNAUTHORIZED, "invalid_token"),
    }
}

#[cfg(test)]
mod tests;

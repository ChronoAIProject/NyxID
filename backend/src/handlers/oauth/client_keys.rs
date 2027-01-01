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
        let client = confidential_client(state, headers).await?;
        limit_client(state, &client.id, "oauth_client_keys").await?;
        let op = op.ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid_request"))?;
        let reply = keys::execute(&state.db, &client, op)
            .await
            .map_err(|_| unavailable())?;
        Ok::<_, Response>(answer(reply))
    }
    .await;
    no_store(response.unwrap_or_else(|response| response))
}

fn answer(reply: Reply) -> Response {
    use StatusCode as S;
    match reply {
        Reply::Issued{id,secret,expiry,attempt} => (S::CREATED,Json(json!({"key_id":id,"key":secret,"expires_at":expiry,"attempt":attempt}))).into_response(),
        Reply::Confirmed => Json(json!({})).into_response(),
        Reply::Ended(at) => Json(json!({"ended_at":at})).into_response(),
        Reply::AlreadyConfirmed{id,expiry,attempt} => (S::CONFLICT,Json(json!({"error":"renewal_confirmed","key_id":id,"expires_at":expiry,"attempt":attempt}))).into_response(),
        Reply::Used => error(S::CONFLICT,"attempt_used"),
        Reply::Superseded(n) => (S::CONFLICT,Json(json!({"error":"attempt_superseded","last_attempt":n}))).into_response(),
        Reply::Mismatch => error(S::CONFLICT,"idempotency_key_mismatch"),
        Reply::Consent(services) => (S::CONFLICT,Json(json!({"error":"consent_required","services":services}))).into_response(),
        Reply::KeyEnded => error(S::CONFLICT,"key_ended"),
        Reply::Inactive => error(S::CONFLICT,"account_inactive"),
        Reply::WindowOver => error(S::GONE,"renewal_window_over"),
        Reply::Forbidden => error(S::FORBIDDEN,"renewal_not_allowed"),
        Reply::Missing => error(S::NOT_FOUND,"key_not_found"),
        Reply::InvalidClient => invalid_client(),
    }
}

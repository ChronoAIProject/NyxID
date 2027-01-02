use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{Path, RawQuery, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};

use crate::{
    AppState,
    errors::AppError,
    mw::auth::{AuthMethod, AuthUser},
    services::billing::sandbox_usage::{
        self, Error, Producer, READ_SCOPE, WRITE_SCOPE, completeness, contract::MAX_BODY, cursors,
        custody,
    },
};

pub(super) fn router() -> Router<AppState> {
    Router::new()
        .route("/standing/{owner_id}", get(standing))
        .route("/usage-events", post(event).options(capabilities))
        .route("/usage-receipts/{event_id}", get(receipt))
        .route("/usage-cursors/{stream_id}", get(cursor))
        .route("/usage-completeness", post(statement))
        .route("/usage-completeness/{statement_id}", get(statement_receipt))
}

struct HttpError(Error);
type Result<T> = std::result::Result<T, HttpError>;

impl From<Error> for HttpError {
    fn from(error: Error) -> Self {
        Self(error)
    }
}

impl IntoResponse for HttpError {
    fn into_response(self) -> Response {
        let retry = match self.0 {
            Error::RateLimited(seconds) => Some(seconds),
            _ => None,
        };
        let (status, reason) = match self.0 {
            Error::Invalid => (StatusCode::BAD_REQUEST, "invalid_request"),
            // The only refusal that the same bytes can outlive.
            Error::ProducedInFuture => (StatusCode::BAD_REQUEST, "produced_at_in_future"),
            Error::Unsupported => (StatusCode::UNPROCESSABLE_ENTITY, "unsupported_schema"),
            Error::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "invalid_request"),
            Error::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
            Error::Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
            Error::Disabled => (StatusCode::NOT_FOUND, "feature_disabled"),
            Error::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Error::PayloadConflict => (StatusCode::CONFLICT, "payload_conflict"),
            Error::SequenceConflict => (StatusCode::CONFLICT, "sequence_conflict"),
            Error::StatementConflict => (StatusCode::CONFLICT, "statement_conflict"),
            Error::CursorConflict => (StatusCode::CONFLICT, "conflict"),
            Error::RateLimited(_) => (StatusCode::TOO_MANY_REQUESTS, "rate_limited"),
            Error::Database(_) | Error::Unavailable => {
                (StatusCode::SERVICE_UNAVAILABLE, "unavailable")
            }
        };
        let mut response = private((status, Json(serde_json::json!({"error":reason}))));
        if let Some(seconds) = retry {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        response
    }
}

fn private(response: impl IntoResponse) -> Response {
    let mut response = response.into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

async fn producer(
    state: &AppState,
    auth: std::result::Result<AuthUser, AppError>,
    scope: &'static str,
) -> Result<Producer> {
    let auth = auth.map_err(Error::from)?;
    if auth.auth_method != AuthMethod::ServiceAccount {
        return Err(Error::Forbidden.into());
    }
    Ok(sandbox_usage::authorize(
        &state.db,
        &state.config,
        &auth.user_id.to_string(),
        &auth.scope,
        auth.token_jti.as_deref().unwrap_or_default(),
        scope,
    )
    .await?)
}

async fn body_bytes(body: Body) -> Result<Bytes> {
    to_bytes(body, MAX_BODY).await.map_err(|error| {
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            if cause.is::<http_body_util::LengthLimitError>() {
                return HttpError(Error::TooLarge);
            }
            source = cause.source();
        }
        HttpError(Error::Invalid)
    })
}

async fn require_empty(body: Body) -> Result<()> {
    match to_bytes(body, 0).await {
        Ok(bytes) if bytes.is_empty() => Ok(()),
        _ => Err(Error::Invalid.into()),
    }
}

fn custody_response(created: bool, envelope: impl serde::Serialize) -> Response {
    private((
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        Json(envelope),
    ))
}

async fn capabilities(
    State(state): State<AppState>,
    auth: std::result::Result<AuthUser, AppError>,
    body: Body,
) -> Result<Response> {
    producer(&state, auth, READ_SCOPE).await?;
    require_empty(body).await?;
    Ok(private(Json(sandbox_usage::CAPABILITIES)))
}

async fn event(
    State(state): State<AppState>,
    auth: std::result::Result<AuthUser, AppError>,
    body: Body,
) -> Result<Response> {
    let producer = producer(&state, auth, WRITE_SCOPE).await?;
    let bytes = body_bytes(body).await?;
    let (created, envelope) = custody::accept(&state.db, &producer, &bytes).await?;
    Ok(custody_response(created, envelope))
}

async fn receipt(
    State(state): State<AppState>,
    auth: std::result::Result<AuthUser, AppError>,
    Path(id): Path<String>,
    body: Body,
) -> Result<Response> {
    let producer = producer(&state, auth, READ_SCOPE).await?;
    require_empty(body).await?;
    Ok(private(Json(
        custody::receipt(&state.db, &producer, &id).await?,
    )))
}

fn page(query: Option<String>) -> Result<Option<String>> {
    let Some(query) = query else {
        return Ok(None);
    };
    let mut pairs = url::form_urlencoded::parse(query.as_bytes());
    match (pairs.next(), pairs.next()) {
        (Some((key, value)), None)
            if key == "page"
                && !value.is_empty()
                && value.len() <= 4096
                && !value.chars().any(char::is_control) =>
        {
            Ok(Some(value.into_owned()))
        }
        _ => Err(Error::Invalid.into()),
    }
}

async fn cursor(
    State(state): State<AppState>,
    auth: std::result::Result<AuthUser, AppError>,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
    body: Body,
) -> Result<Response> {
    let producer = producer(&state, auth, READ_SCOPE).await?;
    require_empty(body).await?;
    let page = page(query)?;
    Ok(private(Json(
        cursors::read(
            &state.db,
            &producer,
            &id,
            page.as_deref(),
            state.billing_ledger_hmac_key.as_slice(),
        )
        .await?,
    )))
}

async fn statement(
    State(state): State<AppState>,
    auth: std::result::Result<AuthUser, AppError>,
    body: Body,
) -> Result<Response> {
    let producer = producer(&state, auth, WRITE_SCOPE).await?;
    let bytes = body_bytes(body).await?;
    let (created, envelope) = completeness::accept(&state.db, &producer, &bytes).await?;
    Ok(custody_response(created, envelope))
}

async fn statement_receipt(
    State(state): State<AppState>,
    auth: std::result::Result<AuthUser, AppError>,
    Path(id): Path<String>,
    body: Body,
) -> Result<Response> {
    let producer = producer(&state, auth, READ_SCOPE).await?;
    require_empty(body).await?;
    Ok(private(Json(
        completeness::receipt(&state.db, &producer, &id).await?,
    )))
}

#[derive(serde::Serialize)]
struct StandingOwner {
    issuer: String,
    kind: sandbox_usage::contract::OwnerKind,
    subject: String,
}

#[derive(serde::Serialize)]
struct StandingResponse {
    schema_version: u8,
    service_id: String,
    owner_ref: StandingOwner,
    funding_state: &'static str,
    reason_code: crate::services::billing::sandbox_standing::Reason,
    allowed_actions: Vec<&'static str>,
    standing_revision: String,
    restricted_since_revision: Option<String>,
    observed_at_ms: String,
    valid_until_ms: String,
    top_up_url: String,
    low: bool,
}

fn standing_principal(
    auth: std::result::Result<AuthUser, AppError>,
) -> std::result::Result<AuthUser, Error> {
    let auth = auth.map_err(|e| match e {
        AppError::ForbiddenWithGuidance { .. } => Error::Forbidden,
        other => Error::from(other),
    })?;
    if auth.auth_method != AuthMethod::ServiceAccount {
        return Err(Error::Forbidden);
    }
    Ok(auth)
}

async fn standing(
    State(state): State<AppState>,
    auth: std::result::Result<AuthUser, AppError>,
    Path(owner): Path<String>,
    RawQuery(query): RawQuery,
    body: Body,
) -> Result<Response> {
    let auth = standing_principal(auth)?;
    if query.is_some() {
        return Err(Error::Invalid.into());
    }
    require_empty(body).await?;
    let (answer, top_up_url) = state
        .billing
        .standing(
            &auth.user_id.to_string(),
            &auth.scope,
            auth.token_jti.as_deref().unwrap_or_default(),
            &owner,
        )
        .await?;
    let restricted = answer.reason.is_restricted();
    let mut allowed_actions = Vec::new();
    if !restricted {
        allowed_actions.extend([
            "create_sandbox",
            "resume_sandbox",
            "new_conversation",
            "continue_compute",
        ]);
    }
    allowed_actions.extend(["read_history", "download_files", "delete_sandbox", "top_up"]);
    Ok(private(Json(StandingResponse {
        schema_version: 1,
        service_id: answer.service_id,
        owner_ref: StandingOwner {
            issuer: state.config.jwt_issuer.clone(),
            kind: sandbox_usage::contract::OwnerKind::User,
            subject: owner,
        },
        funding_state: if restricted { "restricted" } else { "normal" },
        reason_code: answer.reason,
        allowed_actions,
        standing_revision: answer.revision.to_string(),
        restricted_since_revision: answer.restricted_since_revision.map(|r| r.to_string()),
        observed_at_ms: answer.observed_at_ms.to_string(),
        valid_until_ms: answer.valid_until_ms.to_string(),
        top_up_url,
        low: answer.low,
    })))
}

#[cfg(test)]
mod standing_tests {
    use super::*;

    #[test]
    fn standing_rejects_non_producer_credentials_before_lookup() {
        let mut auth = crate::test_utils::test_auth_user(&uuid::Uuid::new_v4().to_string());
        for method in [
            AuthMethod::Session,
            AuthMethod::AccessToken,
            AuthMethod::ApiKey,
            AuthMethod::Delegated,
            AuthMethod::Relay,
        ] {
            auth.auth_method = method;
            assert!(matches!(
                standing_principal(Ok(auth.clone())),
                Err(Error::Forbidden)
            ));
        }
    }
}

#[cfg(test)]
mod refusal_tests {
    use super::*;

    #[tokio::test]
    async fn an_event_dated_ahead_has_a_code_of_its_own() {
        for (error, code) in [
            (Error::ProducedInFuture, "produced_at_in_future"),
            (Error::Invalid, "invalid_request"),
        ] {
            let answer = HttpError(error).into_response();
            assert_eq!(answer.status(), StatusCode::BAD_REQUEST);
            let body = to_bytes(answer.into_body(), 128).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body, serde_json::json!({"error":code}));
        }
    }
}

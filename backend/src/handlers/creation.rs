//! Preserve the normal Axum JSON extractor, including its limits and refusals.
//! Authorization and durable admission belong after extraction, in the handler.
use crate::{AppState, errors::AppError, services::idempotency_service::Attempt};
use axum::{
    Json,
    extract::{FromRequest, Request},
    response::{IntoResponse, Response},
};

pub(crate) struct Creation<T>(pub T, pub Option<Attempt>);

impl<T> Creation<T> {
    /// Internal callers may already have their own reservation protocol.
    pub(crate) fn unkeyed(body: T) -> Self {
        Self(body, None)
    }
}

impl<T: serde::de::DeserializeOwned + serde::Serialize + Send> FromRequest<AppState>
    for Creation<T>
{
    type Rejection = Response;

    async fn from_request(request: Request, state: &AppState) -> Result<Self, Response> {
        let mut values = request.headers().get_all("idempotency-key").iter();
        let key = values.next().cloned();
        if values.next().is_some() {
            return Err(
                AppError::ValidationError("Supply only one Idempotency-Key".into()).into_response(),
            );
        }
        let Json(body) = Json::<T>::from_request(request, state)
            .await
            .map_err(IntoResponse::into_response)?;
        let attempt = key
            .map(|key| Attempt::new(key.as_bytes(), &body, state.cli_pairing_hmac_key.as_slice()))
            .transpose()
            .map_err(IntoResponse::into_response)?;
        Ok(Self(body, attempt))
    }
}

#[cfg(test)]
mod tests;

use crate::{NoAnswer, SecretJson};
use http::StatusCode;
use serde::Deserialize;

/// Safe recovery information returned for a keyed creation.
#[derive(Clone, Deserialize)]
#[serde(tag = "reason")]
#[non_exhaustive]
pub enum CreationConflict {
    /// This key belongs to a different request.
    #[serde(rename = "idempotency_mismatch")]
    Mismatch,
    /// The original call is still in progress or has an uncertain outcome.
    #[serde(rename = "idempotency_unsettled")]
    Unsettled,
    /// Creation succeeded earlier. The resource itself may have changed.
    #[serde(rename = "idempotency_completed")]
    Completed {
        /// ID assigned at creation time.
        resource_id: String,
        /// The first response held one-time material that cannot be recovered.
        secret_unavailable: bool,
    },
}
impl std::fmt::Debug for CreationConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Mismatch => "Mismatch",
            Self::Unsettled => "Unsettled",
            Self::Completed { .. } => "Completed",
        })
    }
}

/// A failed HTTP response. The server can send plain text or an unrecognized envelope.
pub struct Refusal {
    /// HTTP status including 401, 403, 404, 409, 429 and server failures.
    pub status: StatusCode,
    /// Exact server error key. Compare this when several errors share a number.
    pub error: Option<String>,
    /// Numeric code from the public registry.
    pub error_code: Option<i64>,
    /// Application-specific context, including unfamiliar conflict reasons.
    /// Inspect only the fields you need. Never log this payload.
    pub details: Option<Box<SecretJson>>,
    /// Only populated for a recognized creation conflict.
    pub creation: Option<CreationConflict>,
}
impl std::fmt::Debug for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Refusal")
            .field("status", &self.status)
            .field("error_code", &self.error_code)
            .field("creation", &self.creation)
            .finish_non_exhaustive()
    }
}

/// Failures never print arbitrary response text, credentials, headers or URLs.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Invalid settings, path, credential, key, body or query. Nothing was sent.
    #[error("cannot construct NyxID request")]
    Request,
    /// No usable answer, including a malformed or oversized success.
    #[error("no usable answer from NyxID: {0}")]
    Unavailable(#[from] NoAnswer),
    /// NyxID or an intermediary returned a non-success status.
    #[error("NyxID returned HTTP {}", .0.status)]
    Http(Refusal),
}
impl Error {
    pub(crate) fn refused(status: StatusCode, bytes: &[u8]) -> Self {
        let mut envelope = serde_json::from_slice::<serde_json::Value>(bytes).unwrap_or_default();
        let error = envelope["error"].as_str().map(str::to_owned);
        let error_code = envelope["error_code"].as_i64();
        let creation = if status == StatusCode::CONFLICT
            && error.as_deref() == Some("conflict")
            && error_code == Some(1004)
        {
            CreationConflict::deserialize(&envelope["details"]).ok()
        } else {
            None
        };
        let details = envelope
            .get_mut("details")
            .map(|value| Box::new(value.take().into()));
        Self::Http(Refusal {
            status,
            error,
            error_code,
            details,
            creation,
        })
    }
    /// Status even when the response could not be read.
    pub fn status(&self) -> Option<StatusCode> {
        match self {
            Self::Http(r) => Some(r.status),
            Self::Unavailable(NoAnswer::Status(s)) => Some(*s),
            _ => None,
        }
    }
    /// Could this call have taken effect without a confirmed result?
    pub fn outcome_unknown(&self) -> bool {
        match self {
            Self::Request
            | Self::Unavailable(NoAnswer::Name | NoAnswer::Connection | NoAnswer::Tls) => false,
            Self::Unavailable(_) => true,
            Self::Http(r) => match &r.creation {
                Some(CreationConflict::Unsettled) => true,
                Some(_) => false,
                None => !r.status.is_client_error() || matches!(r.status.as_u16(), 408 | 409 | 425),
            },
        }
    }
}

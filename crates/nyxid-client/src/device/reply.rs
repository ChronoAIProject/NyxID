//! Match the status and structured error fields. Never retain messages or response text.

use std::time::Duration;

use http::StatusCode;
use serde::{Deserialize, Deserializer, de};

use crate::{
    Error, NoAnswer, Secret,
    nyxid::{About, read},
};

use super::{AccountSession, AgentCredential, Grant};

/// What the application can do after an unsuccessful exchange.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DeviceError {
    /// A definite no. Only this error from refresh ends an account sign-in.
    #[error("NyxID refused the request: {0}")]
    Refused(Refusal),
    /// An app's OAuth token cannot act for a first-party human.
    #[error("open NyxID's approval page")]
    OpenNyxId,
    /// No reliable answer. Keep the session.
    #[error("NyxID is unavailable: {0}")]
    Unavailable(#[from] NoAnswer),
    /// No room in the client's queue.
    #[error("too many questions to NyxID are open")]
    Busy,
    /// The client could not construct this request.
    #[error("invalid request")]
    InvalidRequest,
}

impl DeviceError {
    /// Whether the request certainly never went out.
    pub fn never_sent(&self) -> bool {
        match self {
            Self::Busy | Self::InvalidRequest => true,
            Self::Unavailable(why) => Error::Unavailable(*why).never_sent(),
            _ => false,
        }
    }
}

impl From<Error> for DeviceError {
    fn from(error: Error) -> Self {
        match error {
            Error::Busy => Self::Busy,
            Error::Unavailable(why) => Self::Unavailable(why),
            // The shared HTTP layer only reports queue and transport failures.
            _ => Self::Unavailable(NoAnswer::Lost),
        }
    }
}

/// The reason NyxID declined this operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// The request could not be found or the code is invalid.
    #[error("invalid code")]
    InvalidCode,
    /// Time to approve or collect ran out.
    #[error("request expired")]
    Expired,
    /// The person declined or cancelled the request.
    #[error("request denied")]
    Denied,
    /// The result was already claimed or the login code redeemed.
    #[error("already delivered")]
    AlreadyDelivered,
    /// The bearer or refresh token is invalid, expired or revoked.
    #[error("credential refused")]
    Credential,
    /// The caller does not have the required authority.
    #[error("forbidden")]
    Forbidden,
    /// The person needs to verify another factor in NyxID.
    #[error("additional verification required")]
    MfaRequired,
    /// The parent key is no longer eligible for this grant.
    #[error("ineligible Agent Key")]
    KeyIneligible,
}

#[derive(Deserialize)]
pub(super) struct Problem {
    pub error_code: u32,
    error: String,
    details: Option<Details>,
}

#[derive(Deserialize)]
struct Details {
    reason: Option<String>,
    credential_type: Option<String>,
}

pub(super) fn error(about: About, status: StatusCode, body: &[u8]) -> DeviceError {
    let Ok(problem) = read::<Problem>(status, body) else {
        return NoAnswer::Status(status).into();
    };
    problem.classify(about, status)
}

impl Problem {
    pub fn classify(&self, about: About, status: StatusCode) -> DeviceError {
        let unavailable = DeviceError::Unavailable(NoAnswer::Status(status));
        let refusal = match (status.as_u16(), self.error_code, self.error.as_str()) {
            (401, 1001, "unauthorized") | (401, 2001, "token_expired") => Refusal::Credential,
            // In particular, a concurrent rotation can return 409. Keep the session.
            _ if matches!(about, About::Refresh) => return unavailable,
            (403, 1002, "forbidden") => {
                if self.details.as_ref().is_some_and(|details| {
                    details.reason.as_deref() == Some("credential_type_unsupported")
                        && details.credential_type.as_deref() == Some("oauth_client")
                }) {
                    return DeviceError::OpenNyxId;
                }
                Refusal::Forbidden
            }
            (400, 1000, "bad_request") if matches!(about, About::AgentKey) => Refusal::Credential,
            (403, 2003, "mfa_step_up_required") => Refusal::MfaRequired,
            (400, 11207 | 11907 | 12000, _) | (404, 11200 | 11900, _) => Refusal::InvalidCode,
            (410, 11201 | 11901 | 12001, _) => Refusal::Expired,
            (403, 11204 | 11904 | 12002, _) => Refusal::Denied,
            (410, 11205 | 11905 | 12003, _) => Refusal::AlreadyDelivered,
            (400, 11908, _) => Refusal::KeyIneligible,
            (404, 11909, _) => Refusal::Credential,
            _ => return unavailable,
        };
        DeviceError::Refused(refusal)
    }
}

pub(super) fn token<'de, D: Deserializer<'de>>(d: D) -> Result<Secret, D::Error> {
    let token = Secret::deserialize(d)?;
    if token.expose().is_empty() || !token.expose().bytes().all(|b| b.is_ascii_graphic()) {
        return Err(de::Error::custom("invalid token"));
    }
    Ok(token)
}

pub(super) fn credential<'de, D: Deserializer<'de>>(d: D) -> Result<Secret, D::Error> {
    let credential = token(d)?;
    if !credential
        .expose()
        .strip_prefix("nyxid_ag_")
        .is_some_and(|tail| tail.len() == 64 && tail.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err(de::Error::custom("invalid child credential"));
    }
    Ok(credential)
}

pub(super) fn duration<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
    u64::deserialize(d).map(Duration::from_secs)
}

pub(super) fn grant(body: &[u8]) -> Result<Grant, DeviceError> {
    #[derive(Deserialize)]
    #[serde(tag = "auth_kind", rename_all = "snake_case")]
    enum Delivery {
        AccountSession {
            token_type: String,
            #[serde(flatten)]
            session: AccountSession,
        },
        AgentKey(AgentCredential),
    }
    match read(StatusCode::OK, body)? {
        Delivery::AccountSession {
            token_type,
            session,
        } if token_type.eq_ignore_ascii_case("Bearer") => Ok(Grant::Account(session)),
        Delivery::AccountSession { .. } => Err(NoAnswer::Status(StatusCode::OK).into()),
        Delivery::AgentKey(key) => Ok(Grant::AgentKey(key)),
    }
}

pub(super) fn agent(body: &[u8]) -> Result<AgentCredential, DeviceError> {
    // The dedicated endpoint returns an untagged child credential. An account
    // response must never be adopted, even if it also contains child fields.
    #[derive(Deserialize)]
    struct Delivery {
        auth_kind: Option<String>,
        #[serde(flatten)]
        agent: AgentCredential,
    }
    let delivery: Delivery = read(StatusCode::OK, body)?;
    if delivery.auth_kind.is_some_and(|kind| kind != "agent_key") {
        return Err(NoAnswer::Status(StatusCode::OK).into());
    }
    Ok(delivery.agent)
}

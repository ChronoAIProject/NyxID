use thiserror::Error;

#[derive(Debug, Error)]
pub enum CloudAuthError {
    #[error("invalid credential payload: {0}")]
    InvalidCredential(&'static str),

    #[error("signing failed: {0}")]
    Signing(&'static str),

    #[error("network error: {0}")]
    Network(&'static str),
}

pub type CloudAuthResult<T> = Result<T, CloudAuthError>;

impl From<reqwest::Error> for CloudAuthError {
    fn from(err: reqwest::Error) -> Self {
        CloudAuthError::Network(if err.is_timeout() {
            "timeout"
        } else if err.is_connect() {
            "connection_failed"
        } else {
            "transport_failed"
        })
    }
}

impl From<serde_json::Error> for CloudAuthError {
    fn from(_: serde_json::Error) -> Self {
        CloudAuthError::InvalidCredential("malformed_json")
    }
}

#[cfg(test)]
#[test]
fn credential_parse_error_display_and_debug_redact_submitted_material() {
    let dummy = "nyx1955-dummy-cloud-auth";
    let raw=serde_json::json!({"access_key_id":"test","secret_access_key":[dummy],"region":"r","service":"s"}).to_string();
    let error = crate::aws_sigv4::AwsCredentials::from_json(&raw).unwrap_err();
    assert!(!format!("{error} {error:?}").contains(dummy));
}

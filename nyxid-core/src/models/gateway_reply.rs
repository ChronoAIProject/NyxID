use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    RoutedReplyInProgress,
    RoutedReplyUnavailable,
    ReplyIdempotencyConflict,
    ReplyOperationLimit,
    RoutedReplyRevoked,
    EventRefExpired,
    RoutedReplyInvalid,
    ReplyTargetExpired,
    ReplyTargetInvalid,
    ReplyTargetRevoked,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    NoResponse,
    ServerError,
    UnreadableResponse,
    Interrupted,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Observation {
    pub status: Option<u16>,
    pub code: Option<Code>,
    #[serde(default)]
    pub failure: Option<Failure>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub retry_after: Option<DateTime<Utc>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Confirmed,
    Pending,
    Rejected,
    Unknown,
}
pub struct Reply {
    pub outcome: Outcome,
    pub observation: Observation,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ReceiptWait {
    pub version: i32,
    pub pending: bool,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub started_at: DateTime<Utc>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub admitted_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub deadline: DateTime<Utc>,
    pub attempts: u32,
    pub observation: Observation,
}

impl Code {
    pub fn parse(value: &serde_json::Value) -> Option<Self> {
        serde_json::from_value(value.clone()).ok()
    }
}
impl Observation {
    pub fn status_class(&self) -> Option<&'static str> {
        self.status.map(|status| match status {
            200..=299 => "2xx",
            300..=399 => "3xx",
            400..=499 => "4xx",
            500..=599 => "5xx",
            _ => "other",
        })
    }
    pub fn admitted(&self) -> bool {
        self.status == Some(409) && self.code == Some(Code::RoutedReplyInProgress)
    }
    pub fn retryable(&self) -> bool {
        self.admitted()
            || self.failure.is_some()
            || (self.status == Some(503) && self.code == Some(Code::RoutedReplyUnavailable))
    }
}

impl Failure {
    pub fn health_reason(self, pending: bool) -> &'static str {
        match (self, pending) {
            (Self::NoResponse, true) => "gateway_reply_no_response_pending",
            (Self::NoResponse, false) => "gateway_reply_no_response",
            (Self::ServerError, true) => "gateway_reply_server_error_pending",
            (Self::ServerError, false) => "gateway_reply_server_error",
            (Self::UnreadableResponse, true) => "gateway_reply_unreadable_response_pending",
            (Self::UnreadableResponse, false) => "gateway_reply_unreadable_response",
            (Self::Interrupted, true) => "gateway_reply_interrupted_pending",
            (Self::Interrupted, false) => "gateway_reply_interrupted",
        }
    }
}

//! Only the closed reason may be retained in assistant activity.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::AppError;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, thiserror::Error)]
pub enum ScopeReason {
    #[error(
        "selection.expected_revision must be the nonnegative service revision from get_agent_operations."
    )]
    #[serde(rename = "scope_revision_invalid")]
    RevisionInvalid,
    #[error("The service operation revision changed.")]
    #[serde(rename = "scope_revision_changed")]
    RevisionChanged,
    #[error("The selected operations changed since review.")]
    #[serde(rename = "scope_contract_changed")]
    ContractChanged,
    #[error("This selection requires an existing service grant.")]
    #[serde(rename = "scope_service_unavailable")]
    ServiceUnavailable,
    #[error("A selected endpoint is unavailable for this service.")]
    #[serde(rename = "scope_endpoint_unavailable")]
    EndpointUnavailable,
    #[error("selection.inputs must match the selected endpoints and their input rules.")]
    #[serde(rename = "scope_inputs_invalid")]
    InputsInvalid,
    #[error(
        "Use stable endpoint IDs for a service with endpoint rows. Other services accept explicit method and path rules."
    )]
    #[serde(rename = "scope_rules_invalid")]
    RulesInvalid,
    #[error(
        "Use one selection mode at a time. All operations and read_only exclude explicit selections and input limits."
    )]
    #[serde(rename = "scope_selection_mixed")]
    SelectionMixed,
    #[error("The selection exceeds the operation scope size limit.")]
    #[serde(rename = "scope_size_limit")]
    SizeLimit,
    #[error("Supply a specialist, granted service_id and a selection with the advertised fields.")]
    #[serde(rename = "scope_arguments_invalid")]
    ArgumentsInvalid,
    #[error(
        "Operation scope configuration is not enabled yet. Existing operation limits still apply."
    )]
    #[serde(rename = "scope_disabled")]
    Disabled,
    #[error("Widening operation access requires an owner action card")]
    #[serde(rename = "scope_widening")]
    Widening,
    #[error(
        "This confirmation cannot authorize the selection. Check the card and its retry_arguments."
    )]
    #[serde(rename = "scope_acknowledgement_invalid")]
    AcknowledgementInvalid,
    #[error("This caller cannot manage the requested operation scope.")]
    #[serde(rename = "scope_access_denied")]
    AccessDenied,
    #[error("The specialist or its authority changed. Read the current scope before retrying.")]
    #[serde(rename = "scope_conflict")]
    Conflict,
    #[error("NyxID could not confirm the operation change. Read the saved scope before retrying.")]
    #[serde(rename = "scope_write_unconfirmed")]
    WriteUnconfirmed,
}

impl ScopeReason {
    pub fn invalid(self, message: impl Into<String>) -> AppError {
        AppError::OperationScope {
            reason: self,
            source: Box::new(AppError::ValidationError(message.into())),
            revisions: None,
        }
    }

    pub fn conflict(self, expected: i64, current: i64) -> AppError {
        AppError::OperationScope {
            reason: self,
            source: Box::new(AppError::Conflict(self.to_string())),
            revisions: Some((expected, current)),
        }
    }

    pub fn details(self, revisions: Option<(i64, i64)>) -> Value {
        match revisions {
            Some((expected, current)) => {
                json!({"reason":self, "expected_revision":expected, "current_revision":current})
            }
            None => json!({"reason":self}),
        }
    }

    pub fn for_refusal(value: &Value) -> Self {
        match value["error"].as_str() {
            Some("acknowledgement_invalid") => Self::AcknowledgementInvalid,
            Some("conflict") => Self::Conflict,
            Some("not_found") => Self::ServiceUnavailable,
            Some("validation_error" | "bad_request") => Self::ArgumentsInvalid,
            Some(
                "forbidden"
                | "unauthorized"
                | "owner_only"
                | "orchestrator_only"
                | "collaboration_scope"
                | "shared_agent_scope"
                | "conversation_key_required"
                | "organization_grant_required"
                | "missing_access"
                | "access_request_denied",
            ) => Self::AccessDenied,
            _ => Self::WriteUnconfirmed,
        }
    }
}

//! In-memory service answers and bounded outcome metadata for chat.
//!
//! Every `ServiceToolOutcome` is constructed through this module so stages come
//! from a closed enum, `downstream_status` is restricted to wire responses,
//! error codes come solely from a closed server-owned allowlist, and operation
//! names are length-bounded and redacted when credential-shaped.

use serde_json::Value;

use crate::errors::{AppError, PoolAttemptTransportKind};
use crate::models::assistant_conversation::ServiceToolOutcome;
use crate::services::assistant_nyxagent::MAX_ACTIVITY_LABEL_CHARS;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ContinuationOwner {
    Caller,
    ExecutionProposal,
    AssistantProposal,
    Workspace,
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct PendingDecision {
    pub reason: &'static str,
    pub id: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub owner: ContinuationOwner,
}

impl std::fmt::Debug for PendingDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PendingDecision([REDACTED])")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StopReason {
    Revoked,
    TimeLimit,
    Denied,
    Expired,
    Cancelled,
}

#[derive(Debug, Default)]
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) enum Disposition {
    Answer,
    ToolError,
    Waiting(PendingDecision),
    NotSent,
    #[default]
    Failed,
}

#[derive(Default)]
pub(crate) struct ServiceToolResult {
    pub disposition: Disposition,
    pub stop_reason: Option<StopReason>,
    pub effects: Option<super::assistant_acknowledgement_service::ActionFacts>,
    pub content: Vec<Value>,
    pub is_error: bool,
    pub message: Option<String>,
}

impl std::fmt::Debug for ServiceToolResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceToolResult")
            .field("disposition", &self.disposition)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
pub(crate) struct ProgramCall {
    pub timer: Option<nyxid_programs::ActiveTime>,
    pub result: ServiceToolResult,
    pub pending: Option<PendingDecision>,
}

tokio::task_local! {
    pub(crate) static PROGRAM_CALL: std::cell::RefCell<ProgramCall>;
}

pub(crate) fn program_active() -> bool {
    PROGRAM_CALL.try_with(|_| ()).is_ok()
}

pub(super) fn pending_decision(
    reason: &'static str,
    id: &str,
    expires_at: chrono::DateTime<chrono::Utc>,
) {
    let _ = PROGRAM_CALL.try_with(|slot| {
        slot.borrow_mut().pending = Some(PendingDecision {
            reason,
            id: id.to_owned(),
            expires_at,
            owner: ContinuationOwner::Caller,
        })
    });
}

/// Maximum downstream error body inspected for a safe machine error code.
pub const MAX_DOWNSTREAM_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Closed outcome stage written to `ServiceToolOutcome::stage`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServiceToolStage {
    Downstream,
    ResponseBody,
    PolicyRefusal,
    InvalidRequest,
    ConnectionUnavailable,
    TransportUnreachable,
    TransportUnknown,
    TurnStopped,
}

impl ServiceToolStage {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Downstream => "downstream",
            Self::ResponseBody => "response_body",
            Self::PolicyRefusal => "policy_refusal",
            Self::InvalidRequest => "invalid_request",
            Self::ConnectionUnavailable => "connection_unavailable",
            Self::TransportUnreachable => "transport_unreachable",
            Self::TransportUnknown => "transport_unknown",
            Self::TurnStopped => "turn_stopped",
        }
    }

    const fn permits_downstream_status(self) -> bool {
        matches!(self, Self::Downstream | Self::ResponseBody)
    }
}

/// Complete service and proxy responses use the same refusal rule.
pub(crate) fn workspace_response_settled(ok: bool, status: u16) -> bool {
    match status {
        200..=299 => ok,
        400..=407 | 409..=499 => true,
        _ => false,
    }
}

/// A completed proposal can also hold an HTTP error. Older writers only
/// recorded a successful activity for a complete 2xx response. Never parse
/// the human sentence or infer success from the proposal state alone.
pub(crate) fn program_response_settled(
    status: Option<u16>,
    activity: Option<&str>,
    unconfirmed: bool,
) -> bool {
    if unconfirmed {
        return false;
    }
    match status {
        Some(200..=299) => activity.is_none_or(|value| value == "completed"),
        Some(status) => workspace_response_settled(true, status),
        None => activity == Some("completed"),
    }
}

/// A supervisor's final row state needs positive confirmation. A pending
/// asynchronous job can answer an ordinary program only after a complete
/// response. Old pending receipts carry no such evidence.
pub(crate) fn program_proposal_settled(
    state: &str,
    status: Option<u16>,
    activity: Option<&str>,
    failure: Option<&str>,
    supervisor: bool,
    accepted: bool,
) -> bool {
    let unconfirmed = matches!(
        failure,
        Some(
            "provider_application_rejected"
                | "provider_http_rejected"
                | "provider_application_unconfirmed"
        )
    ) || supervisor && activity != Some("completed");
    match state {
        "completed" => program_response_settled(status, activity, unconfirmed),
        "unknown" => {
            !supervisor
                && accepted
                && status == Some(202)
                && activity == Some("pending")
                && failure == Some("provider_completion_pending")
        }
        _ => false,
    }
}

/// Only changes need a known outcome. A downstream refusal requires the
/// complete response. A status received before a lost body is insufficient.
pub(super) fn workspace_action_settled(ok: bool, outcome: Option<&ServiceToolOutcome>) -> bool {
    use ServiceToolStage::*;
    let Some(outcome) = outcome else {
        // Native tools and completed proxy streams can have no service metadata.
        return ok;
    };
    let stage = outcome.stage.as_str();
    if stage == Downstream.as_str() {
        return outcome
            .downstream_status
            .is_some_and(|status| workspace_response_settled(ok, status));
    }
    // ResponseBody, TransportUnknown, TurnStopped and unfamiliar stages
    // cannot establish that the call was never sent.
    [
        PolicyRefusal,
        InvalidRequest,
        ConnectionUnavailable,
        TransportUnreachable,
    ]
    .iter()
    .any(|s| s.as_str() == stage)
}

/// Sanitize a published operation name (`endpoint.name` or `"request"`).
/// Credential-shaped names and control characters are omitted; long names are
/// capped to `MAX_ACTIVITY_LABEL_CHARS`.
pub fn sanitize_operation(operation: Option<&str>) -> Option<String> {
    let trimmed = operation?.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_control)
        || crate::services::assistant_skill_authoring::credential_shaped(trimmed)
    {
        return None;
    }
    Some(trimmed.chars().take(MAX_ACTIVITY_LABEL_CHARS).collect())
}

/// Construct a metadata-only `ServiceToolOutcome`.
///
/// `downstream_status` is structurally cleared unless `stage` is `Downstream`
/// or `ResponseBody`, preventing pre-dispatch refusals and transport errors
/// from ever fabricating an HTTP status.
pub fn build(
    stage: ServiceToolStage,
    downstream_status: Option<u16>,
    error_code: Option<&'static str>,
    operation: Option<&str>,
    connection_id: Option<String>,
) -> ServiceToolOutcome {
    ServiceToolOutcome {
        stage: stage.as_str().to_owned(),
        downstream_status: if stage.permits_downstream_status() {
            downstream_status
        } else {
            None
        },
        error_code: error_code.map(str::to_owned),
        operation: sanitize_operation(operation),
        connection_id: connection_id.filter(|id| !id.is_empty()),
    }
}

fn looks_like_html(body: &[u8]) -> bool {
    let without_bom = body.strip_prefix(b"\xef\xbb\xbf").unwrap_or(body);
    let trimmed = without_bom
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map_or(&[][..], |idx| &without_bom[idx..]);
    [b"<!doctype html".as_slice(), b"<html".as_slice()]
        .into_iter()
        .any(|tag| {
            trimmed
                .get(..tag.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(tag))
                && trimmed
                    .get(tag.len())
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
        })
}

fn allowlisted_downstream_error_code(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "not_authenticated" => Some("not_authenticated"),
        "sandbox_credential_setup_required" => Some("sandbox_credential_setup_required"),
        "unauthenticated" => Some("unauthenticated"),
        "unauthorized" => Some("unauthorized"),
        "invalid_token" => Some("invalid_token"),
        "expired_token" => Some("expired_token"),
        "token_expired" => Some("token_expired"),
        "invalid_grant" => Some("invalid_grant"),
        "invalid_client" => Some("invalid_client"),
        "invalid_credentials" => Some("invalid_credentials"),
        "authentication_required" => Some("authentication_required"),
        "session_expired" => Some("session_expired"),
        "forbidden" => Some("forbidden"),
        "access_denied" => Some("access_denied"),
        "permission_denied" => Some("permission_denied"),
        "insufficient_scope" => Some("insufficient_scope"),
        "insufficient_permissions" => Some("insufficient_permissions"),
        "temporarily_unavailable" => Some("temporarily_unavailable"),
        "provider_unavailable" => Some("provider_unavailable"),
        "provider_busy" => Some("provider_busy"),
        "provider_rejected" => Some("provider_rejected"),
        "draining" => Some("draining"),
        "service_unavailable" => Some("service_unavailable"),
        "unavailable" => Some("unavailable"),
        "overloaded" => Some("overloaded"),
        "upstream_unavailable" => Some("upstream_unavailable"),
        "upstream_timeout" => Some("upstream_timeout"),
        "gateway_timeout" => Some("gateway_timeout"),
        "timeout" => Some("timeout"),
        "deadline_exceeded" => Some("deadline_exceeded"),
        "bad_gateway" => Some("bad_gateway"),
        "internal" => Some("internal"),
        "internal_error" => Some("internal_error"),
        "internal_server_error" => Some("internal_server_error"),
        "server_error" => Some("server_error"),
        "not_found" => Some("not_found"),
        "resource_not_found" => Some("resource_not_found"),
        "channel_not_found" => Some("channel_not_found"),
        "bad_request" => Some("bad_request"),
        "invalid_request" => Some("invalid_request"),
        "invalid_argument" => Some("invalid_argument"),
        "invalid_arguments" => Some("invalid_arguments"),
        "invalid_parameter" => Some("invalid_parameter"),
        "validation_error" => Some("validation_error"),
        "conflict" => Some("conflict"),
        "already_exists" => Some("already_exists"),
        "precondition_failed" => Some("precondition_failed"),
        "payload_too_large" => Some("payload_too_large"),
        "unsupported_media_type" => Some("unsupported_media_type"),
        "method_not_allowed" => Some("method_not_allowed"),
        "unprocessable_entity" => Some("unprocessable_entity"),
        "rate_limited" => Some("rate_limited"),
        "rate_limit_exceeded" => Some("rate_limit_exceeded"),
        "too_many_requests" => Some("too_many_requests"),
        "quota_exceeded" => Some("quota_exceeded"),
        "insufficient_quota" => Some("insufficient_quota"),
        "desktop_unavailable" => Some("desktop_unavailable"),
        "desktop_busy" => Some("desktop_busy"),
        "desktop_runtime_unavailable" => Some("desktop_runtime_unavailable"),
        _ => None,
    }
}

/// Extract a closed, server-allowlisted error code from a bounded non-2xx,
/// non-HTML JSON downstream response body. Unknown provider codes yield `None`.
pub fn safe_downstream_error_code(
    status: u16,
    html_error_page: bool,
    body: &[u8],
) -> Option<&'static str> {
    if (200..300).contains(&status)
        || html_error_page
        || body.is_empty()
        || body.len() > MAX_DOWNSTREAM_ERROR_BODY_BYTES
        || looks_like_html(body)
    {
        return None;
    }
    let parsed: Value = serde_json::from_slice(body).ok()?;
    let candidates = [
        parsed.get("code").and_then(Value::as_str),
        parsed
            .get("error")
            .and_then(|err| err.get("code"))
            .and_then(Value::as_str),
        parsed.get("error").and_then(Value::as_str),
    ];
    candidates
        .into_iter()
        .flatten()
        .find_map(allowlisted_downstream_error_code)
}

fn allowlisted_policy_error_code(raw: &str) -> Option<&'static str> {
    match raw.trim() {
        "acknowledgement_required" => Some("acknowledgement_required"),
        "acknowledgement_denied" => Some("acknowledgement_denied"),
        "acknowledgement_invalid" => Some("acknowledgement_invalid"),
        "acknowledgement_stale" => Some("acknowledgement_stale"),
        "acknowledgement_unavailable" => Some("acknowledgement_unavailable"),
        "full_access_required" => Some("full_access_required"),
        "access_request_denied" => Some("access_request_denied"),
        "missing_access" => Some("missing_access"),
        "owner_only" => Some("owner_only"),
        "orchestrator_only" => Some("orchestrator_only"),
        "organization_grant_required" => Some("organization_grant_required"),
        "organization_agent_channel_unsupported" => Some("organization_agent_channel_unsupported"),
        "service_selection_required" => Some("service_selection_required"),
        "service_target_selection_required" => Some("service_target_selection_required"),
        "service_priority_required" => Some("service_priority_required"),
        "shared_consent_required" => Some("shared_consent_required"),
        "shared_connection_consent_required" => Some("shared_connection_consent_required"),
        "shared_connection_skipped" => Some("shared_connection_skipped"),
        "policy_unavailable" => Some("policy_unavailable"),
        "cma_turn_authentication_refused" => Some("cma_turn_authentication_refused"),
        "cma_authentication_refused" => Some("cma_authentication_refused"),
        "approval_denied" => Some("approval_denied"),
        "approval_required" => Some("approval_required"),
        "approval_expired" => Some("approval_expired"),
        "approval_cancelled" => Some("approval_cancelled"),
        "approval_wait_timed_out" => Some("approval_wait_timed_out"),
        "approval_unavailable" => Some("approval_unavailable"),
        "approval_creation_failed" => Some("approval_creation_failed"),
        "retry_duplicate_action" => Some("retry_duplicate_action"),
        "retry_evidence_requires_review" => Some("retry_evidence_requires_review"),
        "resource_confirmation_unavailable" => Some("resource_confirmation_unavailable"),
        "forbidden" => Some("forbidden"),
        "unauthorized" => Some("unauthorized"),
        "guest_forbidden" => Some("guest_forbidden"),
        "guest_operation_denied" => Some("guest_operation_denied"),
        "operation_scope_forbidden" => Some("operation_scope_forbidden"),
        "service_scope_forbidden" => Some("service_scope_forbidden"),
        "node_scope_forbidden" => Some("node_scope_forbidden"),
        "execution_permission_denied" => Some("execution_permission_denied"),
        "service_not_activated" => Some("service_not_activated"),
        "rate_limited" => Some("rate_limited"),
        "service_concurrency_limited" => Some("service_concurrency_limited"),
        _ => None,
    }
}

pub fn policy_error_code_from_json(value: &Value) -> Option<&'static str> {
    [
        value.get("error").and_then(Value::as_str),
        value.get("code").and_then(Value::as_str),
    ]
    .into_iter()
    .flatten()
    .find_map(allowlisted_policy_error_code)
}

/// Classify a server-authored `ToolResponseOrigin::AssistantPolicy` or gate refusal.
/// Always produces `PolicyRefusal` (or `TurnStopped` when a deferred approval
/// wait observed a stopped turn) with no `downstream_status`.
pub fn classify_policy_refusal_response(text: &str) -> (ServiceToolStage, &'static str) {
    match text {
        "The originating invocation turn was stopped or replaced" => {
            return classify_call_error(&AppError::AssistantTurnRequired);
        }
        "Operation denied by approval policy" => {
            return (ServiceToolStage::PolicyRefusal, "approval_denied");
        }
        "API key does not have access to this service"
        | "Scoped API keys cannot call platform services through MCP" => {
            return (ServiceToolStage::PolicyRefusal, "service_scope_forbidden");
        }
        "The owner's shared access does not permit this operation"
        | "Shared connection unavailable" => {
            return (ServiceToolStage::PolicyRefusal, "shared_access_forbidden");
        }
        _ => {}
    }
    let code = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|value| policy_error_code_from_json(&value))
        .unwrap_or("policy_refusal");
    (ServiceToolStage::PolicyRefusal, code)
}

pub fn approval_failure_code(reason: &str) -> &'static str {
    match reason {
        "Approval request expired" => "approval_expired",
        "Approval request timed out" => "approval_wait_timed_out",
        "Approval request was rejected" => "approval_denied",
        _ => "approval_unavailable",
    }
}

pub fn unreachable_error_code(error: &AppError) -> &'static str {
    match error {
        AppError::NodeOffline(_) => "node_offline",
        AppError::NodeNotFound(_) => "node_not_found",
        AppError::NodeHttpSignatureUnsupported => "node_http_signature_unsupported",
        AppError::PoolAttemptTransport(PoolAttemptTransportKind::ResolutionUnavailable) => {
            "pool_resolution_unavailable"
        }
        AppError::InvocationDiagnostic { source, .. }
        | AppError::BillingRecoveryWaiting { source }
        | AppError::BillingRecoveryFailed { source, .. }
        | AppError::RefreshRefused { source, .. } => unreachable_error_code(source),
        _ => "provider_unreachable",
    }
}

pub fn unknown_error_code(error: &AppError) -> &'static str {
    match error {
        AppError::NodeProxyTimeout => "node_proxy_timeout",
        AppError::WsProxyDownstream(_) => "node_stream_failed",
        AppError::Internal(message) if message.contains("Node stream") => "node_stream_failed",
        AppError::Internal(message) if message.contains("submission receipt") => {
            "submission_receipt_unavailable"
        }
        AppError::InvocationDiagnostic { source, .. }
        | AppError::BillingRecoveryWaiting { source }
        | AppError::BillingRecoveryFailed { source, .. }
        | AppError::RefreshRefused { source, .. } => unknown_error_code(source),
        _ => "provider_outcome_unknown",
    }
}

/// The program starts in NotSent. The forwarding boundary clears that
/// evidence before constructing a sender, even if it later returns an error.
pub(crate) fn program_unsent() -> bool {
    PROGRAM_CALL
        .try_with(|call| {
            let call = call.borrow();
            call.pending.is_none() && matches!(call.result.disposition, Disposition::NotSent)
        })
        .unwrap_or(false)
}

pub(crate) fn classify_call_error(error: &AppError) -> (ServiceToolStage, &'static str) {
    if program_unsent() {
        classify_program_pre_dispatch(error)
    } else {
        classify_app_error(error)
    }
}

/// Only for a proven unsent program refusal. A stop or an unknown outcome
/// would leave the workspace change open despite proof of non-dispatch.
pub(crate) fn classify_program_pre_dispatch(error: &AppError) -> (ServiceToolStage, &'static str) {
    use ServiceToolStage::*;
    match error {
        AppError::InvocationDiagnostic { source, .. }
        | AppError::BillingRecoveryWaiting { source }
        | AppError::BillingRecoveryFailed { source, .. }
        | AppError::RefreshRefused { source, .. } => classify_program_pre_dispatch(source),
        AppError::Conflict(_) => (InvalidRequest, "conflict"),
        AppError::ChannelPlatformError(_) => (ConnectionUnavailable, "channel_platform_error"),
        _ => match classify_app_error(error) {
            known @ (
                PolicyRefusal | InvalidRequest | ConnectionUnavailable | TransportUnreachable,
                _,
            ) => known,
            (TurnStopped, code) => (PolicyRefusal, code),
            (TransportUnknown, "provider_outcome_unknown") | (Downstream | ResponseBody, _) => {
                (TransportUnreachable, "execution_failed")
            }
            (TransportUnknown, code) => (TransportUnreachable, code),
        },
    }
}

/// Classify a non-transport `AppError` returned while resolving, admitting, or
/// dispatching a service tool call.
pub fn classify_app_error(error: &AppError) -> (ServiceToolStage, &'static str) {
    match error {
        AppError::InvocationDiagnostic { source, .. }
        | AppError::BillingRecoveryWaiting { source }
        | AppError::BillingRecoveryFailed { source, .. }
        | AppError::RefreshRefused { source, .. } => classify_app_error(source),

        AppError::AssistantTurnRequired | AppError::MachineTurnStopped => {
            (ServiceToolStage::TurnStopped, "turn_stopped")
        }
        AppError::AssistantModelAuthorityChanged => {
            (ServiceToolStage::TurnStopped, "authority_changed")
        }

        AppError::ProviderConnection { reason, .. } => {
            use crate::errors::ProviderConnectionFailure::*;
            match reason {
                Missing => (
                    ServiceToolStage::ConnectionUnavailable,
                    "provider_connection_required",
                ),
                Ended => (
                    ServiceToolStage::ConnectionUnavailable,
                    "provider_connection_ended",
                ),
                Temporary => (
                    ServiceToolStage::TransportUnreachable,
                    "provider_temporarily_unavailable",
                ),
                Unknown => (
                    ServiceToolStage::TransportUnreachable,
                    "provider_connection_check_failed",
                ),
            }
        }
        AppError::CredentialUnavailable(_) => (
            ServiceToolStage::ConnectionUnavailable,
            "credential_unavailable",
        ),
        AppError::OAuthAuthorityUnavailable => (
            ServiceToolStage::ConnectionUnavailable,
            "oauth_authority_unavailable",
        ),
        AppError::NodeCredentialMissing(_) => (
            ServiceToolStage::ConnectionUnavailable,
            "node_credential_missing",
        ),
        AppError::NodeCredentialDestinationMismatch => (
            ServiceToolStage::ConnectionUnavailable,
            "node_credential_destination_mismatch",
        ),
        AppError::RequiredServiceNotConnected { .. } | AppError::NotFound(_) => (
            ServiceToolStage::ConnectionUnavailable,
            "connection_unavailable",
        ),

        AppError::NodeOffline(_) => (ServiceToolStage::TransportUnreachable, "node_offline"),
        AppError::NodeNotFound(_) => (ServiceToolStage::TransportUnreachable, "node_not_found"),
        AppError::NodeHttpSignatureUnsupported => (
            ServiceToolStage::TransportUnreachable,
            "node_http_signature_unsupported",
        ),
        AppError::LarkTransferUnavailable => (
            ServiceToolStage::TransportUnreachable,
            "provider_unreachable",
        ),
        AppError::PoolAttemptTransport(
            PoolAttemptTransportKind::Connect | PoolAttemptTransportKind::NodeUnsent,
        ) => (
            ServiceToolStage::TransportUnreachable,
            "provider_unreachable",
        ),
        AppError::PoolAttemptTransport(PoolAttemptTransportKind::ResolutionUnavailable) => (
            ServiceToolStage::TransportUnreachable,
            "pool_resolution_unavailable",
        ),

        AppError::NodeProxyTimeout => (ServiceToolStage::TransportUnknown, "node_proxy_timeout"),
        AppError::WsProxyDownstream(_) => {
            (ServiceToolStage::TransportUnknown, "node_stream_failed")
        }
        AppError::PoolAttemptTransport(
            PoolAttemptTransportKind::Timeout
            | PoolAttemptTransportKind::AfterDispatch
            | PoolAttemptTransportKind::NodeTimeout
            | PoolAttemptTransportKind::NodeAfterDispatch,
        ) => (
            ServiceToolStage::TransportUnknown,
            "provider_outcome_unknown",
        ),

        AppError::RateLimited | AppError::RateLimitedWithRetry { .. } => {
            (ServiceToolStage::PolicyRefusal, "rate_limited")
        }
        AppError::ServiceConcurrencyLimited => (
            ServiceToolStage::PolicyRefusal,
            "service_concurrency_limited",
        ),
        AppError::InsufficientCredits => (ServiceToolStage::PolicyRefusal, "insufficient_credits"),
        AppError::WalletSuspended => (ServiceToolStage::PolicyRefusal, "wallet_suspended"),
        AppError::WalletPaymentReview => (ServiceToolStage::PolicyRefusal, "wallet_payment_review"),
        AppError::PlanEntitlementRequired(_) => {
            (ServiceToolStage::PolicyRefusal, "plan_entitlement_required")
        }
        AppError::BillingNotConfigured(_) => {
            (ServiceToolStage::PolicyRefusal, "billing_not_configured")
        }
        AppError::BillingProviderUnavailable(_) => (
            ServiceToolStage::PolicyRefusal,
            "billing_provider_unavailable",
        ),
        AppError::ApiKeyScopeForbidden(_) | AppError::OperationScope { .. } => {
            (ServiceToolStage::PolicyRefusal, "operation_scope_forbidden")
        }
        AppError::ApprovalRequired { .. } => (ServiceToolStage::PolicyRefusal, "approval_required"),
        AppError::ApprovalFailed { reason, .. } => (
            ServiceToolStage::PolicyRefusal,
            approval_failure_code(reason),
        ),
        AppError::ApprovalUnsupported => (ServiceToolStage::PolicyRefusal, "approval_unsupported"),
        AppError::ConsentRequired { .. } => (ServiceToolStage::PolicyRefusal, "consent_required"),
        AppError::AssistantMissingAccess(_) => (ServiceToolStage::PolicyRefusal, "missing_access"),
        AppError::Forbidden(_) | AppError::ForbiddenWithGuidance { .. } => {
            (ServiceToolStage::PolicyRefusal, "forbidden")
        }
        AppError::Unauthorized(_) | AppError::TokenExpired | AppError::AuthenticationFailed(_) => {
            (ServiceToolStage::PolicyRefusal, "unauthorized")
        }

        AppError::ToolOperationNotPublished => (
            ServiceToolStage::InvalidRequest,
            "tool_operation_not_published",
        ),
        AppError::WorkspaceDestinationsNotActivated => (
            ServiceToolStage::InvalidRequest,
            "workspace_destinations_not_activated",
        ),
        AppError::RequestBodyTooLarge { .. } => {
            (ServiceToolStage::InvalidRequest, "request_body_too_large")
        }
        AppError::InvalidTarget(_) => (ServiceToolStage::InvalidRequest, "invalid_destination"),
        AppError::BadRequest(_)
        | AppError::ValidationError(_)
        | AppError::InvalidScope(_)
        | AppError::ServiceSelectionInvalid { .. }
        | AppError::CmaJsonContentTypeRequired => {
            (ServiceToolStage::InvalidRequest, "invalid_tool_arguments")
        }

        _ => (ServiceToolStage::TransportUnknown, "execution_failed"),
    }
}

#[cfg(test)]
#[path = "service_tool_outcome_tests.rs"]
mod tests;

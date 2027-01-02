mod github_reads;
#[path = "mcp_lark_diagnostics.rs"]
mod lark_diagnostics;
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod program;
mod programs;
#[cfg(test)]
pub(crate) use programs::source_turn as program_source_for_test;
#[path = "mcp_tool_results.rs"]
mod retained_results;
#[path = "mcp_retry_identity.rs"]
mod retry_identity;
#[cfg(test)]
pub(crate) use retry_identity::workspace_call;
use std::convert::Infallible;
use std::time::Duration;

#[path = "async_service_operations.rs"]
pub(crate) mod async_operations;

use axum::body::Body;
use axum::extract::{Extension, State};
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode, header::CACHE_CONTROL};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::crypto::jwt;
use crate::models::mcp_session::{MCP_SESSION_COLLECTION, McpSessionRecord};
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::mw::auth::{self, AuthMethod};
use crate::mw::rate_limit::AuditIp;
use crate::services::{
    approval_service, audit_service, connect_link_service, mcp_service, notification_service,
    operation_descriptor, proxy_service, ssh_service, user_service_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};
use crate::turn_trace::{GuestServiceFailure, Stage};

use super::services_helpers::fetch_service;

// ---------------------------------------------------------------------------
// JSON-RPC 2.0 types
// ---------------------------------------------------------------------------

const JSONRPC_VERSION: &str = "2.0";
const MCP_PROTOCOL_VERSION: &str = "2025-11-25";

fn negotiated_protocol_version(params: Option<&serde_json::Value>) -> &'static str {
    match params
        .and_then(|params| params.get("protocolVersion"))
        .and_then(serde_json::Value::as_str)
    {
        Some("2025-06-18") => "2025-06-18",
        _ => MCP_PROTOCOL_VERSION,
    }
}

#[derive(Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: String,
    id: Option<serde_json::Value>,
    method: String,
    params: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct JsonRpcResponse {
    jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Serialize)]
struct JsonRpcError {
    code: i32,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    data: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Response helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToolOutcome {
    Completed,
    Error,
    PolicyRefusal,
    DecisionRequired,
}

#[derive(Clone)]
struct AutomaticServiceApprovalReceipt {
    auto: crate::services::assistant_acknowledgement_service::AutoAllowed,
    summary: String,
}

fn tool_succeeded(response: &Response) -> bool {
    response.status().is_success()
        && matches!(
            response.extensions().get::<ToolOutcome>(),
            Some(ToolOutcome::Completed)
        )
}

#[derive(Clone)]
struct ToolResultDigest(String);

#[derive(Clone, Copy)]
struct RpcFailureCode(i32);

fn tool_failure(response: &Response) -> Option<crate::models::assistant_conversation::ToolFailure> {
    use crate::models::assistant_conversation::ToolFailure;
    if tool_succeeded(response)
        || (response.status().is_success()
            && matches!(
                response.extensions().get::<ToolOutcome>(),
                Some(ToolOutcome::PolicyRefusal | ToolOutcome::DecisionRequired)
            ))
    {
        return None;
    }
    if let Some(failure) = response.extensions().get::<ToolFailure>() {
        return Some(failure.clone());
    }
    Some(ToolFailure {
        reason: None,
        kind: if let Some(code) = response.extensions().get::<RpcFailureCode>() {
            if code.0 == -32603 {
                "internal"
            } else {
                "refused"
            }
        } else if !response.status().is_success() {
            "internal"
        } else {
            "tool_error"
        }
        .into(),
        status: None,
    })
}

#[derive(Clone)]
struct ProviderDetail(String);

fn activity_failure(
    response: &Response,
) -> Option<crate::models::assistant_conversation::ActivityFailure> {
    Some(crate::models::assistant_conversation::ActivityFailure {
        classification: tool_failure(response)?,
        provider_detail: response
            .extensions()
            .get::<ProviderDetail>()
            .map(|detail| detail.0.clone()),
    })
}

fn result_digest(value: &serde_json::Value) -> ToolResultDigest {
    ToolResultDigest(crate::services::assistant_continuation::canonical_digest(
        value,
    ))
}

fn rpc_success(id: Option<serde_json::Value>, result: serde_json::Value) -> Response {
    let outcome = if result["isError"] == true {
        ToolOutcome::Error
    } else {
        ToolOutcome::Completed
    };
    let digest = result_digest(&result);
    let mut response = axum::Json(JsonRpcResponse {
        jsonrpc: JSONRPC_VERSION.into(),
        id,
        result: Some(result),
        error: None,
    })
    .into_response();
    response.extensions_mut().insert(digest);
    response.extensions_mut().insert(outcome);
    if matches!(outcome, ToolOutcome::Error) {
        response
            .extensions_mut()
            .insert(crate::models::assistant_conversation::ToolFailure {
                reason: None,
                kind: "tool_error".into(),
                status: None,
            });
    }
    response
}

fn rpc_error(id: Option<serde_json::Value>, code: i32, message: &str) -> Response {
    program::failure_message(message);
    let digest = result_digest(&serde_json::json!({"code": code, "message": message}));
    let mut response = axum::Json(JsonRpcResponse {
        jsonrpc: JSONRPC_VERSION.into(),
        id,
        result: None,
        error: Some(JsonRpcError {
            code,
            message: message.into(),
            data: None,
        }),
    })
    .into_response();
    response.extensions_mut().insert(digest);
    response.extensions_mut().insert(ToolOutcome::Error);
    response.extensions_mut().insert(RpcFailureCode(code));
    response
        .extensions_mut()
        .insert(crate::models::assistant_conversation::ToolFailure {
            reason: None,
            kind: if code == -32603 {
                "internal"
            } else {
                "refused"
            }
            .into(),
            status: None,
        });
    response
}

/// The session named by `Mcp-Session-Id` is unknown, expired, or not the
/// caller's. Streamable HTTP requires HTTP 404 here: MCP clients (Claude Code,
/// Codex) answer it by starting a new session with the credential they already
/// hold, while any other status surfaces as a failed call and leaves the
/// client stuck on the dead session.
fn session_not_found(id: Option<serde_json::Value>) -> Response {
    let mut response = rpc_error(id, -32002, "Invalid or expired session");
    *response.status_mut() = StatusCode::NOT_FOUND;
    response
}

/// MCP tool result (success or error are conveyed via `isError`, not JSON-RPC error).
fn tool_result(id: Option<serde_json::Value>, text: &str, is_error: bool) -> Response {
    if is_error {
        program::failure_message(text);
    }
    rpc_success(
        id,
        serde_json::json!({
            "content": [{ "type": "text", "text": text }],
            "isError": is_error,
        }),
    )
}

fn guest_service_failure(
    auth: &McpAuthContext,
    reason: GuestServiceFailure,
    mut response: Response,
) -> Response {
    if auth
        .chat
        .as_ref()
        .is_some_and(|chat| chat.is_org_channel_guest())
    {
        reason.record(Stage::Mcp, None);
        response
            .extensions_mut()
            .insert(crate::models::assistant_conversation::ToolFailure {
                kind: "tool_error".into(),
                reason: Some(reason.as_str().into()),
                status: None,
            });
    }
    response
}

fn operation_access_failure(
    auth: &McpAuthContext,
    request_id: Option<serde_json::Value>,
    error: &crate::errors::AppError,
) -> Response {
    let response = tool_result(request_id, &error.public_message(), true);
    if matches!(error, crate::errors::AppError::ApiKeyScopeForbidden(_)) {
        guest_service_failure(auth, GuestServiceFailure::GuestOperationDenied, response)
    } else {
        response
    }
}

fn concurrency_limited_response(id: Option<serde_json::Value>) -> Response {
    let error = crate::errors::AppError::ServiceConcurrencyLimited;
    let mut response = rpc_error(
        id,
        -32000,
        &format!(
            "{} ({}): {}",
            error.error_key(),
            error.error_code(),
            error.public_message()
        ),
    );
    *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
    response.headers_mut().insert(
        axum::http::header::RETRY_AFTER,
        axum::http::HeaderValue::from_static("1"),
    );
    response
}

fn request_body_too_large_tool_result(
    id: Option<serde_json::Value>,
    error: &crate::errors::AppError,
) -> Response {
    let message = format!(
        "{} ({}): {}",
        error.error_key(),
        error.error_code(),
        error.public_message()
    );
    tool_result(id, &message, true)
}

/// Check if the client's `Accept` header includes `text/event-stream`.
/// Used to decide whether we can send inline SSE notifications in POST responses
/// (Streamable HTTP transport).
fn accepts_sse(headers: &HeaderMap) -> bool {
    headers
        .get("accept")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.contains("text/event-stream"))
}

/// Return a tool result followed by JSON-RPC notifications in a single SSE
/// stream embedded in the POST response.  This allows clients to receive
/// `notifications/tools/list_changed` without depending on a separate GET SSE
/// channel (which is optional in Streamable HTTP transport).
fn tool_result_with_notifications(
    id: Option<serde_json::Value>,
    text: &str,
    is_error: bool,
    notifications: Vec<serde_json::Value>,
) -> Response {
    content_result_with_notifications(
        id,
        vec![serde_json::json!({ "type": "text", "text": text })],
        is_error,
        notifications,
    )
}

fn content_result(
    id: Option<serde_json::Value>,
    content: Vec<serde_json::Value>,
    is_error: bool,
) -> Response {
    rpc_success(
        id,
        serde_json::json!({ "content": content, "isError": is_error }),
    )
}

fn is_guest_chat(auth: &McpAuthContext) -> bool {
    auth.chat.as_ref().is_some_and(|chat| {
        chat.guest
            || chat.channel_guest.is_some()
            || chat
                .org_agent_access
                .as_ref()
                .and_then(|access| access.channel())
                .is_some_and(|channel| channel.execution().guest)
    })
}

async fn apply_meta_tool_discovery_filters(
    state: &AppState,
    auth: &McpAuthContext,
    services: &mut Vec<mcp_service::McpToolService>,
) -> crate::errors::AppResult<()> {
    crate::services::lark_attachment_tool::filter_discovery(
        &state.db,
        auth.chat.as_ref(),
        services,
    )
    .await?;
    crate::services::agent_operation_scope_service::filter_guest_catalog(
        &state.db,
        auth.chat.as_ref(),
        services,
    )
    .await?;
    crate::services::image_publication::filter_discovery(&state.db, auth.chat.as_ref(), services)
        .await?;
    crate::services::lark_base_attachment_read::filter_discovery(
        &state.db,
        auth.attachment_chat(),
        &auth.assistant_operation_scopes,
        services,
    )
    .await?;
    crate::services::agent_operation_scope_service::filter_catalog(
        &auth.assistant_operation_scopes,
        services,
    );
    Ok(())
}

/// Return the `UserService._id` only when this caller is a non-guest chat
/// caller whose `nyx__search_tools` would show this connection's ID.
/// Personal and organization channel guests always get `None`.
async fn visible_connection_id_for_chat(
    state: &AppState,
    auth: &McpAuthContext,
    service: &mcp_service::McpToolService,
) -> Option<String> {
    if auth.chat.is_none() || is_guest_chat(auth) {
        return None;
    }
    let mcp_service::McpToolSource::UserManaged {
        user_service_id, ..
    } = &service.source
    else {
        return None;
    };
    if !mcp_service_scope(auth).permits(service) || service.service_slug == "nyxid" {
        return None;
    }
    let mut candidate = vec![service.clone()];
    if apply_meta_tool_discovery_filters(state, auth, &mut candidate)
        .await
        .is_err()
    {
        return None;
    }
    (!candidate.is_empty() && !candidate[0].endpoints.is_empty()).then(|| user_service_id.clone())
}

fn service_tool_result_payload(
    content: Vec<serde_json::Value>,
    is_error: bool,
    outcome: Option<&crate::models::assistant_conversation::ServiceToolOutcome>,
    diagnostic: Option<&crate::services::invocation_diagnostic_service::IssuedHandle>,
) -> (serde_json::Value, ToolResultDigest) {
    let mut result = serde_json::json!({"content": content, "isError": is_error});
    // Progress tracks the business result, never random diagnostic or outcome metadata.
    let digest = result_digest(&result);
    let mut structured = serde_json::Map::new();
    if is_error && let Some(diagnostic) = diagnostic {
        result["content"]
            .as_array_mut()
            .expect("tool content array")
            .push(diagnostic.content());
        structured.insert(
            "nyxid_invocation_diagnostic".into(),
            serde_json::to_value(diagnostic).expect("diagnostic json"),
        );
    }
    if let Some(outcome) = outcome {
        structured.insert(
            "nyxid_service_outcome".into(),
            serde_json::to_value(outcome).expect("service tool outcome json"),
        );
    }
    if !structured.is_empty() {
        result["structuredContent"] = serde_json::Value::Object(structured);
    }
    (result, digest)
}

#[cfg_attr(not(test), allow(dead_code))]
fn content_result_with_diagnostic(
    id: Option<serde_json::Value>,
    content: Vec<serde_json::Value>,
    is_error: bool,
    diagnostic: Option<&crate::services::invocation_diagnostic_service::IssuedHandle>,
) -> Response {
    content_result_with_outcome_and_diagnostic(id, content, is_error, None, diagnostic)
}

fn content_result_with_outcome_and_diagnostic(
    id: Option<serde_json::Value>,
    content: Vec<serde_json::Value>,
    is_error: bool,
    outcome: Option<&crate::models::assistant_conversation::ServiceToolOutcome>,
    diagnostic: Option<&crate::services::invocation_diagnostic_service::IssuedHandle>,
) -> Response {
    let has_diagnostic = is_error && diagnostic.is_some();
    if !has_diagnostic && outcome.is_none() {
        return content_result(id, content, is_error);
    }
    let (result, digest) = service_tool_result_payload(content, is_error, outcome, diagnostic);
    let mut response = rpc_success(id, result);
    response.extensions_mut().insert(digest);
    if let Some(outcome) = outcome {
        response.extensions_mut().insert(outcome.clone());
    }
    if has_diagnostic {
        response
            .headers_mut()
            .append(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

fn chat_tool_result_with_outcome(
    auth: &McpAuthContext,
    id: Option<serde_json::Value>,
    text: &str,
    is_error: bool,
    mut outcome: crate::models::assistant_conversation::ServiceToolOutcome,
) -> Response {
    if is_error {
        program::failure_message(text);
    }
    if is_guest_chat(auth) {
        outcome.connection_id = None;
    }
    let outcome = auth.chat.is_some().then_some(outcome);
    content_result_with_outcome_and_diagnostic(
        id,
        vec![serde_json::json!({ "type": "text", "text": text })],
        is_error,
        outcome.as_ref(),
        None,
    )
}

async fn attach_chat_service_outcome_response(
    auth: &McpAuthContext,
    response: Response,
    default_stage: crate::services::service_tool_outcome::ServiceToolStage,
    pinned_error_code: Option<&'static str>,
    operation: Option<&str>,
    connection_id: Option<String>,
) -> Response {
    if auth.chat.is_none() {
        return response;
    }
    let connection_id = if is_guest_chat(auth) {
        None
    } else {
        connection_id
    };
    let (mut parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, usize::MAX).await else {
        let outcome = crate::services::service_tool_outcome::build(
            default_stage,
            None,
            pinned_error_code,
            operation,
            connection_id,
        );
        parts.extensions.insert(outcome);
        return Response::from_parts(parts, Body::empty());
    };
    let Ok(mut envelope) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        let outcome = crate::services::service_tool_outcome::build(
            default_stage,
            None,
            pinned_error_code,
            operation,
            connection_id,
        );
        parts.extensions.insert(outcome);
        return Response::from_parts(parts, Body::from(bytes));
    };
    let (stage, error_code) = match pinned_error_code {
        Some(code) => (default_stage, code),
        None if default_stage
            == crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal =>
        {
            let text = envelope
                .get("result")
                .and_then(|r| r.get("content"))
                .and_then(serde_json::Value::as_array)
                .and_then(|items| items.first())
                .and_then(|item| item.get("text"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            crate::services::service_tool_outcome::classify_policy_refusal_response(text)
        }
        None => (default_stage, "policy_refusal"),
    };
    let outcome = crate::services::service_tool_outcome::build(
        stage,
        None,
        Some(error_code),
        operation,
        connection_id,
    );
    parts.extensions.insert(outcome.clone());
    if let Some(result) = envelope
        .get_mut("result")
        .and_then(serde_json::Value::as_object_mut)
    {
        let structured = result
            .entry("structuredContent")
            .or_insert_with(|| serde_json::json!({}));
        if let Some(map) = structured.as_object_mut() {
            map.insert(
                "nyxid_service_outcome".into(),
                serde_json::to_value(&outcome).expect("service tool outcome json"),
            );
        }
    }
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(envelope.to_string()))
}

fn execution_error_service_outcome(
    execution: &crate::errors::AppResult<mcp_service::McpToolExecutionOutcome>,
    operation: &str,
    connection_id: Option<String>,
) -> Option<crate::models::assistant_conversation::ServiceToolOutcome> {
    use crate::services::service_tool_outcome as sto;
    match execution {
        Ok(mcp_service::McpToolExecutionOutcome::Response(_)) => None,
        Ok(mcp_service::McpToolExecutionOutcome::ProviderResponseBodyError {
            status,
            error_code,
            ..
        }) => Some(sto::build(
            sto::ServiceToolStage::ResponseBody,
            Some(*status),
            Some(error_code),
            Some(operation),
            connection_id,
        )),
        Ok(mcp_service::McpToolExecutionOutcome::ProviderUnreachable(error)) => Some(sto::build(
            sto::ServiceToolStage::TransportUnreachable,
            None,
            Some(sto::unreachable_error_code(error)),
            Some(operation),
            connection_id,
        )),
        Ok(mcp_service::McpToolExecutionOutcome::ProviderOutcomeUnknown(error)) => {
            Some(sto::build(
                sto::ServiceToolStage::TransportUnknown,
                None,
                Some(sto::unknown_error_code(error)),
                Some(operation),
                connection_id,
            ))
        }
        Ok(mcp_service::McpToolExecutionOutcome::ProgramPreDispatchError(error)) => {
            let (stage, code) = sto::classify_program_pre_dispatch(error);
            Some(sto::build(
                stage,
                None,
                Some(code),
                Some(operation),
                connection_id,
            ))
        }
        Err(error) => {
            let (stage, code) = sto::classify_call_error(error);
            Some(sto::build(
                stage,
                None,
                Some(code),
                Some(operation),
                connection_id,
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn tool_response_service_outcome(
    is_policy_refusal: bool,
    policy_text: &str,
    wire_status: Option<u16>,
    product_error_code: Option<&'static str>,
    body_error_code: Option<&'static str>,
    resource_materialization_failed: bool,
    operation: &str,
    connection_id: Option<String>,
) -> crate::models::assistant_conversation::ServiceToolOutcome {
    use crate::services::service_tool_outcome as sto;
    if is_policy_refusal {
        let (stage, code) = sto::classify_policy_refusal_response(policy_text);
        return sto::build(stage, None, Some(code), Some(operation), connection_id);
    }
    let Some(status) = wire_status else {
        return sto::build(
            sto::ServiceToolStage::TransportUnknown,
            None,
            Some("provider_outcome_unknown"),
            Some(operation),
            connection_id,
        );
    };
    if let Some(code) = body_error_code {
        return sto::build(
            sto::ServiceToolStage::ResponseBody,
            Some(status),
            Some(code),
            Some(operation),
            connection_id,
        );
    }
    if resource_materialization_failed && (200..300).contains(&status) {
        return sto::build(
            sto::ServiceToolStage::ResponseBody,
            Some(status),
            Some("response_validation_failed"),
            Some(operation),
            connection_id,
        );
    }
    let error_code = if (200..300).contains(&status) {
        None
    } else {
        product_error_code
    };
    sto::build(
        sto::ServiceToolStage::Downstream,
        Some(status),
        error_code,
        Some(operation),
        connection_id,
    )
}

#[allow(clippy::too_many_arguments)]
async fn service_response(
    state: &AppState,
    auth: &McpAuthContext,
    request_id: Option<serde_json::Value>,
    endpoint: &mcp_service::McpToolEndpoint,
    answer: program::ServiceToolResult,
    chat_outcome: Option<crate::models::assistant_conversation::ServiceToolOutcome>,
    diagnostic: Option<&crate::services::invocation_diagnostic_service::IssuedHandle>,
    notify: bool,
) -> Response {
    let is_error = answer.is_error;
    let (content, business_digest, projected_outcome) = if program::active() {
        let digest =
            result_digest(&serde_json::json!({"content":answer.content,"isError":is_error}));
        program::capture(answer);
        (Vec::new(), Some(digest), chat_outcome)
    } else if crate::services::lark_base_attachment_read::candidate(endpoint) {
        (answer.content, None, chat_outcome)
    } else {
        box_tool_future(|| {
            retained_results::project_with_outcome(
                state,
                auth,
                answer.content,
                is_error,
                chat_outcome,
            )
        })
        .await
    };
    let mut result = if notify {
        content_result_with_notifications_and_outcome_and_diagnostic(
            request_id,
            content,
            is_error,
            vec![serde_json::json!({
                "jsonrpc": JSONRPC_VERSION,
                "method": "notifications/tools/list_changed",
            })],
            projected_outcome.as_ref(),
            diagnostic,
        )
    } else {
        content_result_with_outcome_and_diagnostic(
            request_id,
            content,
            is_error,
            projected_outcome.as_ref(),
            diagnostic,
        )
    };
    if let Some(digest) = business_digest {
        result.extensions_mut().insert(digest);
    }
    result
}

fn classify_service_tool_response(
    response: &mut Response,
    is_policy_refusal: bool,
    failure: Option<crate::models::assistant_conversation::ToolFailure>,
    provider_detail: Option<String>,
) {
    if is_policy_refusal {
        response
            .extensions_mut()
            .remove::<crate::models::assistant_conversation::ToolFailure>();
        response.extensions_mut().insert(ToolOutcome::PolicyRefusal);
    } else if let Some(failure) = failure {
        response.extensions_mut().insert(failure);
        if let Some(detail) = provider_detail {
            response.extensions_mut().insert(ProviderDetail(detail));
        }
    }
}

/// Largest image embedded in an MCP result. NyxAgent caps a whole MCP
/// response at 2 MiB and base64 adds a third; larger images get a note only.
const MAX_INLINE_TOOL_IMAGE_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImageNoteDestination {
    App,
    Group { group_id: String },
    Chat { platform: String, threads: usize },
    ExecutionChannel,
    Trigger { run_id: String },
    TriggerChat { platform: String },
    AppViaTrigger,
}

pub(crate) fn image_destination(
    routing: &crate::services::assistant_nyxagent::AnswerRouting,
) -> ImageNoteDestination {
    use crate::services::assistant_nyxagent::PrimaryDestination;
    match &routing.primary {
        PrimaryDestination::App => ImageNoteDestination::App,
        PrimaryDestination::Group { group_id } => ImageNoteDestination::Group {
            group_id: group_id.clone(),
        },
        PrimaryDestination::ChannelEvent { origin } => ImageNoteDestination::Chat {
            platform: origin.platform.clone(),
            threads: 1,
        },
        PrimaryDestination::ChatUpdate { origins } => {
            origins.first().map_or(ImageNoteDestination::App, |origin| {
                ImageNoteDestination::Chat {
                    platform: origin.platform.clone(),
                    threads: origins.len(),
                }
            })
        }
        PrimaryDestination::ExecutionChannel { .. } => ImageNoteDestination::ExecutionChannel,
        PrimaryDestination::Trigger { run_id } => ImageNoteDestination::Trigger {
            run_id: run_id.clone(),
        },
    }
}

pub(crate) fn image_note(
    destination: &ImageNoteDestination,
    guest: bool,
    supported: bool,
    extra_chats: usize,
) -> String {
    const TAIL: &str = " NyxID shows the image to you after this response when this agent can view images; do not describe its contents before you have seen it.";
    let mut note = match destination {
        ImageNoteDestination::App
        | ImageNoteDestination::Group { .. }
        | ImageNoteDestination::ExecutionChannel
        | ImageNoteDestination::AppViaTrigger
        | ImageNoteDestination::Trigger { .. } =>
            " NyxID shows this image to the user under your reply in the NyxID app. Do not say it could not be displayed, was sent as base64, or was truncated.".to_owned(),
        ImageNoteDestination::Chat { platform, threads } => {
            let name = crate::services::channel_platform::platform_name(platform);
            let mut note = if supported {
                format!(" The user is reading this reply in their {name} chat: NyxID will send this image to that chat as a separate image message before your reply text (it is also kept under the reply in the NyxID app). You do not need to send, describe its location, or link it yourself. If an image cannot be sent to the chat, NyxID appends a note to your reply saying so; do not promise delivery yourself. Do not say it could not be displayed, was sent as base64, or was truncated.")
            } else {
                format!(" The user is reading this reply in their {name} chat, which cannot receive images from NyxID. Tell the user the image cannot be shown in {name}{}", if guest { "." } else { " and is available under this reply in the NyxID app." })
            };
            if *threads > 1 {
                note.push_str(&format!(" This reply and its images answer {threads} threads."));
            }
            if supported && extra_chats > 0 {
                note.push_str(&format!(" The same reply and images also go to {extra_chats} other chat(s) that asked this question."));
            }
            note
        }
        ImageNoteDestination::TriggerChat { platform } => {
            let name = crate::services::channel_platform::platform_name(platform);
            if supported {
                format!(" This automation's result is posted to the owner's {name} chat: NyxID will post this image there as a separate image message before the result text (it is also kept with the result in the automation's thread in the NyxID app). You do not need to send or link it. If an image cannot be posted, NyxID appends a note to the result saying so.")
            } else {
                format!(" This automation's result is posted to a {name} chat, which cannot receive images from NyxID; say the image is available in the automation's thread in the NyxID app.")
            }
        }
    };
    if !guest
        && matches!(
            destination,
            ImageNoteDestination::App
                | ImageNoteDestination::Group { .. }
                | ImageNoteDestination::AppViaTrigger
        )
    {
        note.push_str(" If the owner asked you to post to a chat, use nyxid__post_to_chat with include_images:true to include this turn's tool images in that post.");
    }
    note.push_str(TAIL);
    if guest && matches!(destination, ImageNoteDestination::Chat { .. }) {
        note.push_str(" This turn answers a chat member who is not the owner; the image goes only to that chat and never to anyone else.");
    }
    note
}

pub(crate) async fn resolved_image_destination(
    state: &AppState,
    owner: &str,
    routing: &crate::services::assistant_nyxagent::AnswerRouting,
) -> (ImageNoteDestination, bool) {
    let mut destination = image_destination(routing);
    let chat =
        crate::services::assistant_nyxagent::image_chat(&state.db, owner, &routing.primary).await;
    let (platform, public) = match chat {
        Ok(Some((platform, public))) => {
            if matches!(destination, ImageNoteDestination::Trigger { .. }) {
                destination = ImageNoteDestination::TriggerChat {
                    platform: platform.clone(),
                };
            } else if matches!(destination, ImageNoteDestination::ExecutionChannel) {
                destination = ImageNoteDestination::Chat {
                    platform: platform.clone(),
                    threads: 1,
                };
            }
            (Some(platform), public)
        }
        _ => match &destination {
            ImageNoteDestination::Chat { platform, .. } => (Some(platform.clone()), false),
            ImageNoteDestination::ExecutionChannel => {
                destination = ImageNoteDestination::App;
                (None, false)
            }
            ImageNoteDestination::Trigger { .. } => {
                destination = ImageNoteDestination::AppViaTrigger;
                (None, false)
            }
            _ => (None, false),
        },
    };
    let supported = !public
        && platform.is_some_and(|platform| {
            crate::services::channel_adapters::outbound_capabilities(
                &platform,
                &state.token_exchange_cache,
            )
            .media
            .outbound
            .contains(&crate::services::channel_platform::MediaKind::Image)
        });
    (destination, supported)
}

/// MCP content for a service tool response. The text note always comes first,
/// because some clients (NyxAgent) hand the whole result to the model as one
/// truncated string. Assistant chat keys get the image attached to the live
/// turn and the note only: NyxID supplies pixels through a capability-gated
/// continuation, so base64 would only crowd out the note. Other MCP callers
/// also get an image block.
async fn service_tool_content(
    state: &AppState,
    auth: &McpAuthContext,
    tool_name: &str,
    response: mcp_service::ToolResponse,
    result_query: Option<&str>,
) -> (
    Vec<serde_json::Value>,
    bool,
    Option<crate::models::assistant_conversation::ToolFailure>,
) {
    if response.is_policy_refusal() || response.is_lark_refusal() {
        return (
            vec![serde_json::json!({ "type": "text", "text": response.text })],
            true,
            None,
        );
    }
    let resource_note = if !program::active()
        && let (Some(chat), Some(read)) = (auth.chat.as_ref(), response.resources.as_ref())
    {
        match crate::services::assistant_resource_service::annotations(&state.db, chat, read).await
        {
            Ok(note) => note,
            Err(error) => {
                tracing::debug!(
                    code = error.error_code(),
                    "Optional image resource references unavailable"
                );
                String::new()
            }
        }
    } else {
        String::new()
    };
    let status = response.status;
    let is_error = !(200..300).contains(&status) || response.is_supervisor_write_unconfirmed();
    let guest_downstream_error = (400..600).contains(&status)
        && auth
            .chat
            .as_ref()
            .is_some_and(|chat| chat.is_org_channel_guest());
    if guest_downstream_error {
        GuestServiceFailure::DownstreamHttpError.record(Stage::Mcp, Some(status));
    }
    let Some(media) = response.media.as_ref().filter(|_| !is_error) else {
        let text = if is_error {
            response.service_error_text()
        } else if program::active() {
            response.text
        } else {
            let evidence = auth.chat.as_ref().and_then(|_| {
                response.resources.as_ref().and_then(|read| {
                    crate::services::notion_evidence::present(read, &response.text, result_query)
                })
            });
            let unavailable = if result_query.is_some() && evidence.is_none() {
                "Compact retrieval is unavailable for this source response; the ordinary source result follows.\n\n"
            } else {
                ""
            };
            format!(
                "{resource_note}{unavailable}{}",
                evidence.as_deref().unwrap_or(&response.text)
            )
        };
        return (
            vec![serde_json::json!({ "type": "text", "text": text })],
            is_error,
            is_error.then(|| crate::models::assistant_conversation::ToolFailure {
                reason: guest_downstream_error
                    .then(|| GuestServiceFailure::DownstreamHttpError.as_str().into()),
                kind: "service_status".into(),
                status: Some(status),
            }),
        );
    };
    let mut note = format!(
        "The tool returned an image ({}, {} bytes).",
        media.content_type,
        media.bytes.len()
    );
    let Some(chat) = auth.chat.as_ref() else {
        let mut content = Vec::with_capacity(2);
        if media.bytes.len() > MAX_INLINE_TOOL_IMAGE_BYTES {
            note.push_str(" It is too large to include in this result.");
            content.push(serde_json::json!({ "type": "text", "text": note }));
        } else {
            use base64::Engine as _;
            content.push(serde_json::json!({ "type": "text", "text": note }));
            content.push(serde_json::json!({
                "type": "image",
                "data": base64::engine::general_purpose::STANDARD.encode(&media.bytes),
                "mimeType": media.content_type,
            }));
        }
        return (content, false, None);
    };
    {
        match crate::services::assistant_nyxagent::attach_routed_image(
            &state.db,
            &state.encryption_keys,
            &chat.user_id,
            &chat.conversation_id,
            tool_name,
            &media.content_type,
            &media.bytes,
            true,
        )
        .await
        {
            Ok(Some(attached)) => {
                let (destination, supported) =
                    resolved_image_destination(state, &chat.user_id, &attached.routing).await;
                note.push_str(&image_note(
                    &destination,
                    attached.guest,
                    supported,
                    attached.routing.also.len(),
                ));
            }
            Ok(None) => note.push_str(
                " It could not be attached to the chat: no turn is running, the turn was stopped, or it already holds the maximum number of images.",
            ),
            Err(error) => {
                tracing::warn!(%error, "Failed to store assistant tool image");
                note.push_str(" It could not be attached to the chat.");
            }
        }
    }
    (
        vec![serde_json::json!({ "type": "text", "text": note })],
        false,
        None,
    )
}

fn content_result_with_notifications(
    id: Option<serde_json::Value>,
    content: Vec<serde_json::Value>,
    is_error: bool,
    notifications: Vec<serde_json::Value>,
) -> Response {
    content_result_with_notifications_and_diagnostic(id, content, is_error, notifications, None)
}

#[cfg_attr(not(test), allow(dead_code))]
fn content_result_with_notifications_and_diagnostic(
    id: Option<serde_json::Value>,
    content: Vec<serde_json::Value>,
    is_error: bool,
    notifications: Vec<serde_json::Value>,
    diagnostic: Option<&crate::services::invocation_diagnostic_service::IssuedHandle>,
) -> Response {
    content_result_with_notifications_and_outcome_and_diagnostic(
        id,
        content,
        is_error,
        notifications,
        None,
        diagnostic,
    )
}

fn content_result_with_notifications_and_outcome_and_diagnostic(
    id: Option<serde_json::Value>,
    content: Vec<serde_json::Value>,
    is_error: bool,
    notifications: Vec<serde_json::Value>,
    outcome: Option<&crate::models::assistant_conversation::ServiceToolOutcome>,
    diagnostic: Option<&crate::services::invocation_diagnostic_service::IssuedHandle>,
) -> Response {
    let (result, digest) = service_tool_result_payload(content, is_error, outcome, diagnostic);
    let result = JsonRpcResponse {
        jsonrpc: JSONRPC_VERSION.into(),
        id,
        result: Some(result),
        error: None,
    };

    let mut events: Vec<Result<Event, Infallible>> = Vec::with_capacity(1 + notifications.len());

    events.push(Ok(Event::default()
        .event("message")
        .data(serde_json::to_string(&result).unwrap_or_default())));

    for notification in notifications {
        events.push(Ok(Event::default()
            .event("message")
            .data(serde_json::to_string(&notification).unwrap_or_default())));
    }

    let mut response = Sse::new(tokio_stream::iter(events)).into_response();
    if is_error && diagnostic.is_some() {
        response
            .headers_mut()
            .append(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response.extensions_mut().insert(digest);
    if let Some(outcome) = outcome {
        response.extensions_mut().insert(outcome.clone());
    }
    response.extensions_mut().insert(if is_error {
        ToolOutcome::Error
    } else {
        ToolOutcome::Completed
    });
    response
}

/// MCP-formatted 401 with `WWW-Authenticate` pointing to the protected-resource
/// metadata endpoint (RFC 9728).
fn mcp_401(base_url: &str) -> Response {
    let body = serde_json::json!({
        "jsonrpc": JSONRPC_VERSION,
        "error": { "code": -32001, "message": "Authentication required" },
        "id": null,
    });

    Response::builder()
        .status(StatusCode::UNAUTHORIZED)
        // The domain-alias middleware swaps this exact value for the alias the
        // client connected through, so both share one constructor.
        .header(
            "www-authenticate",
            crate::mw::cookie_domain::mcp_resource_metadata_challenge(base_url),
        )
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .expect("failed to build 401 response")
}

fn mcp_403_insufficient_scope() -> Response {
    let body = serde_json::json!({
        "jsonrpc": JSONRPC_VERSION,
        "error": {
            "code": -32003,
            "message": format!(
                "Missing required scope for MCP access. Expected one of: {}, {}",
                auth::PROXY_SCOPE,
                auth::WIDE_PROXY_SCOPE
            ),
        },
        "id": null,
    });

    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .expect("failed to build 403 response")
}

/// 403 returned when an `x-api-key` lacks the scope required for MCP.
/// API keys currently only accept `proxy` (see `VALID_API_KEY_SCOPES`),
/// so the message names just that scope.
fn mcp_403_api_key_insufficient_scope() -> Response {
    let body = serde_json::json!({
        "jsonrpc": JSONRPC_VERSION,
        "error": {
            "code": -32003,
            "message": format!(
                "API key is missing the required scope for MCP access. Expected: {}",
                auth::PROXY_SCOPE
            ),
        },
        "id": null,
    });

    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .expect("failed to build 403 response")
}

/// JSON-RPC-style forbidden response for scope/binding violations.
fn rpc_scope_forbidden(id: Option<serde_json::Value>, message: &str) -> Response {
    rpc_error(id, -32003, message)
}

const ACTIVITY_RECORDING_RETRY: &str = "Tool execution could not be recorded; retry shortly";

fn untracked_discovery_allowed(name: Option<&str>) -> bool {
    matches!(
        name,
        Some("nyx__search_tools")
            | Some("nyx__discover_services")
            | Some("nyx__list_connected_services")
    )
}

// ---------------------------------------------------------------------------
// Auth helper (manual token validation, NOT AuthUser extractor)
// ---------------------------------------------------------------------------

/// Result of MCP authentication.
///
/// Carries the full API-key identity and scope fields so that MCP requests
/// honor the same agent-isolation model as the REST proxy path:
/// service/node allow-lists, per-agent credential bindings, per-agent rate
/// limits, and audit attribution.
#[derive(Debug, Clone)]
struct McpAuthContext {
    program_identity: Option<programs::Identity>,
    program_credentials: Option<std::sync::Arc<programs::Credentials>>,
    connection_cancellation: tokio_util::sync::CancellationToken,
    execution_permission:
        Option<std::sync::Arc<crate::services::execution_permission_dispatch::RequestContext>>,
    oauth_lineage: Option<crate::models::oauth_delegation_authority::OauthAuthorityLineage>,
    /// Derived only from verified OAuth claims or a live authenticated key.
    /// No source lookup occurs for unrelated tools; Machine admission is live.
    machine_source: Option<crate::services::machine_external_grant_service::VerifiedExternalSource>,
    caller_token: Option<proxy_service::CallerToken>,
    /// Verified request credential retained so this MCP caller can
    /// redeem an opaque invocation-diagnostic handle without exposing the key.
    diagnostic_credential: Option<proxy_service::CallerToken>,
    sender_constrained: bool,
    chat: Option<crate::services::assistant_acknowledgement_service::ChatAuthority>,
    account_acknowledged: bool,
    parent_session_id: Option<String>,
    scope: String,
    resource_uris: Option<Vec<String>>,
    user_id: String,
    auth_method: AuthMethod,
    acting_client_id: Option<String>,
    oauth_client_id: Option<String>,
    api_key_credential_id: Option<String>,
    approval_owner_user_id: Option<String>,
    /// True when auth was via `x-api-key`. API-key requests are stateless: each
    /// request authenticates independently, no MCP session is created or required.
    is_api_key: bool,
    /// True only for the scoped `nyxid_ag_` API-key class.
    api_key_id: Option<String>,
    api_key_name: Option<String>,
    /// If false, `allowed_service_ids` constrains which UserServices this request may call.
    allow_all_services: bool,
    /// If false, `allowed_node_ids` constrains which nodes this request may route through.
    allow_all_nodes: bool,
    allowed_service_ids: Vec<String>,
    /// Platform-provided catalog services an assistant chat key was allowed
    /// to use from a chat card. Empty for every other caller.
    allowed_platform_service_ids: Vec<String>,
    org_agent_access: Option<std::sync::Arc<crate::services::org_agent_service::RequestAccess>>,
    assistant_group_id: Option<String>,
    assistant_agent_owner_id: Option<String>,
    assistant_operation_scopes: crate::models::agent_operation_scope::OperationScopes,
    allowed_node_ids: Vec<String>,
    rate_limit_per_second: Option<u32>,
    rate_limit_burst: Option<u32>,
    ip_address: Option<String>,
    user_agent: Option<String>,
}

impl McpAuthContext {
    /// Only the leased async-watch caller uses this; ordinary MCP authentication
    /// retains the live-turn requirement for shared keys.
    fn from_watch_auth(auth: crate::mw::auth::AuthUser) -> Self {
        let mut context = Self::user(auth.user_id.to_string(), AuthMethod::ApiKey);
        context.execution_permission = auth.execution_permission.clone();
        context.chat = auth.assistant_chat.as_deref().cloned();
        context.scope = auth.scope;
        context.is_api_key = true;
        context.api_key_id = auth.api_key_id;
        context.api_key_name = auth.api_key_name;
        context.allow_all_services = auth.allow_all_services;
        context.allow_all_nodes = auth.allow_all_nodes;
        context.allowed_service_ids = auth.allowed_service_ids;
        context.allowed_node_ids = auth.allowed_node_ids;
        context.assistant_agent_owner_id = auth.assistant_agent_owner_id;
        context.assistant_operation_scopes = auth.assistant_operation_scopes;
        context.org_agent_access = auth.org_agent_access;
        context.rate_limit_per_second = auth.rate_limit_per_second;
        context.rate_limit_burst = auth.rate_limit_burst;
        context
    }

    fn attachment_chat(
        &self,
    ) -> Option<&crate::services::assistant_acknowledgement_service::ChatAuthority> {
        self.chat
            .as_ref()
            .filter(|_| self.is_api_key && self.auth_method == AuthMethod::ApiKey)
    }

    fn user(user_id: String, auth_method: AuthMethod) -> Self {
        Self {
            connection_cancellation: Default::default(),
            program_identity: None,
            program_credentials: None,
            execution_permission: None,
            oauth_lineage: None,
            machine_source: None,
            caller_token: None,
            diagnostic_credential: None,
            sender_constrained: false,
            chat: None,
            account_acknowledged: false,
            parent_session_id: None,
            scope: String::new(),
            resource_uris: None,
            user_id,
            auth_method,
            acting_client_id: None,
            oauth_client_id: None,
            api_key_credential_id: None,
            approval_owner_user_id: None,
            is_api_key: false,
            api_key_id: None,
            api_key_name: None,
            allow_all_services: true,
            allow_all_nodes: true,
            allowed_service_ids: Vec::new(),
            allowed_platform_service_ids: Vec::new(),
            org_agent_access: None,
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            allowed_node_ids: Vec::new(),
            rate_limit_per_second: None,
            rate_limit_burst: None,
            ip_address: None,
            user_agent: None,
        }
    }

    fn effective_approval_owner_user_id(&self) -> String {
        self.approval_owner_user_id
            .clone()
            .unwrap_or_else(|| self.user_id.clone())
    }

    fn billing_principal_user_id(&self) -> &str {
        if self.auth_method == AuthMethod::ServiceAccount {
            self.approval_owner_user_id
                .as_deref()
                .unwrap_or(&self.user_id)
        } else {
            &self.user_id
        }
    }

    /// Whether this auth is stateless for MCP session purposes: it must
    /// re-present its credential on every request rather than relying on a
    /// persisted MCP session. API keys are stateless, and so are relay tokens
    /// (`X-NyxID-User-Token`): a relay token must NOT be able to mint a
    /// long-lived Session that outlives its short TTL / agent-key revocation and
    /// silently upgrades to `AuthMethod::Session` (allow-all, approval-bypassing)
    /// on the session-fallback path. Forcing statelessness re-runs the relay
    /// liveness check and allowlist inheritance on every call.
    ///
    /// Delegated tokens carry the same hazard and then some. They are minted
    /// with a short TTL (300s on the assistant bridge), carry an actor plus
    /// service/node restriction claims, and their catalog authority is online-
    /// revocable through `CatalogDelegationGrant`. A persisted MCP session
    /// records none of that -- only the user id, activated services and a
    /// `proxy_authorized` bit -- so allowing one to be minted would let an
    /// expired, narrowly-scoped, approval-gated delegated token be replayed for
    /// up to 30 idle days as unrestricted `AuthMethod::Session`, which bypasses
    /// the approval flow outright (`approval_service::evaluate_and_check` is
    /// called with `bypass_approval_flow = true` for Session). Statelessness
    /// keeps every delegated call bound to a live, unexpired credential.
    fn is_stateless(&self) -> bool {
        self.is_api_key
            || self.auth_method == AuthMethod::Relay
            || self.auth_method == AuthMethod::Delegated
    }

    /// Whether an MCP session minted from this auth may later authenticate on
    /// its own once the bearer is missing or expired (the session-fallback
    /// path). The session records none of the token's restrictions, and
    /// `AuthMethod::Session` is allow-all and skips the approval flow, so only
    /// unrestricted first-party access tokens qualify. Tokens issued to an
    /// OAuth client (Codex, Claude, any DCR app), tokens narrowed to specific
    /// services or nodes, and service-account tokens keep their session for
    /// notifications but must re-present a live bearer on every request.
    fn allows_session_fallback(&self) -> bool {
        self.auth_method == AuthMethod::AccessToken
            && self.oauth_client_id.is_none()
            && self.allow_all_services
            && self.allow_all_nodes
    }

    fn approval_requester_type(&self) -> Option<&'static str> {
        match &self.auth_method {
            AuthMethod::ApiKey => Some("api_key"),
            AuthMethod::Delegated => Some("delegated"),
            AuthMethod::ServiceAccount => Some("service_account"),
            AuthMethod::AccessToken => Some("access_token"),
            AuthMethod::Relay => Some("relay"),
            AuthMethod::Session => None,
        }
    }

    fn approval_requester_id(&self) -> String {
        self.acting_client_id
            .clone()
            .unwrap_or_else(|| self.user_id.clone())
    }
}

fn mcp_extract_user_agent(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(String::from)
}

/// Extract and validate the request credentials, returning the user_id.
///
/// Auth precedence:
/// 1. `x-api-key` header (stateless, for headless integrations like n8n/Make/Zapier)
/// 2. `Authorization: Bearer <JWT>` (OAuth access token)
/// 3. `Mcp-Session-Id` header (session fallback; only when `session_fallback` is true)
///
/// When `session_fallback` is true (all methods except `initialize`), a
/// missing or expired JWT is tolerated only for sessions whose
/// `session_fallback_allowed` flag is set: those minted from unrestricted
/// first-party access tokens (see `McpAuthContext::allows_session_fallback`).
/// They survive past the short access-token TTL for up to 30 idle days.
/// Sessions minted from app-issued or restricted tokens, and legacy rows
/// without the flag, return 401 so the client re-presents its token.
///
/// On failure returns an MCP-formatted 401 response with `WWW-Authenticate`.
enum McpAuthentication {
    Ordinary(Box<McpAuthContext>),
    Public(Box<crate::services::platform_public_tools::PublicMcpAuthority>),
    ThreadInitialize,
}

async fn authenticate_mcp(
    state: &AppState,
    headers: &HeaderMap,
    session_fallback: bool,
) -> Result<McpAuthContext, Box<Response>> {
    authenticate_mcp_for_method(
        state,
        headers,
        None,
        session_fallback,
        axum::http::Method::POST,
    )
    .await
}

async fn authenticate_mcp_for_method(
    state: &AppState,
    headers: &HeaderMap,
    request_ip: Option<String>,
    session_fallback: bool,
    method: axum::http::Method,
) -> Result<McpAuthContext, Box<Response>> {
    match authenticate_mcp_or_public(
        state,
        headers,
        request_ip,
        session_fallback,
        false,
        method,
        None,
    )
    .await
    .map_err(Box::new)?
    {
        McpAuthentication::Ordinary(auth) => Ok(*auth),
        McpAuthentication::Public(_) | McpAuthentication::ThreadInitialize => {
            Err(Box::new(mcp_403_api_key_insufficient_scope()))
        }
    }
}

#[allow(clippy::result_large_err)]
async fn authenticate_mcp_or_public(
    state: &AppState,
    headers: &HeaderMap,
    request_ip: Option<String>,
    session_fallback: bool,
    allow_public: bool,
    method: axum::http::Method,
    thread_initialize: Option<&JsonRpcRequest>,
) -> Result<McpAuthentication, Response> {
    authenticate_request(
        state,
        request_ip,
        session_fallback,
        allow_public,
        method,
        RequestOrigin::Http(headers, thread_initialize),
    )
    .await
}

enum RequestOrigin<'a> {
    Http(&'a HeaderMap, Option<&'a JsonRpcRequest>),
    Program(&'a programs::Credentials),
}

async fn authenticate_request(
    state: &AppState,
    request_ip: Option<String>,
    session_fallback: bool,
    allow_public: bool,
    method: axum::http::Method,
    origin: RequestOrigin<'_>,
) -> Result<McpAuthentication, Response> {
    let (headers, thread_initialize, inner) = match origin {
        RequestOrigin::Http(headers, probe) => (headers, probe, false),
        // Only the exact credential already verified on this connection may
        // reuse its ingress proof. A one-use DPoP proof cannot be replayed.
        RequestOrigin::Program(original) => (original.headers(), None, true),
    };
    let request_ua = mcp_extract_user_agent(headers);

    // --- Try API key first (stateless auth for headless clients) ---
    if let Some(api_key_header) = headers.get("x-api-key") {
        let raw_key = api_key_header
            .to_str()
            .map_err(|_| mcp_401(&state.config.base_url))?;

        let verified = if inner {
            crate::services::key_service::observe_api_key(&state.db, raw_key).await
        } else {
            crate::services::key_service::validate_api_key(&state.db, raw_key).await
        };
        match verified {
            Ok((user_id, api_key, credential_id)) => {
                if allow_public
                    && api_key.purpose == crate::models::api_key::ApiKeyPurpose::PublicNyxbot
                {
                    return crate::services::platform_public_tools::authenticate(
                        &state.db,
                        &api_key,
                        credential_id.as_deref(),
                    )
                    .await
                    .map(|authority| McpAuthentication::Public(Box::new(authority)))
                    .map_err(IntoResponse::into_response);
                }
                if api_key.purpose == crate::models::api_key::ApiKeyPurpose::PermissionBound {
                    return Err(mcp_403_api_key_insufficient_scope());
                }
                // Scheduled keys require REST's durable-grant admission; MCP
                // cannot mint a downstream delegation token around that gate.
                auth::ensure_api_key_purpose_route(&api_key, "/mcp")
                    .map_err(axum::response::IntoResponse::into_response)?;
                if !auth::scope_allows_rest_proxy(&api_key.scopes) {
                    return Err(mcp_403_api_key_insufficient_scope());
                }
                let (user_id, enrollment) = verify_user_active_with_enrollment(state, user_id)
                    .await
                    .map_err(|response| *response)?;
                let probe = thread_initialize.filter(|_| {
                    credential_id.is_none()
                        && auth::is_assistant_conversation_key_candidate(&api_key)
                });
                let access_error = |error: crate::errors::AppError| {
                    if probe.is_some() && error.status_code() == StatusCode::NOT_FOUND {
                        mcp_401(&state.config.base_url)
                    } else {
                        error.into_response()
                    }
                };
                let org_agent_access =
                    crate::services::org_agent_service::resolve_credential_access(
                        &state.db, &api_key,
                    )
                    .await
                    .map_err(access_error)?;
                crate::services::org_group_service::validate_key(
                    &state.db,
                    &api_key,
                    org_agent_access.as_ref(),
                )
                .await
                .map_err(access_error)?;
                if let Some(request) = probe {
                    crate::services::assistant_acknowledgement_service::bound_thread_for_key(
                        &state.db,
                        &user_id,
                        &api_key.id,
                        api_key.state_version,
                        org_agent_access.as_ref(),
                    )
                    .await
                    .map_err(access_error)?
                    .ok_or_else(|| mcp_401(&state.config.base_url))?;
                    crate::mw::rate_limit::check_agent_rate_limit_raw(
                        &state.per_agent_limiter,
                        Some(&api_key.id),
                        api_key.rate_limit_per_second,
                        api_key.rate_limit_burst,
                    )
                    .await
                    .map_err(|error| app_error_to_rpc(request.id.clone(), &error))?;
                    return Ok(McpAuthentication::ThreadInitialize);
                }
                let mut chat = if auth::is_assistant_conversation_key_candidate(&api_key) {
                    crate::services::assistant_acknowledgement_service::chat_for_authenticated_key(
                        &state.db,
                        &api_key,
                        org_agent_access.as_ref(),
                    )
                    .await
                    .map_err(|error| match error {
                        crate::errors::AppError::AssistantTurnRequired => error.into_response(),
                        _ => mcp_401(&state.config.base_url),
                    })?
                } else {
                    None
                };
                if org_agent_access
                    .as_ref()
                    .is_some_and(|a| a.shared().is_some())
                    && chat.as_ref().is_none_or(|c| !c.turn_live || c.turn_stopped)
                {
                    return Err(mcp_401(&state.config.base_url));
                }
                // Platform grants are meaningful only for assistant chat keys.
                let platform_grants = if chat.is_some() {
                    api_key.allowed_platform_service_ids.clone()
                } else {
                    Vec::new()
                };
                let (allow_all_nodes, allowed_node_ids) =
                    crate::services::org_agent_service::key_nodes(
                        &state.db,
                        &api_key,
                        org_agent_access.as_deref(),
                    )
                    .await
                    .map_err(axum::response::IntoResponse::into_response)?;
                let execution_permission =
                    crate::services::execution_permission_dispatch::RequestContext::enrolled(
                        enrollment.or_else(|| {
                            chat.as_ref()
                                .and_then(|c| c.execution_task.as_ref())
                                .map(|_| 1)
                        }),
                        &user_id,
                        &api_key.id,
                        chat.as_ref(),
                    );
                if let Some(context) = &execution_permission {
                    context.bind_key(&api_key, credential_id.as_deref());
                }
                if let Some(chat) = chat.as_mut() {
                    chat.execution_permission = execution_permission.clone();
                }
                return Ok(McpAuthentication::Ordinary(Box::new(McpAuthContext {
                    connection_cancellation: Default::default(),
                    execution_permission: execution_permission.clone(),
                    oauth_lineage: None,
                    machine_source: if chat.is_none()
                        && !auth::is_assistant_conversation_key_candidate(&api_key)
                    {
                        crate::services::machine_external_grant_service::VerifiedExternalSource::from_verified_api_key(
                            &api_key, credential_id.as_deref()).ok()
                    } else {
                        None
                    },
                    caller_token: proxy_service::caller_bearer_token_for_downstream(headers, false),
                    diagnostic_credential: Some(proxy_service::CallerToken::from_verified(raw_key)),
                    sender_constrained: false,
                    scope: api_key.scopes.clone(),
                    resource_uris: None,
                    chat,
                    parent_session_id: None,
                    account_acknowledged: api_key
                        .scopes
                        .split_whitespace()
                        .any(|scope| scope == auth::ASSISTANT_ACCOUNT_SCOPE),
                    user_id,
                    auth_method: AuthMethod::ApiKey,
                    acting_client_id: None,
                    oauth_client_id: None,
                    api_key_credential_id: credential_id,
                    approval_owner_user_id: None,
                    is_api_key: true,
                    api_key_id: Some(api_key.id.clone()),
                    api_key_name: Some(api_key.name.clone()),
                    allow_all_services: api_key.allow_all_services,
                    allow_all_nodes,
                    allowed_service_ids:
                        crate::services::key_service::effective_allowed_service_ids_with_access(
                            &state.db,
                            &api_key,
                            org_agent_access.as_deref(),
                        )
                        .await
                        .map_err(axum::response::IntoResponse::into_response)?,
                    allowed_platform_service_ids: platform_grants,
                    org_agent_access: org_agent_access.clone(),
                    assistant_group_id: api_key.assistant_group_id.clone(),
                    assistant_agent_owner_id: api_key.assistant_agent_owner_id.clone(),
                    assistant_operation_scopes: org_agent_access
                        .as_ref()
                        .and_then(|a| a.shared())
                        .map_or_else(
                            || api_key.assistant_operation_scopes.clone(),
                            |a| a.operation_scopes(),
                        ),
                    allowed_node_ids,
                    rate_limit_per_second: api_key.rate_limit_per_second,
                    rate_limit_burst: api_key.rate_limit_burst,
                    ip_address: request_ip.clone(),
                    user_agent: request_ua.clone(),
                    program_identity: Some(programs::Identity::Key(api_key.state_version)),
                    program_credentials: Some(programs::Credentials::capture(headers)),
                })));
            }
            Err(error) if thread_initialize.is_some() && error.status_code().is_server_error() => {
                return Err(error.into_response());
            }
            Err(_) => return Err(mcp_401(&state.config.base_url)),
        }
    }

    let credential = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(auth::AccessScheme::parse);
    let token = credential.map(|(_, token)| token);
    let dpop = credential.is_some_and(|(scheme, _)| scheme == auth::AccessScheme::Dpop);

    // A raw API key must never acquire an unrelated stored MCP session via
    // bearer/JWT fallback. Public-purpose keys have no session authority.
    if let Some(token) = token.filter(|token| {
        token.starts_with(crate::crypto::token::AGENT_KEY_PREFIX) || token.starts_with("nyx_")
    }) {
        if dpop {
            return Err(mcp_401(&state.config.base_url));
        }
        if allow_public {
            let (_, key, child) = crate::services::key_service::validate_api_key(&state.db, token)
                .await
                .map_err(|_| mcp_401(&state.config.base_url))?;
            if key.purpose == crate::models::api_key::ApiKeyPurpose::PublicNyxbot {
                return crate::services::platform_public_tools::authenticate(
                    &state.db,
                    &key,
                    child.as_deref(),
                )
                .await
                .map(|authority| McpAuthentication::Public(Box::new(authority)))
                .map_err(IntoResponse::into_response);
            }
        }
        return Err(mcp_403_api_key_insufficient_scope());
    }

    // --- Try JWT-based auth ---
    if let Some((scheme, token)) = credential {
        match jwt::verify_token(&state.jwt_keys, &state.config, token) {
            Ok(claims) if claims.token_type == "access" => {
                scheme
                    .require_binding(&claims)
                    .map_err(|_| mcp_401(&state.config.base_url))?;
                let authority_user =
                    crate::services::oauth_token_authority_service::validate_claims_with_user_for_route(
                        &state.db, &claims,
                        "mcp",
                    )
                    .await
                    .map_err(|error| match error {
                        crate::errors::AppError::OAuthAuthorityUnavailable => error.into_response(),
                        _ => mcp_401(&state.config.base_url),
                    })?
                    // Keep only the assurance snapshot across later awaits.
                    .map(|user| (user.id, user.mfa_enabled));
                // Manual MCP authentication preserves the same sender-bound
                // proof checks as the REST extractor. It never turns a bound
                // token into an ordinary bearer for Machine execution.
                if !inner && let Some(cnf) = claims.cnf.as_ref() {
                    let request = axum::http::Request::builder()
                        .method(method.clone())
                        .uri("/mcp")
                        .body(())
                        .map_err(|_| mcp_401(&state.config.base_url))?;
                    let (mut parts, _) = request.into_parts();
                    parts.headers = headers.clone();
                    if let Some(jkt) = cnf.jkt.as_deref() {
                        auth::validate_dpop_bound_access(&parts, state, jkt)
                            .await
                            .map_err(|_| mcp_401(&state.config.base_url))?;
                    }
                    if let Some(x5t) = cnf.x5t_s256.as_deref() {
                        auth::validate_mtls_bound_access(&parts, state, x5t)
                            .map_err(|_| mcp_401(&state.config.base_url))?;
                    }
                }
                if !auth::scope_allows_rest_proxy(&claims.scope) {
                    return Err(mcp_403_insufficient_scope());
                }

                // Relay tokens: verify the originating agent key is still active
                // and resolve its service/node allowlist BEFORE `claims.sub` is
                // moved below. This MCP path previously built its auth context
                // without reading the relay scope claims, silently treating relay
                // tokens as unrestricted (allow_all); route it through the same
                // shared helper the HTTP middleware uses.
                let relay_key = if claims.relay == Some(true) {
                    Some(
                        auth::ensure_relay_agent_key_active(&state.db, &claims)
                            .await
                            .map_err(|_| mcp_401(&state.config.base_url))?,
                    )
                } else {
                    None
                };

                // Catalog authority is online-revocable. The MCP transport
                // intentionally uses manual authentication, so delegated
                // catalog tokens need the same live-grant check performed by
                // the AuthUser middleware. Ordinary legacy MCP tokens do not
                // carry this scope and retain their existing behavior.
                if claims.act.is_some()
                    && crate::services::catalog_delegation_service::scope_has_catalog_read(
                        &claims.scope,
                    )
                {
                    crate::services::catalog_delegation_service::validate_live_grant(
                        &state.db,
                        &state.config,
                        &claims,
                    )
                    .await
                    .map_err(|_| mcp_401(&state.config.base_url))?;
                }

                let auth_method = if claims.sa == Some(true) {
                    AuthMethod::ServiceAccount
                } else if claims.act.is_some() {
                    AuthMethod::Delegated
                } else if claims.relay == Some(true) {
                    AuthMethod::Relay
                } else {
                    AuthMethod::AccessToken
                };

                // Service accounts retain their own authority check. First-party
                // bearer assurance reuses the active user from OAuth authority
                // validation so this request loads the user only once.
                let (user_id, approval_owner_user_id) = if claims.sa == Some(true) {
                    let (sa_id, owner_id) = verify_service_account_active(state, &claims).await?;
                    (sa_id, Some(owner_id))
                } else if auth_method == AuthMethod::AccessToken && claims.client_id.is_none() {
                    let (user_id, mfa_enabled) = authority_user
                        .as_ref()
                        .ok_or_else(|| mcp_401(&state.config.base_url))?;
                    Box::pin(
                        crate::services::session_authority::mfa_assurance_for_active_user(
                            &state.db,
                            user_id,
                            *mfa_enabled,
                            claims.sid.as_deref(),
                        ),
                    )
                    .await
                    .map_err(|_| mcp_401(&state.config.base_url))?;
                    (claims.sub.clone(), None)
                } else {
                    (verify_user_active(state, claims.sub.clone()).await?, None)
                };

                let mut ctx = McpAuthContext::user(user_id, auth_method.clone());
                if matches!(
                    auth_method,
                    AuthMethod::AccessToken | AuthMethod::Delegated | AuthMethod::ServiceAccount
                ) {
                    ctx.program_identity = Some(programs::Identity::Access(std::sync::Arc::new(
                        claims.clone(),
                    )));
                }
                ctx.program_credentials = Some(programs::Credentials::capture(headers));
                ctx.sender_constrained = claims.cnf.is_some();
                if auth_method == AuthMethod::AccessToken && claims.client_id.is_none() {
                    ctx.parent_session_id = claims.sid.clone();
                }
                if claims.resources.as_ref().is_none_or(|resources| {
                    // Existing OAuth issuance serializes an omitted RFC 8707
                    // resource as Some([]). Only a nonempty list narrows the
                    // audience; Machine scope and protected consent still apply.
                    resources.is_empty()
                        || resources.iter().any(|resource| {
                            crate::services::oauth_resource_service::is_mcp_resource(
                                &state.config,
                                resource,
                            )
                        })
                }) {
                    ctx.machine_source = crate::services::machine_external_grant_service::VerifiedExternalSource::from_verified_oauth(&claims).ok();
                }
                ctx.caller_token =
                    proxy_service::caller_bearer_token_for_downstream(headers, false);
                if matches!(
                    ctx.auth_method,
                    AuthMethod::AccessToken | AuthMethod::Delegated
                ) {
                    ctx.allow_all_services = claims.allow_all_services.unwrap_or(true);
                    ctx.allow_all_nodes = claims.allow_all_nodes.unwrap_or(true);
                    ctx.allowed_service_ids =
                        claims.allowed_service_ids.clone().unwrap_or_default();
                    ctx.allowed_node_ids = claims.allowed_node_ids.clone().unwrap_or_default();
                }
                if let Some((
                    allow_all_services,
                    allow_all_nodes,
                    allowed_service_ids,
                    allowed_node_ids,
                    api_key_id,
                    api_key_name,
                )) = relay_key
                    .as_ref()
                    .map(|_| auth::relay_scope_from_claims(&claims))
                {
                    ctx.allow_all_services = allow_all_services;
                    ctx.allow_all_nodes = allow_all_nodes;
                    ctx.allowed_service_ids = allowed_service_ids;
                    ctx.allowed_node_ids = allowed_node_ids;
                    ctx.api_key_id = api_key_id;
                    ctx.api_key_name = api_key_name;
                }
                ctx.oauth_client_id = claims.client_id.clone();
                if let Some(key) = relay_key {
                    crate::services::org_agent_service::validate_key(
                        &state.db,
                        &key.user_id,
                        key.assistant_agent_owner_id.as_deref(),
                    )
                    .await
                    .map_err(axum::response::IntoResponse::into_response)?;
                    if key
                        .assistant_agent_owner_id
                        .as_deref()
                        .is_some_and(|owner| owner != key.user_id)
                    {
                        return Err(mcp_401(&state.config.base_url));
                    }
                    let is_conversation_key = auth::is_assistant_conversation_key_candidate(&key);
                    ctx.assistant_agent_owner_id = key.assistant_agent_owner_id.clone();
                    ctx.assistant_operation_scopes = key.assistant_operation_scopes;
                    if is_conversation_key {
                        ctx.chat = crate::services::assistant_acknowledgement_service::chat_for_key_version(
                            &state.db,
                            &ctx.user_id,
                            ctx.api_key_id.as_deref(),
                            key.state_version,
                            None,
                        )
                        .await
                        .map_err(|_| mcp_401(&state.config.base_url))?;
                    }
                }
                ctx.oauth_lineage = jwt::authority_lineage(&claims);
                ctx.scope = claims.scope.clone();
                // REST service-account authentication has no resource claims.
                if ctx.auth_method != AuthMethod::ServiceAccount {
                    ctx.resource_uris = claims.resources.clone();
                }
                ctx.acting_client_id = claims.act.map(|a| a.sub);
                ctx.approval_owner_user_id = approval_owner_user_id;
                ctx.ip_address = request_ip.clone();
                ctx.user_agent = request_ua.clone();
                return Ok(McpAuthentication::Ordinary(Box::new(ctx)));
            }
            Err(_) if session_fallback && !dpop => {
                // Any JWT error (expired, invalid issuer, etc.) -- fall through
                // to session-based auth. The MCP session ID is the real auth
                // mechanism for long-lived connections; the JWT is only needed
                // for the initial `initialize` call.
            }
            _ => return Err(mcp_401(&state.config.base_url)),
        }
    } else if !session_fallback {
        // No token at all and session fallback not allowed (initialize)
        return Err(mcp_401(&state.config.base_url));
    }

    // --- Session-based auth fallback ---
    let session_id = headers.get("mcp-session-id").and_then(|v| v.to_str().ok());

    if let Some(sid) = session_id
        && let Some(session) = state
            .mcp_sessions
            .get_for_auth(sid)
            .await
            .map_err(|error| {
                tracing::error!(%error, "Failed to load MCP session for authentication");
                rpc_error(None, -32603, "Internal error")
            })?
    {
        if !session.proxy_authorized {
            return Err(mcp_403_insufficient_scope());
        }
        // Sessions created by restricted or client-issued tokens (and legacy
        // rows without the flag) cannot stand in for the bearer: a 401 makes
        // the client refresh and re-present a token whose restrictions apply.
        if !session.session_fallback_allowed {
            return Err(mcp_401(&state.config.base_url));
        }
        Box::pin(crate::services::session_authority::mcp_fallback_assurance(
            &state.db, sid, &session,
        ))
        .await
        .map_err(|_| mcp_401(&state.config.base_url))?;
        let user_id = session.user_id;
        let mut ctx = McpAuthContext::user(user_id, AuthMethod::Session);
        ctx.program_identity = Some(programs::Identity::Session);
        ctx.program_credentials = Some(programs::Credentials::capture(headers));
        ctx.parent_session_id = session.parent_session_id;
        ctx.ip_address = request_ip;
        ctx.user_agent = request_ua;
        return Ok(McpAuthentication::Ordinary(Box::new(ctx)));
    }

    Err(mcp_401(&state.config.base_url))
}

/// Check that a user account exists and is active.
#[allow(clippy::result_large_err)]
async fn verify_user_active(state: &AppState, user_id: String) -> Result<String, Response> {
    Ok(verify_user_active_with_enrollment(state, user_id)
        .await
        .map_err(|response| *response)?
        .0)
}
async fn verify_user_active_with_enrollment(
    state: &AppState,
    user_id: String,
) -> Result<(String, Option<u32>), Box<Response>> {
    let user = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": &user_id })
        .await
        .map_err(|_| Box::new(rpc_error(None, -32603, "Internal error")))?;

    match user {
        Some(u) if u.is_active => Ok((
            user_id,
            state.execution_enrollment.candidate(&u, &[]).then_some(1),
        )),
        _ => Err(Box::new(mcp_401(&state.config.base_url))),
    }
}

/// Check that a service account exists and is active.
#[allow(clippy::result_large_err)]
async fn verify_service_account_active(
    state: &AppState,
    claims: &jwt::Claims,
) -> Result<(String, String), Response> {
    let sa = crate::services::service_account_service::validate_access_token(&state.db, claims)
        .await
        .map_err(|_| mcp_401(&state.config.base_url))?;
    if sa.purpose != crate::models::service_account::ServiceAccountPurpose::General {
        return Err(mcp_403_insufficient_scope());
    }
    Ok((sa.id.clone(), sa.effective_owner_user_id().to_string()))
}

/// Extract the `Mcp-Session-Id` header value.
#[allow(clippy::result_large_err)]
fn require_session(headers: &HeaderMap) -> Result<String, Response> {
    headers
        .get("mcp-session-id")
        .and_then(|v| v.to_str().ok())
        .map(String::from)
        .ok_or_else(|| rpc_error(None, -32002, "Mcp-Session-Id header required"))
}

/// Validate session exists and belongs to user, then touch it.
#[allow(clippy::result_large_err)]
async fn validate_session(
    state: &AppState,
    session_id: &str,
    user_id: &str,
    request_id: Option<serde_json::Value>,
) -> Result<(), Response> {
    let valid = state
        .mcp_sessions
        .validate(session_id, user_id)
        .await
        .map_err(|error| {
            tracing::error!(%error, "Failed to validate MCP session");
            rpc_error(request_id.clone(), -32603, "Internal error")
        })?;
    if !valid {
        return Err(session_not_found(request_id));
    }
    let touched = state
        .mcp_sessions
        .touch(session_id)
        .await
        .map_err(|error| {
            tracing::error!(%error, "Failed to persist MCP session activity");
            rpc_error(request_id.clone(), -32603, "Internal error")
        })?;
    if !touched {
        return Err(session_not_found(request_id));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Notification helper
// ---------------------------------------------------------------------------

/// True when the caller is an API key with any scope restriction (either a
/// service or node allow-list). Such callers must not reach SSH meta-tools,
/// which have no per-service/per-node binding to enforce against.
fn is_scoped_api_key(auth: &McpAuthContext) -> bool {
    !auth.assistant_operation_scopes.is_empty()
        || (auth.is_api_key && (!auth.allow_all_services || !auth.allow_all_nodes))
}

fn mcp_service_scope(auth: &McpAuthContext) -> mcp_service::ServiceScope<'_> {
    mcp_service::caller_service_scope(
        &auth.user_id,
        auth.assistant_agent_owner_id.as_deref(),
        auth.org_agent_access.as_deref(),
        auth.chat.as_ref(),
        auth.allow_all_services,
        auth.allowed_service_ids.as_slice(),
    )
}

#[cfg(test)]
pub(crate) async fn external_machine_source_for_test(
    state: &AppState,
    raw_key: &str,
) -> crate::errors::AppResult<crate::services::machine_external_grant_service::VerifiedExternalSource>
{
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-api-key",
        axum::http::HeaderValue::from_str(raw_key)
            .map_err(|_| crate::errors::AppError::MachineNotAllowed)?,
    );
    authenticate_mcp(state, &headers, false)
        .await
        .map_err(|_| crate::errors::AppError::MachineNotAllowed)?
        .machine_source
        .ok_or(crate::errors::AppError::MachineNotAllowed)
}

#[cfg(test)]
pub(crate) async fn external_machine_oauth_source_for_test(
    state: &AppState,
    bearer: &str,
) -> crate::errors::AppResult<crate::services::machine_external_grant_service::VerifiedExternalSource>
{
    let mut headers = HeaderMap::new();
    headers.insert(
        axum::http::header::AUTHORIZATION,
        axum::http::HeaderValue::from_str(&format!("Bearer {bearer}"))
            .map_err(|_| crate::errors::AppError::MachineNotAllowed)?,
    );
    authenticate_mcp(state, &headers, false)
        .await
        .map_err(|_| crate::errors::AppError::MachineNotAllowed)?
        .machine_source
        .ok_or(crate::errors::AppError::MachineNotAllowed)
}

/// One tool call of a conversation key through the real handler, for tests in
/// other modules. Returns the JSON-RPC answer.
#[cfg(test)]
pub(crate) async fn chat_tool_for_test(
    state: &AppState,
    auth: &crate::mw::auth::AuthUser,
    tool: &str,
    arguments: serde_json::Value,
) -> serde_json::Value {
    chat_tool_json_for_test(state, auth, tool, &arguments.to_string()).await
}

#[cfg(test)]
pub(crate) async fn chat_tool_json_for_test(
    state: &AppState,
    auth: &crate::mw::auth::AuthUser,
    tool: &str,
    arguments_json: &str,
) -> serde_json::Value {
    let response = Box::pin(handle_tools_call(
        state,
        &McpAuthContext::from_watch_auth(auth.clone()),
        None,
        &JsonRpcRequest {
            jsonrpc: "2.0".into(),
            id: Some(serde_json::json!(1)),
            method: "tools/call".into(),
            params: Some(serde_json::json!({"name":"nyx__call_tool",
            "arguments":{"tool_name":tool,"arguments_json":arguments_json}})),
        },
        false,
        crate::services::billing::route_inventory::internal_node_dispatch_permit(),
    ))
    .await;
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&body).unwrap()
}

#[cfg(test)]
pub(super) async fn assert_oauth_service_scope(
    state: &AppState,
    access_token: &str,
    expected_ids: &[String],
) {
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {access_token}").parse().unwrap(),
    );
    let auth = authenticate_mcp(state, &headers, false).await.unwrap();
    assert!(!auth.allow_all_services);
    assert_eq!(auth.allowed_service_ids, expected_ids);
    assert!(matches!(
        mcp_service_scope(&auth),
        mcp_service::ServiceScope::Allowed(ids) if ids == expected_ids
    ));
}

/// Names of tools that SSH-gate on agent scope.
const SSH_META_TOOL_NAMES: &[&str] = &["nyx__ssh_exec", "nyx__ssh_list_services"];

#[path = "mcp_chat_ssh.rs"]
mod chat_ssh;

/// Drop user-managed services the caller is not scoped to, and reject all
/// platform services. Scoped API keys and relay tokens are UserService-only,
/// matching the REST proxy check in `execute_proxy_inner`; unrestricted
/// OAuth/session callers keep every service.
fn filter_services_by_scope(
    services: Vec<mcp_service::McpToolService>,
    auth: &McpAuthContext,
) -> Vec<mcp_service::McpToolService> {
    if auth.allow_all_services {
        return services;
    }
    services
        .into_iter()
        .filter(|svc| match &svc.source {
            mcp_service::McpToolSource::UserManaged { .. } => {
                auth.allowed_service_ids.contains(&svc.service_id)
            }
            mcp_service::McpToolSource::Platform { .. } | mcp_service::McpToolSource::Internal => {
                false
            }
        })
        .collect()
}

/// Return an error response when the authenticated API key does not have
/// access to this service. Mirrors `AppError::ApiKeyScopeForbidden` framing.
#[allow(clippy::result_large_err)]
fn ensure_service_in_scope(
    auth: &McpAuthContext,
    service: &mcp_service::McpToolService,
    request_id: Option<serde_json::Value>,
) -> Result<(), Response> {
    if auth.allow_all_services {
        return Ok(());
    }
    match &service.source {
        mcp_service::McpToolSource::UserManaged { .. }
            if auth.allowed_service_ids.contains(&service.service_id) =>
        {
            Ok(())
        }
        // An assistant chat key may hold platform grants the owner allowed
        // from a chat card; visibility was checked when the service resolved.
        mcp_service::McpToolSource::Platform { .. }
            if auth.chat.is_some()
                && auth
                    .allowed_platform_service_ids
                    .contains(&service.service_id) =>
        {
            Ok(())
        }
        mcp_service::McpToolSource::UserManaged { .. } => Err(tool_result(
            request_id,
            "API key does not have access to this service",
            true,
        )),
        mcp_service::McpToolSource::Internal | mcp_service::McpToolSource::Platform { .. } => {
            Err(tool_result(
                request_id,
                "Scoped API keys cannot call platform services through MCP",
                true,
            ))
        }
    }
}

fn tools_list_changed_notification() -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": JSONRPC_VERSION,
        "method": "notifications/tools/list_changed",
    })
}

// ---------------------------------------------------------------------------
// POST /mcp -- JSON-RPC request handler
// ---------------------------------------------------------------------------

pub async fn mcp_post(
    State(state): State<AppState>,
    Extension(billing_route_policy): Extension<
        crate::services::billing::route_inventory::BillingRoutePolicy,
    >,
    request: Request<Body>,
) -> Response {
    crate::services::job_health::mongo::scope(mcp_post_inner(state, billing_route_policy, request))
        .await
}

async fn mcp_post_inner(
    mut state: AppState,
    billing_route_policy: crate::services::billing::route_inventory::BillingRoutePolicy,
    request: Request<Body>,
) -> Response {
    use crate::services::job_health::assistant::interval;
    let start = tokio::time::Instant::now();
    let cancellation = crate::downstream_disconnect::request_cancellation(&request);
    let AuditIp(request_ip) =
        AuditIp::from_transport(request.headers(), request.extensions(), &state);
    let headers = request.headers().clone();
    let body = match super::body_limit::read_request_body(
        request,
        state.config.proxy_max_body_size,
        "MCP",
    )
    .await
    {
        Ok(body) => body,
        Err(error) => return error.into_response(),
    };
    // Manual JSON parse for proper JSON-RPC error on malformed input
    let request: JsonRpcRequest = match serde_json::from_slice(&body) {
        Ok(r) => r,
        Err(_) => return rpc_error(None, -32700, "Parse error"),
    };
    let billing_egress_permit =
        match crate::services::billing::route_inventory::enforce_billing_egress_classification(
            Some(billing_route_policy),
            crate::services::billing::BillingIngress::Mcp,
        ) {
            Ok(permit) => permit,
            Err(error) => return app_error_to_rpc(request.id.clone(), &error),
        };

    // `initialize` requires a valid JWT or API key (no session exists yet).
    // All other methods allow session-based auth fallback.
    let is_initialize = request.method == "initialize";
    let watch_initialize = is_initialize
        && headers.contains_key("x-api-key")
        && request
            .params
            .as_ref()
            .and_then(|params| params.pointer("/clientInfo/name"))
            .and_then(|name| name.as_str())
            == Some("nyxagent");
    if watch_initialize {
        state.db = crate::services::transaction_service::durable_database(&state.db);
    }
    let auth_at = tokio::time::Instant::now();
    let auth_db = crate::services::job_health::mongo::Usage::current();
    let mut auth = match authenticate_mcp_or_public(
        &state,
        &headers,
        request_ip,
        !is_initialize,
        true,
        axum::http::Method::POST,
        watch_initialize.then_some(&request),
    )
    .await
    {
        Ok(McpAuthentication::Ordinary(a)) => *a,
        Ok(McpAuthentication::ThreadInitialize) => {
            // This authenticated thread probe returns before ordinary chat
            // classification. It can also run independently on key renewal.
            let mut handshake = interval!(state.jobs, mcp_initialize);
            handshake.include_scope_start(start);
            return initialize_response(&state, &request, None);
        }
        Ok(McpAuthentication::Public(a)) => {
            return handle_public_rpc(&state, &headers, &body, &request, &a).await;
        }
        Err(resp) => return resp,
    };

    // Classify only after authentication. Unrelated MCP clients must not
    // contaminate assistant distributions. Both totals include authentication.
    let chat = auth.chat.is_some();
    let list = chat && request.method == "tools/list";
    let call = chat && request.method == "tools/call";
    let _request = if list || call {
        state.jobs.assistant.mcp_auth.observe(auth_at.elapsed());
        state.jobs.mongodb.phases.mcp_auth.observe(auth_db.since());
        let mut total = if list {
            interval!(state.jobs, mcp_list)
        } else {
            interval!(state.jobs, mcp_call)
        };
        total.include_scope_start(start);
        Some(total)
    } else {
        None
    };

    auth.connection_cancellation = cancellation.clone();
    if let Some(context) = &auth.execution_permission {
        context.capture_idempotency(&headers);
        context.bind_cancellation(cancellation);
    }
    // Per-agent rate limit runs after auth, before any work. For OAuth/session
    // callers it is a no-op (no api_key_id / rps). This mirrors the REST proxy.
    if let Err(e) = crate::mw::rate_limit::check_agent_rate_limit_raw(
        &state.per_agent_limiter,
        auth.api_key_id.as_deref(),
        auth.rate_limit_per_second,
        auth.rate_limit_burst,
    )
    .await
    {
        return app_error_to_rpc(request.id.clone(), &e);
    }

    let user_id = auth.user_id.clone();

    match request.method.as_str() {
        "initialize" => {
            let tele = TelemetryContext::from_request_headers(&headers);
            handle_initialize(
                &state,
                &user_id,
                &request,
                auth.is_stateless(),
                auth.allows_session_fallback(),
                auth.parent_session_id.as_deref(),
                auth.api_key_id.as_deref(),
                auth.api_key_name.as_deref(),
                auth.ip_address.as_deref(),
                auth.user_agent.as_deref(),
                &tele,
            )
            .await
        }

        "notifications/initialized" => {
            if let Ok(sid) = require_session(&headers)
                && let Err(response) =
                    validate_session(&state, &sid, &user_id, request.id.clone()).await
            {
                return response;
            }
            StatusCode::ACCEPTED.into_response()
        }

        "tools/list" => {
            let session = list.then(|| interval!(state.jobs, mcp_session));
            let sid = match resolve_session(&state, &headers, &user_id, &auth, request.id.clone())
                .await
            {
                Ok(s) => s,
                Err(r) => return r,
            };
            drop(session);
            let discovery = handle_tools_list(&state, &auth, sid.as_deref(), &request);
            if list {
                mcp_service::DISCOVERY
                    .scope(state.jobs.clone(), discovery)
                    .await
            } else {
                discovery.await
            }
        }

        "tools/call" => {
            let session = call.then(|| interval!(state.jobs, mcp_session));
            let sid = match resolve_session(&state, &headers, &user_id, &auth, request.id.clone())
                .await
            {
                Ok(s) => s,
                Err(r) => return r,
            };
            drop(session);
            let sse_capable = accepts_sse(&headers);
            let trace = crate::turn_trace::TurnContext::for_request(
                &headers,
                auth.chat.as_ref().and_then(|chat| chat.turn_id.as_deref()),
            );
            trace
                .scope(handle_tools_call(
                    &state,
                    &auth,
                    sid.as_deref(),
                    &request,
                    sse_capable,
                    billing_egress_permit,
                ))
                .await
        }

        "ping" => rpc_success(request.id, serde_json::json!({})),

        _ => rpc_error(request.id, -32601, "Method not found"),
    }
}

/// A separate stateless public protocol surface. Session headers never add
/// authority, and unsupported methods never reach ordinary MCP dispatch.
async fn handle_public_rpc(
    state: &AppState,
    headers: &HeaderMap,
    body: &[u8],
    request: &JsonRpcRequest,
    authority: &crate::services::platform_public_tools::PublicMcpAuthority,
) -> Response {
    let trace = crate::turn_trace::TurnContext::for_request(
        headers,
        (request.method == "tools/call").then_some(authority.context().turn.turn_id.as_str()),
    );
    let mut operation =
        crate::turn_trace::Operation::start(trace.context(), crate::turn_trace::Stage::Mcp);
    let response = trace.scope(crate::turn_trace::scope(operation.context(), async {
    use crate::services::platform_public_tools as public;
    if let Err(error) = authority.validate_callback_headers(headers) {
        return app_error_to_rpc(request.id.clone(), &error);
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        jsonrpc: String,
        id: Option<serde_json::Value>,
        method: String,
        params: Option<serde_json::Value>,
    }
    let envelope: Envelope = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => return rpc_error(request.id.clone(), -32600, "Invalid public request"),
    };
    if envelope.jsonrpc != JSONRPC_VERSION
        || envelope.method != request.method
        || envelope.id != request.id
        || envelope.params != request.params
        || headers.contains_key("mcp-session-id")
        || envelope
            .id
            .as_ref()
            .is_some_and(|id| !id.is_string() && !id.is_number())
    {
        return rpc_error(request.id.clone(), -32600, "Invalid public request");
    }
    match request.method.as_str() {
        "initialize" => rpc_success(
            request.id.clone(),
            serde_json::json!({
                "protocolVersion":negotiated_protocol_version(request.params.as_ref()),
                "capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"nyxid-public","version":env!("CARGO_PKG_VERSION")},
                "_meta":authority.metadata(),
                "instructions":public::INSTRUCTIONS,
            }),
        ),
        "notifications/initialized" if request.id.is_none() => StatusCode::ACCEPTED.into_response(),
        "ping"
            if request
                .params
                .as_ref()
                .is_none_or(|v| v.as_object().is_some_and(|o| o.is_empty())) =>
        {
            rpc_success(request.id.clone(), serde_json::json!({}))
        }
        "tools/list"
            if request
                .params
                .as_ref()
                .is_none_or(|v| v.as_object().is_some_and(|o| o.is_empty())) =>
        {
            rpc_success(request.id.clone(), public::definitions())
        }
        "tools/call" => {
            let call =
                match public::parse_call(request.params.clone().unwrap_or(serde_json::Value::Null))
                {
                    Ok(call) => call,
                    Err(_) => {
                        return rpc_error(
                            request.id.clone(),
                            -32602,
                            "Public tool or arguments are not allowed",
                        );
                    }
                };
            match public::execute(state, authority, call).await {
                Ok(text) => rpc_success(
                    request.id.clone(),
                    serde_json::json!({"content":[{"type":"text","text":text.as_str()}],"isError":false}),
                ),
                Err(_) => rpc_success(
                    request.id.clone(),
                    serde_json::json!({"content":[{"type":"text","text":"Public tool is unavailable for this turn"}],"isError":true}),
                ),
            }
        }
        _ => rpc_error(request.id.clone(), -32601, "Public method not allowed"),
    }

    })).await;
    tool_trace::finish(&mut operation, request, &response);
    response
}

/// Translate an `AppError` into a JSON-RPC response. Used when callers hold the
/// raw request id and need uniform error framing (e.g. rate-limit rejections).
fn app_error_to_rpc(id: Option<serde_json::Value>, err: &crate::errors::AppError) -> Response {
    use crate::errors::AppError;
    match err {
        AppError::RateLimited => rpc_error(id, -32005, "Rate limit exceeded"),
        AppError::ServiceConcurrencyLimited => concurrency_limited_response(id),
        AppError::AssistantTurnRequired => rpc_error(
            id,
            -32003,
            "This assistant key is only valid while its conversation has a live turn; start or resume the conversation",
        ),
        AppError::ApiKeyScopeForbidden(msg) => rpc_scope_forbidden(id, msg),
        _ => rpc_error(id, -32603, "Internal error"),
    }
}

/// Resolve the MCP session for a request.
///
/// For OAuth/JWT/session auth: session is required and validated against user_id.
/// For stateless auth (API keys and relay tokens): session is optional. If the
/// header is present it must be valid; if absent the request proceeds
/// statelessly (returns `None`), re-authenticating on every call.
#[allow(clippy::result_large_err)]
async fn resolve_session(
    state: &AppState,
    headers: &HeaderMap,
    user_id: &str,
    auth: &McpAuthContext,
    request_id: Option<serde_json::Value>,
) -> Result<Option<String>, Response> {
    let raw_sid = headers.get("mcp-session-id").and_then(|v| v.to_str().ok());

    match (auth.is_stateless(), raw_sid) {
        (true, None) => Ok(None),
        (true, Some(sid)) => {
            let sid = sid.to_string();
            validate_session(state, &sid, user_id, request_id).await?;
            Ok(Some(sid))
        }
        (false, _) => {
            let sid = require_session(headers)?;
            validate_session(state, &sid, user_id, request_id).await?;
            Ok(Some(sid))
        }
    }
}

// ---------------------------------------------------------------------------
// GET /mcp -- SSE notification stream
// ---------------------------------------------------------------------------

pub async fn mcp_get(
    State(state): State<AppState>,
    AuditIp(ip): AuditIp,
    headers: HeaderMap,
) -> Response {
    let auth = match authenticate_mcp_for_method(
        &state,
        &headers,
        ip,
        true,
        axum::http::Method::GET,
    )
    .await
    {
        Ok(a) => a,
        Err(resp) => return *resp,
    };

    if let Err(e) = crate::mw::rate_limit::check_agent_rate_limit_raw(
        &state.per_agent_limiter,
        auth.api_key_id.as_deref(),
        auth.rate_limit_per_second,
        auth.rate_limit_burst,
    )
    .await
    {
        return app_error_to_rpc(None, &e);
    }

    // Stateless (API-key / relay) requests without a session have nothing to
    // stream: return empty keep-alive SSE rather than 400. Real clients use
    // POST /mcp for each call.
    if auth.is_stateless() && headers.get("mcp-session-id").is_none() {
        let stream = tokio_stream::empty::<Result<Event, Infallible>>();
        return Sse::new(stream)
            .keep_alive(
                KeepAlive::new()
                    .interval(Duration::from_secs(30))
                    .text("keepalive"),
            )
            .into_response();
    }

    let user_id = auth.user_id;
    let sid = match require_session(&headers) {
        Ok(s) => s,
        Err(r) => return r,
    };

    if let Err(r) = validate_session(&state, &sid, &user_id, None).await {
        return r;
    }

    let mut cursor = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<i64>().ok())
        .filter(|value| *value >= 0)
        .unwrap_or(0);
    let sessions = state.mcp_sessions.clone();
    let poll_interval = sessions.notification_poll_interval();
    let stream = async_stream::stream! {
        loop {
            match sessions.notifications_after(&sid, cursor).await {
                Ok(Some(notifications)) if notifications.is_empty() => {
                    tokio::time::sleep(poll_interval).await;
                }
                Ok(Some(notifications)) => {
                    for notification in notifications {
                        cursor = notification.sequence;
                        yield Ok::<_, Infallible>(
                            Event::default()
                                .event("message")
                                .id(notification.sequence.to_string())
                                .data(notification.payload.to_string()),
                        );
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    tracing::warn!(session_ref = %crate::services::mcp_session_storage::hash(&sid), "MCP notification poll failed");
                    tokio::time::sleep(poll_interval).await;
                }
            }
        }
    };

    let mut response = Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(30))
                .text("keepalive"),
        )
        .into_response();
    response
        .extensions_mut()
        .insert(crate::services::shutdown::RecoverableSubscription);
    response
}

// ---------------------------------------------------------------------------
// DELETE /mcp -- session termination
// ---------------------------------------------------------------------------

pub async fn mcp_delete(
    State(state): State<AppState>,
    AuditIp(ip): AuditIp,
    headers: HeaderMap,
) -> Response {
    let auth =
        match authenticate_mcp_for_method(&state, &headers, ip, true, axum::http::Method::DELETE)
            .await
        {
            Ok(a) => a,
            Err(resp) => return *resp,
        };

    if let Err(e) = crate::mw::rate_limit::check_agent_rate_limit_raw(
        &state.per_agent_limiter,
        auth.api_key_id.as_deref(),
        auth.rate_limit_per_second,
        auth.rate_limit_burst,
    )
    .await
    {
        return app_error_to_rpc(None, &e);
    }

    // Stateless (API-key / relay) request without a session: nothing to delete,
    // return 204.
    if auth.is_stateless() && headers.get("mcp-session-id").is_none() {
        return StatusCode::NO_CONTENT.into_response();
    }

    let sid = match require_session(&headers) {
        Ok(s) => s,
        Err(r) => return r,
    };

    if let Err(r) = validate_session(&state, &sid, &auth.user_id, None).await {
        return r;
    }

    // Look up the persisted session's `created_at` before removing it so we
    // can emit `mcp.session_ended` with a duration.
    let persisted_created_at = state
        .db
        .collection::<McpSessionRecord>(MCP_SESSION_COLLECTION)
        .find_one(doc! {"_id": {"$in": crate::services::mcp_session_storage::keys_for_wire(&sid)}})
        .sort(doc! {"_id": -1})
        .await
        .ok()
        .flatten()
        .map(|session| session.created_at);

    if let Err(error) = state.mcp_sessions.remove(&sid).await {
        tracing::error!(%error, "Failed to delete MCP session");
        return rpc_error(None, -32603, "Internal error");
    }

    // Audit log for session deletion -- attribute API key when present.
    audit_service::log_async(
        state.db.clone(),
        Some(auth.user_id.clone()),
        "mcp_session_deleted".to_string(),
        Some(serde_json::json!({ "session_id": crate::services::mcp_session_storage::hash(&sid) })),
        auth.ip_address.clone(),
        auth.user_agent.clone(),
        auth.api_key_id.clone(),
        auth.api_key_name.clone(),
    );

    // Telemetry: mcp.session_ended. Best-effort: normal close only, abrupt
    // close may miss -- see TELEMETRY.md §6.5. `reason = "client_close"`
    // since this handler only runs on explicit DELETE. Build context from
    // request headers so CLI/UI/SDK sessions keep the correct `surface`
    // instead of collapsing to `backend` via `TelemetryContext::default()`.
    let tele = TelemetryContext::from_request_headers(&headers);
    let duration_ms = persisted_created_at
        .map(|start| {
            let elapsed = chrono::Utc::now().signed_duration_since(start);
            let ms = elapsed.num_milliseconds();
            if ms < 0 { 0 } else { ms as u64 }
        })
        .unwrap_or(0);
    emit_event(
        state.telemetry.as_deref(),
        &auth.user_id,
        auth.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::McpSessionEnded {
            duration_ms,
            reason: "client_close".to_string(),
        },
    )
    .await;

    StatusCode::NO_CONTENT.into_response()
}

// ---------------------------------------------------------------------------
// Method handlers
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn handle_initialize(
    state: &AppState,
    user_id: &str,
    request: &JsonRpcRequest,
    stateless: bool,
    session_fallback_allowed: bool,
    parent_session_id: Option<&str>,
    api_key_id: Option<&str>,
    api_key_name: Option<&str>,
    ip_address: Option<&str>,
    user_agent: Option<&str>,
    tele: &TelemetryContext,
) -> Response {
    // Stateless auth (API keys and relay tokens) authenticates independently on
    // every request, so no MCP session is created on initialize. This is what
    // stops a relay token from minting a Session it could later replay as
    // AuthMethod::Session (allow-all, approval-bypassing) without re-presenting
    // the relay JWT.
    let session_id = if stateless {
        None
    } else {
        match state
            .mcp_sessions
            .create_with_parent_session(user_id, true, session_fallback_allowed, parent_session_id)
            .await
        {
            Ok(Some(id)) => {
                audit_service::log_async(
                    state.db.clone(),
                    Some(user_id.to_string()),
                    "mcp_session_created".to_string(),
                    Some(
                        serde_json::json!({ "session_id": crate::services::mcp_session_storage::hash(&id) }),
                    ),
                    ip_address.map(String::from),
                    user_agent.map(String::from),
                    api_key_id.map(String::from),
                    api_key_name.map(String::from),
                );
                Some(id)
            }
            Ok(None) => {
                return rpc_error(request.id.clone(), -32000, "Too many active MCP sessions");
            }
            Err(error) => {
                let error = crate::services::api_key_mutation_service::map_transaction_error(error);
                if matches!(error, crate::errors::AppError::Conflict(_)) {
                    return rpc_error(request.id.clone(), -32000, "Account is unavailable");
                }
                if matches!(error, crate::errors::AppError::ServiceConcurrencyLimited) {
                    tracing::warn!("MCP session admission contention exhausted the wait budget");
                    return concurrency_limited_response(request.id.clone());
                }
                tracing::error!(%error, "Failed to persist MCP session");
                return rpc_error(request.id.clone(), -32603, "Internal error");
            }
        }
    };

    // Telemetry: mcp.session_started. `client` is taken from the MCP
    // `clientInfo.name` field when provided by the initialize params, else
    // None. Fire for both session-backed and stateless API-key callers so
    // per-client usage is visible in either mode.
    let client = request
        .params
        .as_ref()
        .and_then(|p| p.get("clientInfo"))
        .and_then(|ci| ci.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_owned);
    crate::telemetry::observe_and_emit(
        state,
        user_id,
        api_key_id,
        tele,
        TelemetryEvent::McpSessionStarted { client },
    )
    .await;

    initialize_response(state, request, session_id)
}

fn initialize_response(
    state: &AppState,
    request: &JsonRpcRequest,
    session_id: Option<String>,
) -> Response {
    let result = serde_json::json!({
        "protocolVersion": negotiated_protocol_version(request.params.as_ref()),
        "capabilities": {
            "tools": { "listChanged": true },
        },
        "serverInfo": {
            "name": "NyxID",
            "version": env!("CARGO_PKG_VERSION"),
            "icons": crate::handlers::brand_icons::mcp_server_icons(state),
        }
    });

    let body = JsonRpcResponse {
        jsonrpc: JSONRPC_VERSION.into(),
        id: request.id.clone(),
        result: Some(result),
        error: None,
    };

    let mut response = axum::Json(body).into_response();

    if let Some(sid) = session_id {
        let header_value = match axum::http::HeaderValue::from_str(&sid) {
            Ok(v) => v,
            Err(_) => {
                return rpc_error(
                    request.id.clone(),
                    -32603,
                    "Failed to create session header",
                );
            }
        };
        response.headers_mut().insert(
            axum::http::HeaderName::from_static("mcp-session-id"),
            header_value,
        );
    }

    response
}

// Both tool listing and search use this catalog. NyxID connections do
// not request workspace_read. Discovery must stay local even on a slow link.
pub(crate) async fn chat_tool_service(
    db: &mongodb::Database,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
    computer: bool,
) -> mcp_service::McpToolService {
    use crate::services::{assistant_account_tools, guild::requester::goals};
    let mut service =
        assistant_account_tools::virtual_service_with_computer(db, chat, computer).await;
    service.endpoints.retain(|e| e.name != goals::COORDINATOR);
    service
}

pub(crate) async fn personal_catalog(
    state: &AppState,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
) -> mcp_service::McpToolService {
    use crate::services::{assistant_team_tools, assistant_workspaces::setup};
    let mut service = chat_tool_service(&state.db, chat, setup::runner_client(state).is_ok()).await;
    // The private inbox and its links work without a sending client. Keep
    // it ahead of other description matches within the chat search budget.
    if service
        .endpoints
        .iter()
        .any(|e| e.name == "workspace_recurring")
    {
        service.endpoints.splice(
            ..0,
            assistant_team_tools::endpoints_for(&["workspace_answer"]),
        );
    }
    service
}

async fn handle_tools_list(
    state: &AppState,
    auth: &McpAuthContext,
    session_id: Option<&str>,
    request: &JsonRpcRequest,
) -> Response {
    use crate::services::channel_guest_access::guest_tools;
    if let Some(chat) = auth.chat.as_ref().filter(|c| c.workspace_report()) {
        use crate::services::guild::requester::goals;
        use serde_json::json;
        let mut names = Box::pin(goals::visible(&state.db, chat))
            .await
            .unwrap_or_default();
        names.retain(|name| *name != goals::COORDINATOR);
        let tools:Vec<_>=names.into_iter().map(|name|json!({"name":format!("nyxid__{name}"),"description":goals::description(name),"inputSchema":goals::schema(name)})).collect();
        return rpc_success(request.id.clone(), json!({"tools":tools}));
    }
    let add_on = auth
        .chat
        .as_ref()
        .and_then(|chat| chat.channel_guest.as_ref());
    // Thread API-key node scope into the discovery chain so scoped
    // keys don't see tools whose only dispatchable routes are all out of
    // scope (seventeenth-round Codex review P2).
    let mcp_catalog = mcp_service::discovery_interval!(mcp_catalog);
    let catalog = match mcp_service::load_operation_catalog(
        &state.db,
        state.node_ws_manager.as_ref(),
        &auth.user_id,
        mcp_node_scope(auth),
        mcp_service_scope(auth),
    )
    .await
    {
        Ok(catalog) => catalog,
        Err(e) => {
            tracing::error!("Failed to load user tools: {e}");
            return rpc_error(request.id.clone(), -32603, "Failed to load tools");
        }
    };

    drop(mcp_catalog);
    let mcp_filter = mcp_service::discovery_interval!(mcp_filter);
    let mut services = catalog.services;
    if let Err(error) = crate::services::lark_attachment_tool::filter_discovery(
        &state.db,
        auth.chat.as_ref(),
        &mut services,
    )
    .await
    {
        tracing::warn!(code = error.error_code(), "Failed to filter tools");
        return rpc_error(request.id.clone(), -32603, "Failed to load tools");
    }

    if let Err(error) = crate::services::agent_operation_scope_service::filter_guest_catalog(
        &state.db,
        auth.chat.as_ref(),
        &mut services,
    )
    .await
    {
        tracing::warn!(code = error.error_code(), "Failed to filter guest tools");
        return rpc_error(request.id.clone(), -32603, "Failed to load tools");
    }
    if let Err(error) = crate::services::image_publication::filter_discovery(
        &state.db,
        auth.chat.as_ref(),
        &mut services,
    )
    .await
    {
        tracing::warn!(
            code = error.error_code(),
            "Failed to filter connector tools"
        );
        return rpc_error(request.id.clone(), -32603, "Failed to load tools");
    }
    if let Err(error) = crate::services::lark_base_attachment_read::filter_discovery(
        &state.db,
        auth.attachment_chat(),
        &auth.assistant_operation_scopes,
        &mut services,
    )
    .await
    {
        tracing::warn!(code = error.error_code(), "Failed to filter Lark reader");
        return rpc_error(request.id.clone(), -32603, "Failed to load tools");
    }
    crate::services::agent_operation_scope_service::filter_catalog(
        &auth.assistant_operation_scopes,
        &mut services,
    );
    if let Some(turn) = add_on {
        if let Err(error) = guest_tools::filter_catalog(&state.db, turn, &mut services).await {
            return app_error_to_rpc(request.id.clone(), &error);
        }
    } else if let Some(chat) = auth.chat.as_ref() {
        services.push(personal_catalog(state, chat).await);
    }
    drop(mcp_filter);
    let mcp_definitions = mcp_service::discovery_interval!(mcp_definitions);
    // Session-backed clients get meta-tools + activated service tools only.
    // Stateless (API-key) clients with no session get the full tool list up front.
    let mut tool_defs = match session_id {
        Some(sid) => {
            let activated = match state.mcp_sessions.get_activated_service_ids(sid).await {
                Ok(activated) => activated,
                Err(error) => {
                    tracing::error!(%error, "Failed to load activated MCP services");
                    return rpc_error(request.id.clone(), -32603, "Internal error");
                }
            };
            mcp_service::generate_tool_definitions(&services, Some(&activated))
        }
        None => mcp_service::generate_tool_definitions(&services, None),
    };
    let available = programs_enabled(state, auth).await;
    if available
        && let Some(search) = tool_defs
            .iter_mut()
            .find(|tool| tool.name == "nyx__search_tools")
    {
        search.input_schema["properties"]["detail"] = serde_json::json!({
            "type": "string", "enum": ["names", "signatures", "full"], "default": "full"
        });
        search
            .description
            .push_str(r#" Use detail "names", "signatures" or "full" (default)."#);
    }
    if add_on.is_some() {
        guest_tools::project_sheets_discovery(&services, &mut tool_defs);
    }

    // Scoped API keys do not get SSH meta-tools. SSH invocations would
    // otherwise escape the service/node allow-list entirely.
    if is_scoped_api_key(auth) || is_guest_chat(auth) {
        tool_defs.retain(|t| !SSH_META_TOOL_NAMES.contains(&t.name.as_str()));
    }

    if let Some(chat) = auth.chat.as_ref().filter(|chat| !chat.guest) {
        tool_defs.extend(Box::pin(chat_native_definitions(state, chat)).await);
    } else if auth.chat.is_none()
        && let Some(source) = auth.machine_source.as_ref()
        && let Ok(tools) = Box::pin(crate::services::machine_external_service::definitions(
            state, source,
        ))
        .await
    {
        tool_defs.extend(tools);
    }

    if auth
        .chat
        .as_ref()
        .is_some_and(|chat| !chat.guest || !chat.is_orchestrator())
    {
        tool_defs.push(crate::services::assistant_resource_service::definition());
        if retained_results::chat(auth).is_some() {
            tool_defs.push(crate::services::assistant_tool_result_service::definition());
        }
    }

    if let Some(chat) = auth
        .chat
        .as_ref()
        .filter(|chat| chat.channel_guest.is_some())
    {
        tool_defs.retain(|definition| {
            definition.name == super::agent_skills::GUEST_TOOL_NAME
                || matches!(
                    definition.name.as_str(),
                    "nyx__search_tools" | "nyx__call_tool"
                )
                || (definition.name == crate::services::assistant_tool_result_service::TOOL_NAME
                    && retained_results::chat(auth).is_some())
                || mcp_service::resolve_tool_call(&definition.name, &services).is_some()
        });
        match Box::pin(guest_tools::definitions(
            &state.db,
            chat,
            &auth.effective_approval_owner_user_id(),
        ))
        .await
        {
            Ok(definitions) => tool_defs.extend(definitions),
            Err(error) => return app_error_to_rpc(request.id.clone(), &error),
        }
        if !tool_defs
            .iter()
            .any(|tool| tool.name == super::agent_skills::GUEST_TOOL_NAME)
            && let Some(skill) =
                Box::pin(super::agent_skills::guest_tool_definition(state, chat)).await
        {
            tool_defs.push(skill);
        }
    }

    drop(mcp_definitions);
    let mcp_schema = mcp_service::discovery_interval!(mcp_schema);
    let attachment_schemas = match crate::services::raw_attachment_tool::discovery_schemas(
        &state.db,
        auth.attachment_chat(),
        &services,
    )
    .await
    {
        Ok(mut schemas) => {
            schemas.retain(|name, _| {
                mcp_service::resolve_tool_call(name, &services)
                    .is_some_and(|(service, _)| chat_access(auth, service) == "granted")
            });
            schemas
        }
        Err(error) => {
            tracing::warn!(
                code = error.error_code(),
                "Failed to load file upload schemas"
            );
            std::collections::HashMap::new()
        }
    };
    drop(mcp_schema);
    let _mcp_encode = mcp_service::discovery_interval!(mcp_encode);
    let enabled = available && programs::eligible(auth);
    if enabled && let Some(search) = tool_defs.iter_mut().find(|t| t.name == "nyx__search_tools") {
        search.description.push_str(programs::SEARCH_HINT);
    }
    let mut tools_json: Vec<serde_json::Value> = tool_defs
        .iter()
        .map(|t| {
            let mut tool = serde_json::json!({
                "name": t.name,
                "description": t.description,
                "inputSchema": webhook_tool_schema(auth, attachment_schemas.get(&t.name).unwrap_or(&t.input_schema)),
            });
            if let Some(annotations) = mcp_service::tool_annotations(&t.name, &services) {
                tool["title"] = annotations["title"].clone();
                tool["annotations"] = annotations;
            }
            if let Some((service, _)) = mcp_service::resolve_tool_call(&t.name, &services) {
                annotate_shared_connection(auth, service, &mut tool);
            }
            tool
        })
        .collect();

    if enabled {
        tools_json.push(programs::listing());
    }
    rpc_success(
        request.id.clone(),
        serde_json::json!({ "tools": tools_json }),
    )
}

fn audit_chat_tool(name: &str) -> bool {
    matches!(
        name,
        "nyx__call_tool"
            | "nyx__connect_service"
            | "nyx__wait_for_connection"
            | "nyx__diagnose_invocation"
            | "nyx__ssh_exec"
    ) || name.starts_with("nyx__oracle_")
        || name.starts_with("nyxid__")
}

fn native_activity_names() -> &'static std::collections::HashSet<String> {
    crate::services::assistant_continuation::native_activity_names()
}

async fn update_activity_label(state: &AppState, auth: &McpAuthContext, canonical: &str) {
    if let Some(chat) = auth.chat.as_ref()
        && let Some(activity_id) = crate::services::machine_activity_service::ACTIVITY_ID
            .try_with(Clone::clone)
            .ok()
            .flatten()
    {
        let _ = crate::services::assistant_nyxagent::activity_label_for_turn(
            &state.db,
            &chat.user_id,
            &chat.conversation_id,
            chat.turn_id.as_deref().unwrap_or_default(),
            &activity_id,
            canonical,
        )
        .await;
    }
}

/// The identifier shown to the chat owner for a tool call. Never arguments.
fn chat_activity_label(params: &serde_json::Value) -> String {
    let name = params
        .get("name")
        .and_then(|n| n.as_str())
        .unwrap_or("tool");
    // A wrapped attached-skill read is still a skill read. Only compiled
    // native names can escape the downstream-name privacy redaction.
    let name = if name == "nyx__call_tool" {
        params
            .get("arguments")
            .and_then(|arguments| arguments.get("tool_name"))
            .and_then(|name| name.as_str())
            .unwrap_or("tool")
    } else {
        name
    };
    let native = name != "nyx__call_tool" && native_activity_names().contains(name);
    if native || name == programs::NAME {
        name.to_owned()
    } else {
        "tool".into()
    }
}

// The program has its own display label but keeps service retry diagnostics.
fn retry_has_service_outcome(label: &str) -> bool {
    matches!(label, "tool" | programs::NAME)
}

/// Key-order independent identity of a call: the tool name and its canonical
/// arguments. `nyx__call_tool` carries its inner arguments as a JSON string,
/// which is parsed so reordered inner keys digest identically too.
fn chat_activity_digest(params: &serde_json::Value) -> String {
    let name = params
        .get("name")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let mut arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    if let Some(inner) = arguments
        .get("arguments_json")
        .and_then(serde_json::Value::as_str)
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
    {
        arguments["arguments_json"] = inner;
    }
    crate::services::assistant_continuation::canonical_digest(
        &serde_json::json!({"name": name, "arguments": arguments}),
    )
}

/// Approval handles, memory recovery links and the universal-tool wrapper do
/// not change what the tool writes. Keep the exact digest for older replicas.
fn legacy_chat_retry_digest(params: &serde_json::Value) -> String {
    let (name, mut arguments) = if params["name"] == "nyx__call_tool" {
        let arguments = params["arguments"]["arguments_json"]
            .as_str()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
        (params["arguments"]["tool_name"].as_str(), arguments)
    } else {
        (params["name"].as_str(), params.get("arguments").cloned())
    };
    if let Some(arguments) = arguments
        .as_mut()
        .and_then(serde_json::Value::as_object_mut)
    {
        let field = match name {
            Some("nyxid__create_schedule") => Some("acknowledgement_id"),
            Some("nyxid__remember") => Some("recovery"),
            _ => None,
        };
        if let Some(field) = field {
            arguments.remove(field);
            return chat_activity_digest(&serde_json::json!({"name":name,"arguments":arguments}));
        }
    }
    chat_activity_digest(params)
}

fn chat_retry_digest(params: &serde_json::Value) -> String {
    retry_identity::digest(params)
}

/// These closed native readers verify saved setup after
/// Retry. They dispatch through their normal live ACLs and never write setup.
/// Do not infer safety from downstream names or HTTP methods.
fn setup_recovery_read(params: &serde_json::Value) -> bool {
    let name = if params["name"] == "nyx__call_tool" {
        params["arguments"]["tool_name"].as_str()
    } else {
        params["name"].as_str()
    };
    matches!(
        name,
        Some("nyxid__get_agent_skills" | "nyxid__get_agent_operations")
    )
}

/// Refuse a retried turn's repeat of a completed call: an MCP `isError`
/// result the model can act on, recorded on the live turn (so a retry of this
/// retry stays fenced) and audited with metadata only.
async fn refuse_retry_duplicate(
    state: &AppState,
    auth: &McpAuthContext,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
    request: &JsonRpcRequest,
    params: &serde_json::Value,
    digest: &str,
) -> Response {
    let label = chat_activity_label(params);
    let service_outcome = retry_has_service_outcome(&label).then(|| {
        crate::services::service_tool_outcome::build(
            crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
            None,
            Some(crate::services::assistant_nyxagent::RETRY_DUPLICATE_ACTION),
            None,
            None,
        )
    });
    if crate::services::assistant_nyxagent::record_retry_duplicate_with_outcome(
        &state.db,
        &chat.user_id,
        &chat.conversation_id,
        chat.turn_id.as_deref().unwrap_or_default(),
        &label,
        digest,
        Some(&retry_identity::legacy_writer_digest(params)),
        Some(&chat_retry_digest(params)),
        service_outcome.as_ref(),
    )
    .await
    .is_err()
    {
        tracing::warn!(conversation_id = %chat.conversation_id, "Could not record a refused duplicate");
    }
    let _ = audit_service::log_actor_event(
        state.db.clone(),
        &audit_service::AuditActor {
            user_id: auth.user_id.clone(),
            ip_address: auth.ip_address.clone(),
            user_agent: auth.user_agent.clone(),
            api_key_id: auth.api_key_id.clone(),
            api_key_name: auth.api_key_name.clone(),
        },
        "assistant_mcp_tool_call",
        Some(serde_json::json!({
            "conversation_id": chat.conversation_id,
            "tool": label,
            "error_code": crate::services::assistant_nyxagent::RETRY_DUPLICATE_ACTION,
            "metadata_only": true,
        })),
    )
    .await;
    content_result_with_outcome_and_diagnostic(
        request.id.clone(),
        vec![
            serde_json::json!({"type": "text", "text": serde_json::json!({
            "error": crate::services::assistant_nyxagent::RETRY_DUPLICATE_ACTION,
            "message": "This exact call already completed in the failed turn this turn retries. Use that result instead of repeating it; change the arguments only if a different action is intended.",
        }).to_string()}),
        ],
        true,
        service_outcome.as_ref(),
        None,
    )
}

tokio::task_local! { static GENERATED_ARTIFACTS_ENABLED: tokio::sync::OnceCell<bool>; }
async fn artifacts_enabled(
    state: &AppState,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
) -> bool {
    if !crate::services::generated_artifacts::eligible(chat) {
        return false;
    }
    if let Ok(Some(value)) = GENERATED_ARTIFACTS_ENABLED.try_with(|cell| cell.get().copied()) {
        return value;
    }
    crate::services::generated_artifacts::enabled(&state.db, &chat.user_id)
        .await
        .unwrap_or(false)
}
/// Preserve the finite MCP transport (including inline notifications) while
/// presenting only result envelopes. Id-less calls intentionally have no replay identity.
async fn present_voice_tool_response(
    state: &AppState,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
    request: &JsonRpcRequest,
    response: Response,
) -> Response {
    let publication = chat
        .turn_id
        .as_ref()
        .zip(chat.voice_parent_conversation_id.as_ref())
        .map(
            |(turn, parent)| crate::services::voice::links::Publication {
                user_id: chat.user_id.clone(),
                parent_id: parent.clone(),
                conversation_id: chat.conversation_id.clone(),
                turn_id: turn.clone(),
            },
        );
    let tool_call = request
        .id
        .as_ref()
        .filter(|id| !id.is_null())
        .map(ToString::to_string)
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let (mut parts, body) = response.into_parts();
    let sse = parts
        .headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/event-stream"));
    let rewrite = async |payload: &str| -> Result<String, ()> {
        let mut envelope: serde_json::Value = serde_json::from_str(payload).map_err(|_| ())?;
        for field in ["result", "error"] {
            if let Some(result) = envelope.get_mut(field) {
                *result = crate::services::voice::links::present_optional(
                    state,
                    publication.as_ref(),
                    &tool_call,
                    result.take(),
                )
                .await;
            }
        }
        Ok(envelope.to_string())
    };
    let transformed: Result<String, ()> = async {
        let bytes = axum::body::to_bytes(body, 8 * 1024 * 1024)
            .await
            .map_err(|_| ())?;
        let wire = std::str::from_utf8(&bytes).map_err(|_| ())?;
        if !sse {
            return rewrite(wire).await;
        }
        let mut output = String::new();
        for event in wire.replace("\r\n", "\n").split("\n\n") {
            if event.is_empty() {
                continue;
            }
            let data = event
                .lines()
                .filter_map(|line| line.strip_prefix("data:").map(str::trim_start))
                .collect::<Vec<_>>()
                .join("\n");
            let data = if data.is_empty() {
                None
            } else {
                Some(rewrite(&data).await?)
            };
            for line in event.lines().filter(|line| !line.starts_with("data:")) {
                output.push_str(line);
                output.push('\n');
            }
            if let Some(data) = data {
                output.push_str("data: ");
                output.push_str(&data);
                output.push('\n');
            }
            output.push('\n');
        }
        Ok(output)
    }
    .await;
    let body = transformed.unwrap_or_else(|()| {
        // Presentation failure is not execution failure. Preserve the original
        // HTTP/typed outcome and receipt digest so effects cannot be replayed.
        let notice = "Tool output withheld; links could not be checked. Do not repeat the action or claim that a link was sent.";
        let envelope = if let Some(code) = parts.extensions.get::<RpcFailureCode>() {
            serde_json::json!({"jsonrpc": JSONRPC_VERSION, "id": request.id,
                "error": {"code": code.0, "message": notice}})
        } else {
            serde_json::json!({"jsonrpc": JSONRPC_VERSION, "id": request.id,
                "result": {"content": [{"type": "text", "text": notice}],
                    "isError": parts.extensions.get::<ToolOutcome>() == Some(&ToolOutcome::Error),
                    "link_publication": "unchecked", "links_in_chat": 0}})
        };
        if sse { format!("data: {envelope}\n\n") } else { envelope.to_string() }
    });
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    Response::from_parts(parts, axum::body::Body::from(body))
}

#[path = "mcp_tool_trace.rs"]
mod tool_trace;

async fn handle_tools_call(
    state: &AppState,
    auth: &McpAuthContext,
    session_id: Option<&str>,
    request: &JsonRpcRequest,
    client_accepts_sse: bool,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> Response {
    let mut operation = crate::turn_trace::Operation::start(
        crate::turn_trace::TurnContext::current(),
        crate::turn_trace::Stage::Mcp,
    );
    let response = crate::turn_trace::scope(operation.context(), async {
        // Ineligible callers do not resolve the flag or add a database command.
        let enabled = match auth.chat.as_ref() {
            Some(chat) if crate::services::generated_artifacts::eligible(chat) => {
                crate::services::generated_artifacts::enabled(&state.db, &chat.user_id)
                    .await
                    .unwrap_or(false)
            }
            _ => false,
        };
        let cell = tokio::sync::OnceCell::new();
        let _ = cell.set(enabled);
        GENERATED_ARTIFACTS_ENABLED
            .scope(
                cell,
                lark_diagnostics::call(
                    state,
                    auth,
                    request,
                    // Keep the large dispatch state out of the diagnostic and
                    // task-local wrappers, including for ordinary non-Lark tools.
                    box_tool_future(|| {
                        handle_tools_call_inner(
                            state,
                            auth,
                            session_id,
                            request,
                            client_accepts_sse,
                            billing_egress_permit,
                        )
                    }),
                ),
            )
            .await
    })
    .await;
    let response = if let Some(chat) = auth
        .chat
        .as_ref()
        .filter(|chat| chat.voice_parent_conversation_id.is_some())
    {
        present_voice_tool_response(state, chat, request, response).await
    } else {
        response
    };
    tool_trace::finish(&mut operation, request, &response);
    response
}
async fn handle_tools_call_inner(
    state: &AppState,
    auth: &McpAuthContext,
    session_id: Option<&str>,
    request: &JsonRpcRequest,
    client_accepts_sse: bool,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> Response {
    use crate::services::job_health::assistant::interval;
    let prepare = auth
        .chat
        .as_ref()
        .map(|_| interval!(state.jobs, mcp_call_prepare));
    if let Some(chat) = auth.chat.as_ref() {
        if chat.workspace_report()
            && !request
                .params
                .as_ref()
                .is_some_and(crate::services::guild::requester::goals::call)
        {
            return app_error_to_rpc(
                request.id.clone(),
                &crate::errors::AppError::AssistantTurnRequired,
            );
        }
        match crate::services::assistant_guest_model_setup::is_setup(
            &state.db,
            &chat.conversation_id,
        )
        .await
        {
            Ok(false) => {}
            Ok(true) => {
                return app_error_to_rpc(
                    request.id.clone(),
                    &crate::errors::AppError::Forbidden(
                        "Visitor model setup cannot use tools".into(),
                    ),
                );
            }
            Err(error) => return app_error_to_rpc(request.id.clone(), &error),
        }
    }
    if let Some(chat) = auth.chat.as_ref()
        && !matches!(
            request
                .params
                .as_ref()
                .and_then(|params| params.get("name"))
                .and_then(serde_json::Value::as_str),
            Some("nyx__search_tools")
                | Some("nyx__discover_services")
                | Some("nyx__list_connected_services")
        )
        && let Err(error) = chat
            .ensure_live_turn(
                &state.db,
                auth.ip_address.as_deref(),
                auth.user_agent.as_deref(),
                "mcp.tools.call",
            )
            .await
    {
        crate::services::lark_attachment_tool::diagnostics::failure(
            crate::services::lark_attachment_tool::diagnostics::Reason::Eligibility(
                crate::services::lark_attachment_tool::eligibility::Reason::NotLive,
            ),
            None,
            None,
        );
        return app_error_to_rpc(request.id.clone(), &error);
    }
    // A retried turn may not repeat a call its failed turn completed. Checked
    // before the call counts as continuation progress or is dispatched.
    if let Some(chat) = &auth.chat
        && let Some(params) = request.params.as_ref()
        && !setup_recovery_read(params)
    {
        let identity = chat_retry_digest(params);
        let legacy = chat_activity_digest(params);
        let review_tool = retry_identity::review_tool(params);
        match crate::services::assistant_nyxagent::retry_duplicate_any(
            &state.db,
            &chat.user_id,
            &chat.conversation_id,
            chat.turn_id.as_deref().unwrap_or_default(),
            &identity,
            review_tool,
            || retry_identity::matching_digests(params),
        )
        .await
        {
            Ok(false) => {}
            Ok(true) => {
                return refuse_retry_duplicate(state, auth, chat, request, params, &legacy).await;
            }
            Err(crate::errors::AppError::Conflict(message)) => {
                let text = serde_json::json!({
                    "error":"retry_evidence_requires_review", "message":message
                })
                .to_string();
                if retry_has_service_outcome(&chat_activity_label(params)) {
                    return chat_tool_result_with_outcome(
                        auth,
                        request.id.clone(),
                        &text,
                        true,
                        crate::services::service_tool_outcome::build(
                            crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                            None,
                            Some("retry_evidence_requires_review"),
                            None,
                            None,
                        ),
                    );
                }
                return tool_result(request.id.clone(), &text, true);
            }
            Err(_) => {
                return rpc_error(request.id.clone(), -32603, ACTIVITY_RECORDING_RETRY);
            }
        }
    }
    use crate::services::guild::worker::authorization;
    let call = if let Some(chat) = auth
        .chat
        .as_ref()
        .filter(|c| c.guild.is_some() && !c.workspace_report())
        && let Some((identity, card, args)) = request
            .params
            .as_ref()
            .filter(|params| !programs::target(params))
            .and_then(retry_identity::workspace_call)
    {
        match Box::pin(authorization::dispatch(
            &state.db,
            chat,
            identity,
            card.as_deref(),
        ))
        .await
        {
            Ok(value) => {
                if chat
                    .org_agent_access
                    .as_ref()
                    .is_some_and(|a| a.workspace().is_some())
                {
                    match Box::pin(authorization::reviews::bind(
                        state,
                        chat,
                        value.with_arguments(state, args.clone()),
                        args,
                        card.as_deref(),
                    ))
                    .await
                    {
                        Ok(call) => Some(call),
                        Err(error) => return app_error_to_rpc(request.id.clone(), &error),
                    }
                } else {
                    Some(value.with_arguments(state, args))
                }
            }
            // The agent has to read why, and which card an approved call needs.
            Err(crate::errors::AppError::Conflict(text)) => {
                return tool_result(request.id.clone(), &text, true);
            }
            Err(error) => return app_error_to_rpc(request.id.clone(), &error),
        }
    } else {
        None
    };
    let window = if let Some(chat) = &auth.chat {
        match crate::services::assistant_continuation::started(
            &state.db,
            &chat.user_id,
            &chat.conversation_id,
            chat.turn_id.as_deref().unwrap_or_default(),
        )
        .await
        {
            Ok(window) => window,
            Err(_) => {
                return rpc_error(request.id.clone(), -32603, ACTIVITY_RECORDING_RETRY);
            }
        }
    } else {
        None
    };
    let activity = match (auth.chat.as_ref(), request.params.as_ref()) {
        (Some(chat), Some(params)) => {
            match crate::services::assistant_nyxagent::activity_started_with_identity(
                &state.db,
                &chat.user_id,
                &chat.conversation_id,
                chat.turn_id.as_deref().unwrap_or_default(),
                &chat_activity_label(params),
                Some(&chat_activity_digest(params)),
                Some(&retry_identity::legacy_writer_digest(params)),
                Some(&chat_retry_digest(params)),
                chat.org_agent_access
                    .as_ref()
                    .is_some_and(|a| a.workspace().is_some())
                    && retry_identity::workspace_read(params),
            )
            .await
            {
                Ok(Some(id)) => Some((chat, id)),
                Ok(None) => {
                    if untracked_discovery_allowed(
                        params.get("name").and_then(serde_json::Value::as_str),
                    ) {
                        None
                    } else {
                        return rpc_error(
                            request.id.clone(),
                            -32603,
                            "Assistant turn is no longer active",
                        );
                    }
                }
                Err(_) => {
                    tracing::warn!(
                        conversation_id = %chat.conversation_id,
                        "Could not record tool activity"
                    );
                    return rpc_error(request.id.clone(), -32603, ACTIVITY_RECORDING_RETRY);
                }
            }
        }
        _ => None,
    };
    // Keep native dispatch out of the progress-tracking wrapper's frame.
    // Universal calls add another dispatch layer before transactional cards.
    let pending = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    drop(prepare);
    let dispatch_time = auth
        .chat
        .as_ref()
        .map(|_| interval!(state.jobs, mcp_dispatch));
    let mut response = crate::services::assistant_activity_decision::DECISION_PENDING
        .scope(
            pending.clone(),
            crate::services::machine_activity_service::ACTIVITY_ID.scope(
                activity.as_ref().map(|(_, id)| id.clone()),
                async {
                    let dispatch = Box::pin(dispatch_tools_call(
                        state,
                        auth,
                        session_id,
                        request,
                        client_accepts_sse,
                        billing_egress_permit,
                    ));
                    match call {
                        Some(call) => authorization::CALL.scope(call, dispatch).await,
                        None => dispatch.await,
                    }
                },
            ),
        )
        .await;
    drop(dispatch_time);
    let _finish = auth
        .chat
        .as_ref()
        .map(|_| interval!(state.jobs, mcp_result));
    if pending.load(std::sync::atomic::Ordering::Relaxed) && !tool_succeeded(&response) {
        response
            .extensions_mut()
            .insert(ToolOutcome::DecisionRequired);
    }
    if let (Some(chat), Some(window), Some(params), Some(digest)) = (
        auth.chat.as_ref(),
        window.as_ref(),
        request.params.as_ref(),
        response.extensions().get::<ToolResultDigest>(),
    ) {
        let normalized = retained_results::progress_params(params);
        let params = &normalized;
        let call = crate::services::assistant_continuation::call_digest(
            params
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default(),
            params.get("arguments").unwrap_or(&serde_json::Value::Null),
            &digest.0,
        );
        if crate::services::assistant_continuation::completed(
            &state.db,
            &chat.user_id,
            &chat.conversation_id,
            window,
            &call,
        )
        .await
        .is_err()
        {
            tracing::warn!(conversation_id = %chat.conversation_id, "Could not record tool progress digest");
        }
    }
    lark_diagnostics::decorate_current(&mut response);
    if let Some((chat, id)) = activity {
        use crate::services::service_tool_outcome as sto;
        let failure = activity_failure(&response);
        let ok = tool_succeeded(&response);
        let service_outcome = response
            .extensions()
            .get::<crate::models::assistant_conversation::ServiceToolOutcome>()
            .cloned()
            .or_else(|| {
                // Early RPC refusals (for example a changed binding) can
                // leave before there is any service metadata to attach.
                (!ok && !pending.load(std::sync::atomic::Ordering::Relaxed)
                    && sto::program_unsent())
                .then(|| {
                    sto::build(
                        sto::ServiceToolStage::TransportUnreachable,
                        None,
                        Some("execution_failed"),
                        None,
                        None,
                    )
                })
            });
        let _ = crate::services::assistant_nyxagent::activity_finished_for_turn_with_outcome(
            &state.db,
            &chat.user_id,
            &chat.conversation_id,
            chat.turn_id.as_deref().unwrap_or_default(),
            &id,
            crate::services::assistant_nyxagent::ActivityResult::Tool {
                ok,
                outcome: service_outcome.as_ref(),
            },
            failure,
        )
        .await;
    }
    response
}

async fn dispatch_tools_call(
    state: &AppState,
    auth: &McpAuthContext,
    session_id: Option<&str>,
    request: &JsonRpcRequest,
    client_accepts_sse: bool,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> Response {
    let params = match &request.params {
        Some(p) => p,
        None => return rpc_error(request.id.clone(), -32602, "Missing params"),
    };

    let tool_name = match params.get("name").and_then(|n| n.as_str()) {
        Some(n) => n,
        None => return rpc_error(request.id.clone(), -32602, "Missing tool name"),
    };

    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or(serde_json::json!({}));

    if programs::target(params) {
        let output =
            programs::execute(state, auth, session_id, params, billing_egress_permit).await;
        let mut response = rpc_success(request.id.clone(), output.result());
        if output.waiting() {
            response
                .extensions_mut()
                .insert(ToolOutcome::DecisionRequired);
        }
        return response;
    }

    // NyxAgent reaches discovered tools through the universal wrapper.
    // Use the direct SSH dispatcher, including its approval and receipt path.
    let (tool_name, arguments) = if tool_name == "nyx__call_tool"
        && chat_ssh::available(auth)
        && arguments.get("result_query").is_none()
        && let Some(name) = retry_identity::business_name(params)
        && SSH_META_TOOL_NAMES.contains(&name)
        && let Ok(inner) = retry_identity::decode_arguments(&arguments)
    {
        (name, inner)
    } else {
        (tool_name, arguments)
    };
    if let Some(chat) = auth.chat.as_ref().filter(|_| audit_chat_tool(tool_name)) {
        // Record execution requests and refusals. Never copy arbitrary tool names or
        // arguments into the audit chain; execution events identify resolved tools.
        let known_meta_tool = matches!(
            tool_name,
            "nyx__search_tools"
                | "nyx__discover_services"
                | "nyx__list_connected_services"
                | "nyx__connect_service"
                | "nyx__wait_for_connection"
                | "nyx__call_tool"
                | "nyx__diagnose_invocation"
                | "nyx__ssh_exec"
                | "nyx__ssh_list_services"
                | "nyx__resource_get"
                | "nyxid__read_tool_result"
        );
        let known_account_tool = tool_name.strip_prefix("nyxid__").is_some_and(|name| {
            crate::services::assistant_account_tools::TOOL_NAMES.contains(&name)
                || crate::services::assistant_everyday::class(name).is_some()
                || crate::services::assistant_team_tools::is_team_tool(tool_name)
        });
        let _ = audit_service::log_actor_event(
            state.db.clone(),
            &audit_service::AuditActor {
                user_id: auth.user_id.clone(),
                ip_address: auth.ip_address.clone(),
                user_agent: auth.user_agent.clone(),
                api_key_id: auth.api_key_id.clone(),
                api_key_name: auth.api_key_name.clone(),
            },
            "assistant_mcp_tool_call",
            Some(serde_json::json!({
                "conversation_id": chat.conversation_id,
                "agent_role": chat.role,
                "guest": chat.guest,
                "tool_name": if known_meta_tool || known_account_tool {
                    tool_name
                } else {
                    "service_tool"
                },
                "outcome": "requested",
            })),
        )
        .await;
    }

    let add_on = auth
        .chat
        .as_ref()
        .filter(|chat| chat.channel_guest.is_some());
    if let Some(chat) = add_on {
        if let Some(response) =
            guest_native_tool(state, auth, chat, tool_name, &arguments, request.id.clone()).await
        {
            return response;
        }
        if !matches!(tool_name, "nyx__search_tools" | "nyx__call_tool")
            && !guest_sheets_tool_name(tool_name)
            && !(tool_name == crate::services::assistant_tool_result_service::TOOL_NAME
                && retained_results::chat(auth).is_some())
        {
            let response = guest_refused_for_tool(tool_name, request.id.clone());
            if !tool_name.starts_with("nyx__") && !tool_name.starts_with("nyxid__") {
                return attach_chat_service_outcome_response(
                    auth,
                    response,
                    crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                    Some("owner_only"),
                    None,
                    None,
                )
                .await;
            }
            return response;
        }
    } else if let Some(refused) = guest_tool_refusal(auth, tool_name, request.id.clone()) {
        if !tool_name.starts_with("nyx__") && !tool_name.starts_with("nyxid__") {
            return attach_chat_service_outcome_response(
                auth,
                refused,
                crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                Some("owner_only"),
                None,
                None,
            )
            .await;
        }
        return refused;
    }

    if tool_name == crate::services::assistant_tool_result_service::TOOL_NAME {
        return Box::pin(retained_results::read(
            state,
            auth,
            &arguments,
            request.id.clone(),
        ))
        .await;
    }
    if tool_name.starts_with("nyxid__") {
        return Box::pin(handle_account_tool(
            state,
            auth,
            tool_name,
            &arguments,
            request.id.clone(),
            billing_egress_permit,
        ))
        .await;
    }
    if tool_name == crate::services::zoho_lark_transfer::chat::TOOL {
        return Box::pin(handle_archive_zoho(
            state,
            auth,
            &arguments,
            request.id.clone(),
        ))
        .await;
    }
    let mut auto_allowed = None;
    if tool_name.starts_with("nyx__")
        && !matches!(
            tool_name,
            "nyx__search_tools"
                | "nyx__discover_services"
                | "nyx__list_connected_services"
                | "nyx__call_tool"
                | "nyx__diagnose_invocation"
                | "nyx__wait_for_connection"
                | "nyx__ssh_list_services"
                | "nyx__ssh_exec"
                | "nyx__resource_get"
                | "nyx__attachment_read" | "nyx__attachment_list" | "nyx__conversation_history"
                | "nyx__machine_list"
                | "nyx__saved_logins"
                | "nyx__machine_list_files"
                | "nyx__machine_read_file"
                | "nyx__machine_job"
        )
        // The machine adapter applies this gate after live grants, controller
        // checks and argument normalization, sharing a card with machine_confirm.
        // This also covers calls wrapped in nyx__call_tool.
        && !crate::services::machine_tools::is_tool(tool_name)
        && let Some(chat) = auth
            .chat
            .as_ref()
            .filter(|chat| !chat.guest)
    {
        use crate::services::assistant_acknowledgement_service as acks;
        let class = acks::classify_owner_action(tool_name, &arguments);
        let facts = acks::ActionFacts {
            class,
            read_only: false,
            destructive: class == acks::OwnerActionClass::Destructive,
            delegation: false,
        };
        let gate = async {
            match acks::confirmation_needed(&state.db, chat, facts, false).await? {
                acks::Gate::Ask(need) => {
                    acks::confirm_action(
                        &state.db,
                        chat,
                        tool_name,
                        &arguments,
                        &need,
                        &meta_action_summary(tool_name, &arguments),
                    )
                    .await
                }
                acks::Gate::AutoAllowed(auto) => {
                    auto_allowed = Some(auto);
                    Ok(None)
                }
                acks::Gate::Proceed => Ok(None),
            }
        };
        match Box::pin(gate).await {
            Ok(Some(refusal)) => {
                return tool_trace::native_result(
                    request.id.clone(),
                    &crate::services::assistant_access_policy::with_frontend(
                        refusal,
                        &state.config.frontend_url,
                    ),
                    true,
                );
            }
            Err(_) => {
                return tool_result(request.id.clone(), &acks::unavailable().to_string(), true);
            }
            Ok(None) => {}
        }
    }
    if crate::services::machine_tools::is_tool(tool_name) {
        return handle_machine_tool(state, auth, tool_name, arguments, request.id.clone()).await;
    }
    if tool_name == crate::services::assistant_resource_service::TOOL_NAME {
        return Box::pin(handle_resource_get(
            state,
            auth,
            session_id,
            &arguments,
            request.id.clone(),
            billing_egress_permit,
        ))
        .await;
    }
    if tool_name == "nyx__artifact_delivery"
        && let Some(chat) = &auth.chat
        && artifacts_enabled(state, chat).await
    {
        return Box::pin(handle_artifact_delivery(
            state,
            auth,
            &arguments,
            request.id.clone(),
        ))
        .await;
    }
    if tool_name == "nyx__attachment_read" {
        return Box::pin(handle_attachment_read(
            state,
            auth,
            &arguments,
            request.id.clone(),
        ))
        .await;
    }
    if tool_name == "nyx__attachment_list" {
        return Box::pin(handle_attachment_list(
            state,
            auth,
            &arguments,
            request.id.clone(),
        ))
        .await;
    }
    if tool_name == "nyx__conversation_history" {
        return Box::pin(handle_conversation_history(
            state,
            auth,
            &arguments,
            request.id.clone(),
        ))
        .await;
    }
    if let Some(future) = dispatch_meta_tool(
        state,
        auth,
        session_id,
        tool_name,
        &arguments,
        request,
        client_accepts_sse,
        billing_egress_permit,
    ) {
        let response = future.await;
        let service_receipt = response
            .extensions()
            .get::<AutomaticServiceApprovalReceipt>();
        let auto_allowed = service_receipt.map(|receipt| receipt.auto).or(auto_allowed);
        if tool_succeeded(&response)
            && let (Some(auto), Some(chat)) = (auto_allowed, auth.chat.as_ref())
        {
            crate::services::assistant_acknowledgement_service::record_auto_allowed(
                &state.db,
                chat,
                tool_name,
                &arguments,
                &auto,
                &service_receipt
                    .map(|receipt| receipt.summary.clone())
                    .unwrap_or_else(|| meta_action_summary(tool_name, &arguments)),
            )
            .await;
        }
        return response;
    }

    // Service execution has its own frame; native tools must not carry its
    // catalog, authorization and proxy futures on every poll.
    Box::pin(dispatch_service_tool(
        state,
        auth,
        session_id,
        request,
        tool_name,
        arguments,
        billing_egress_permit,
        None,
    ))
    .await
}

fn guest_sheets_tool_name(name: &str) -> bool {
    name.split_once("__").is_some_and(|(service, operation)| {
        !service.is_empty() && matches!(operation, "sheets_get_values" | "sheets_append_values")
    })
}

fn guest_native_tool<'a>(
    state: &'a AppState,
    auth: &'a McpAuthContext,
    chat: &'a crate::services::assistant_acknowledgement_service::ChatAuthority,
    tool_name: &'a str,
    arguments: &'a serde_json::Value,
    id: Option<serde_json::Value>,
) -> futures::future::BoxFuture<'a, Option<Response>> {
    use crate::services::channel_guest_access::{guest_tools, personal_records};
    Box::pin(async move {
        if tool_name == super::agent_skills::GUEST_TOOL_NAME {
            return Some(handle_guest_skill(state, chat, arguments, id).await);
        }
        if !personal_records::is_tool(tool_name) {
            return None;
        }
        let owner = auth.effective_approval_owner_user_id();
        Some(
            match Box::pin(guest_tools::execute(
                &state.db, chat, &owner, tool_name, arguments,
            ))
            .await
            {
                Ok(value) => tool_result(id, &value.to_string(), false),
                Err(error) => {
                    let mut reply = serde_json::json!({
                        "error": error.error_key(), "error_code": error.error_code()
                    });
                    // Use only the fields offered under this guest's policy.
                    if matches!(error, crate::errors::AppError::BadRequest(_))
                        && let Ok(tools) = guest_tools::definitions(&state.db, chat, &owner).await
                        && let Some(message) =
                            personal_records::argument_message(tool_name, arguments, &tools)
                    {
                        reply["message"] = message.into();
                    }
                    tool_result(id, &reply.to_string(), true)
                }
            },
        )
    })
}

// Select before polling: constructing every meta-tool in one async match makes
// unrelated native calls carry all of its debug-frame temporaries.
#[allow(clippy::too_many_arguments)]
fn dispatch_meta_tool<'a>(
    state: &'a AppState,
    auth: &'a McpAuthContext,
    session_id: Option<&'a str>,
    tool_name: &'a str,
    arguments: &'a serde_json::Value,
    request: &'a JsonRpcRequest,
    client_accepts_sse: bool,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> Option<futures::future::BoxFuture<'a, Response>> {
    Some(match tool_name {
        "nyx__search_tools" => Box::pin(handle_meta_search(
            state,
            auth,
            session_id,
            arguments,
            request.id.clone(),
            client_accepts_sse,
        )),
        "nyx__discover_services" => Box::pin(handle_meta_discover(
            state,
            auth,
            arguments,
            request.id.clone(),
        )),
        "nyx__list_connected_services" => Box::pin(handle_meta_list_connected(
            state,
            auth,
            arguments,
            request.id.clone(),
        )),
        "nyx__connect_service" => Box::pin(handle_meta_connect(
            state,
            auth,
            session_id,
            arguments,
            request.id.clone(),
            client_accepts_sse,
        )),
        "nyx__wait_for_connection" => Box::pin(handle_wait_for_connection(
            state,
            auth,
            session_id,
            arguments,
            request.id.clone(),
            client_accepts_sse,
        )),
        "nyx__call_tool" => Box::pin(handle_meta_call_tool(
            state,
            auth,
            session_id,
            arguments,
            request.id.clone(),
            client_accepts_sse,
            billing_egress_permit,
        )),
        "nyx__diagnose_invocation" => Box::pin(handle_invocation_diagnostic(
            state,
            auth,
            arguments,
            request.id.clone(),
        )),
        // NyxID's built-in oracle is permanently retired. The tools are no
        // longer listed; a client that still names one is told so, as an
        // error result it can read, instead of an unknown-tool fault.
        name if name.starts_with("nyx__oracle_") => Box::pin(async move {
            tool_result(
                request.id.clone(),
                &crate::errors::AppError::OracleRetired.to_string(),
                true,
            )
        }),
        "nyx__ssh_exec" | "nyx__ssh_list_services" => Box::pin(async move {
            if is_scoped_api_key(auth) {
                return tool_result(
                    request.id.clone(),
                    "SSH meta-tools are not available for scoped API keys. \
                     Use an unrestricted API key or OAuth.",
                    true,
                );
            }
            if tool_name == "nyx__ssh_exec" {
                return handle_mcp_ssh_exec(
                    state,
                    auth,
                    arguments,
                    request.id.clone(),
                    billing_egress_permit,
                )
                .await;
            }
            handle_mcp_ssh_list(state, auth, request.id.clone()).await
        }),
        _ => return None,
    })
}

async fn handle_invocation_diagnostic(
    state: &AppState,
    auth: &McpAuthContext,
    arguments: &serde_json::Value,
    request_id: Option<serde_json::Value>,
) -> Response {
    if guest_turn(auth) {
        return guest_refused(request_id);
    }
    let Some(handle) = arguments.get("handle").and_then(serde_json::Value::as_str) else {
        return rpc_error(request_id, -32602, "Missing handle");
    };
    let auth_user = match diagnostic_dispatch_auth(auth) {
        Ok(auth) => auth,
        Err(_) => return tool_result(request_id, "Invocation diagnostic unavailable", true),
    };
    let credential = match auth.auth_method {
        AuthMethod::AccessToken if !auth.sender_constrained => auth
            .caller_token
            .as_deref()
            .map(crate::services::monitoring_service::CallerCredential::Bearer),
        AuthMethod::ApiKey => auth
            .diagnostic_credential
            .as_deref()
            .map(crate::services::monitoring_service::CallerCredential::ApiKey),
        _ => None,
    };
    let result = super::invocation_diagnostics::redeem_with_credential(
        state,
        &auth_user,
        handle,
        credential,
        &crate::telemetry::TelemetryContext::default(),
    )
    .await;
    let mut response = match result {
        Ok(crate::services::invocation_diagnostic_service::RedeemResult::Completed {
            diagnostic,
            ..
        }) => {
            let text = serde_json::to_string(&diagnostic).unwrap_or_else(|_| {
                r#"{"observation":"unknown","assessment":"unknown","outcome":"unavailable"}"#.into()
            });
            rpc_success(
                request_id,
                serde_json::json!({
                    "content": [{"type":"text","text":text}],
                    "structuredContent": {"nyxid_invocation_diagnostic_result": diagnostic},
                    "isError": false
                }),
            )
        }
        Ok(crate::services::invocation_diagnostic_service::RedeemResult::NotReady)
        | Err(crate::errors::AppError::DiagnosticNotReady) => tool_result(
            request_id,
            r#"{"error":"diagnostic_not_ready","retry_after":1}"#,
            true,
        ),
        Err(crate::errors::AppError::NotFound(_)) => {
            tool_result(request_id, "Invocation diagnostic not found", true)
        }
        Err(_) => tool_result(request_id, "Invocation diagnostic unavailable", true),
    };
    response
        .headers_mut()
        .append(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn handle_resource_get(
    state: &AppState,
    auth: &McpAuthContext,
    session_id: Option<&str>,
    arguments: &serde_json::Value,
    request_id: Option<serde_json::Value>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> Response {
    use crate::services::assistant_resource_service as resources;
    if let Some(refused) = guest_tool_refusal(auth, resources::TOOL_NAME, request_id.clone()) {
        return refused;
    }
    let Some(chat) = &auth.chat else {
        return tool_result(
            request_id,
            "Resource retrieval requires an assistant turn.",
            true,
        );
    };
    let parsed = match serde_json::from_value::<resources::GetRequest>(arguments.clone()) {
        Ok(parsed) => parsed,
        Err(_) => return tool_result(request_id, "Use ref and output=attach or inspect.", true),
    };
    let row = match resources::load(
        &state.db,
        chat,
        &parsed.resource_ref,
        parsed.output,
        parsed.acknowledgement_id.as_deref(),
    )
    .await
    {
        Ok(row) => row,
        Err(error) => return tool_result(request_id, &error.public_message(), true),
    };
    let tool_name = row.source.tool_name.clone();
    let mut source_arguments = row.arguments.clone();
    let acknowledgement_id = parsed.acknowledgement_id.as_deref().or_else(|| {
        (chat.turn_id.as_deref() != Some(row.turn_id.as_str()))
            .then(|| {
                row.pending_confirmation
                    .as_ref()
                    .map(|pending| pending.acknowledgement_id.as_str())
            })
            .flatten()
    });
    if let Some(id) = acknowledgement_id {
        source_arguments["acknowledgement_id"] = serde_json::json!(id);
    }
    let request = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: request_id,
        method: "tools/call".into(),
        params: None,
    };
    Box::pin(dispatch_service_tool(
        state,
        auth,
        session_id,
        &request,
        &tool_name,
        source_arguments,
        billing_egress_permit,
        Some((row, parsed.output)),
    ))
    .await
}

async fn materialize_resource_content(
    state: &AppState,
    auth: &McpAuthContext,
    row: &crate::models::assistant_resource::AssistantResource,
    output: crate::services::assistant_resource_service::Output,
    response: mcp_service::ToolResponse,
) -> crate::errors::AppResult<Vec<serde_json::Value>> {
    use crate::services::assistant_resource_service as resources;
    if !(200..300).contains(&response.status) {
        return Err(crate::errors::AppError::BadRequest(format!(
            "Source read failed ({}); image was not attached.",
            response.status
        )));
    }
    let chat = auth
        .chat
        .as_ref()
        .ok_or(crate::errors::AppError::AssistantTurnRequired)?;
    resources::require_live(&state.db, chat).await?;
    let read = response.resources.as_ref().ok_or_else(resources::stale)?;
    let candidate = resources::select(row, read)?;
    let current = resources::in_current_turn(&state.db, chat, row, read).await?;
    let row = &current;
    let media = if row.completed {
        None
    } else {
        Some(resources::fetch(candidate).await?)
    };
    let attached = crate::services::assistant_nyxagent::attach_resource_image(
        &state.db,
        &state.encryption_keys,
        chat,
        row,
        media.as_ref(),
        output,
    )
    .await?;
    let mut note = format!(
        "Image retained in this turn as attachment {} ({}, {} bytes).",
        attached.attachment.id, attached.attachment.content_type, attached.attachment.size
    );
    if output == resources::Output::Attach {
        let (destination, supported) =
            resolved_image_destination(state, &chat.user_id, &attached.routing).await;
        note.push_str(&image_note(
            &destination,
            attached.guest,
            supported,
            attached.routing.also.len(),
        ));
    } else {
        note.push_str(" Requested model inspection; pixels are supplied if this model supports images. This request does not enable channel delivery.");
    }
    Ok(vec![serde_json::json!({"type":"text","text":note})])
}

// Construct large child futures outside the dispatch poll frame. Wrapped
// resource calls keep both universal and service dispatch frames on the stack.
fn box_tool_future<'a, F>(make: impl FnOnce() -> F) -> futures::future::BoxFuture<'a, F::Output>
where
    F: std::future::Future + Send + 'a,
{
    Box::pin(make())
}

#[allow(clippy::too_many_arguments)]
fn dispatch_service_tool<'a>(
    state: &'a AppState,
    auth: &'a McpAuthContext,
    session_id: Option<&'a str>,
    request: &'a JsonRpcRequest,
    tool_name: &'a str,
    arguments: serde_json::Value,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    resource: Option<(
        crate::models::assistant_resource::AssistantResource,
        crate::services::assistant_resource_service::Output,
    )>,
) -> futures::future::BoxFuture<'a, Response> {
    Box::pin(async move {
        // -- Service tool: verify activation (when stateful), load, resolve, execute --
        let activated = match session_id {
            Some(sid) => match state.mcp_sessions.get_activated_service_ids(sid).await {
                Ok(activated) => Some(activated),
                Err(error) => {
                    tracing::error!(%error, "Failed to load activated MCP services");
                    return rpc_error(request.id.clone(), -32603, "Internal error");
                }
            },
            None => None,
        };

        // Scoped discovery so resolve_tool_call can't match tools whose
        // only dispatchable routes fall outside the caller's API-key node scope
        // (twentieth-round Codex P2).
        let catalog = match mcp_service::load_operation_catalog(
            &state.db,
            state.node_ws_manager.as_ref(),
            &auth.user_id,
            mcp_node_scope(auth),
            mcp_service_scope(auth),
        )
        .await
        {
            Ok(catalog) => catalog,
            Err(e) => {
                if crate::services::lark_attachment_tool::diagnostics::active() {
                    crate::services::lark_attachment_tool::diagnostics::error(&e);
                    tracing::error!(
                        error_code = e.error_code(),
                        "Attachment tool catalog unavailable"
                    );
                } else {
                    tracing::error!("Failed to load tools for execution: {e}");
                }
                let (stage, code) = crate::services::service_tool_outcome::classify_app_error(&e);
                return chat_tool_result_with_outcome(
                    auth,
                    request.id.clone(),
                    "Failed to load tools",
                    true,
                    crate::services::service_tool_outcome::build(
                        stage,
                        None,
                        Some(code),
                        None,
                        None,
                    ),
                );
            }
        };

        let services = catalog.services;
        let (service, endpoint) = match mcp_service::resolve_tool_call(tool_name, &services) {
            Some(pair) => pair,
            None => {
                if let Some(response) = box_tool_future(|| {
                    unavailable_tool_result(
                        state,
                        auth,
                        tool_name,
                        &catalog.unavailable_connections,
                        request.id.clone(),
                    )
                })
                .await
                {
                    return response;
                }
                if mcp_service::unpublished_tool(
                    &state.db,
                    tool_name,
                    &services,
                    &catalog.unpublished_services,
                )
                .await
                .unwrap_or(false)
                {
                    return chat_tool_result_with_outcome(
                        auth,
                        request.id.clone(),
                        &serde_json::json!({"error":"tool_operation_not_published","error_code":12700,"message":crate::errors::AppError::ToolOperationNotPublished.to_string()}).to_string(),
                        true,
                        crate::services::service_tool_outcome::build(
                            crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                            None,
                            Some("tool_operation_not_published"),
                            None,
                            None,
                        ),
                    );
                }
                if mcp_service::inactive_workspace_tool(tool_name, &services) {
                    return chat_tool_result_with_outcome(
                        auth,
                        request.id.clone(),
                        &crate::errors::AppError::WorkspaceDestinationsNotActivated.to_string(),
                        true,
                        crate::services::service_tool_outcome::build(
                            crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                            None,
                            Some("workspace_destinations_not_activated"),
                            None,
                            None,
                        ),
                    );
                }
                return chat_tool_result_with_outcome(
                    auth,
                    request.id.clone(),
                    &format!(
                        "Unknown tool: {tool_name}. Use nyx__search_tools to find and activate tools."
                    ),
                    true,
                    crate::services::service_tool_outcome::build(
                        crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                        None,
                        Some("unknown_tool"),
                        None,
                        None,
                    ),
                );
            }
        };

        let visible_connection_id = visible_connection_id_for_chat(state, auth, service).await;

        if crate::services::lark_attachment_tool::is_attachment_operation(endpoint) {
            crate::services::lark_attachment_tool::diagnostics::bind(&service.service_id);
        }

        if let Some((row, _)) = &resource
            && !crate::services::assistant_resource_service::matches_endpoint(
                row, service, endpoint,
            )
        {
            return chat_tool_result_with_outcome(
                auth,
                request.id.clone(),
                &crate::services::assistant_resource_service::stale().to_string(),
                true,
                crate::services::service_tool_outcome::build(
                    crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                    None,
                    Some("invalid_tool_arguments"),
                    Some(&endpoint.name),
                    visible_connection_id.clone(),
                ),
            );
        }

        if let Some(response) =
            box_tool_future(|| chat_service_gate(state, auth, service, request.id.clone())).await
        {
            return attach_chat_service_outcome_response(
                auth,
                response,
                crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                None,
                Some(&endpoint.name),
                visible_connection_id.clone(),
            )
            .await;
        }
        // Enforce API-key service scope before activation/execute -- scoped keys
        // must not reach execute_tool for services outside their allow-list.
        if let Err(resp) = ensure_service_in_scope(auth, service, request.id.clone()) {
            return attach_chat_service_outcome_response(
                auth,
                resp,
                crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                Some("service_scope_forbidden"),
                Some(&endpoint.name),
                visible_connection_id.clone(),
            )
            .await;
        }

        // Guard: only allow execution if the service is activated (stateful mode).
        // Stateless API-key requests bypass the activation gate.
        if let Some(ref activated_set) = activated
            && !activated_set.contains(&service.service_id)
        {
            return chat_tool_result_with_outcome(
                auth,
                request.id.clone(),
                &format!(
                    "Tool '{}' belongs to service '{}' which is not activated. \
                 Use nyx__search_tools to activate it first.",
                    tool_name, service.service_name,
                ),
                true,
                crate::services::service_tool_outcome::build(
                    crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                    None,
                    Some("service_not_activated"),
                    Some(&endpoint.name),
                    visible_connection_id.clone(),
                ),
            );
        }

        let execution_arguments = webhook_execution_arguments(auth, &arguments);
        let mut prepared = match mcp_service::prepare_chat_proxy_tool_call(
            &state.db,
            &state.encryption_keys,
            if crate::services::raw_attachment_tool::has_handle(endpoint, &execution_arguments)
                && !crate::services::lark_attachment_tool::is_attachment_operation(endpoint)
            {
                auth.attachment_chat()
            } else {
                auth.chat.as_ref()
            },
            &auth.assistant_operation_scopes,
            service,
            endpoint,
            &execution_arguments,
        )
        .await
        {
            Ok(prepared) => prepared.with_acknowledgement(
                auth.chat
                    .as_ref()
                    .and_then(|_| arguments["acknowledgement_id"].as_str()),
            ),
            Err(e) => {
                if crate::services::lark_attachment_tool::is_attachment_operation(endpoint) {
                    crate::services::lark_attachment_tool::diagnostics::error(&e);
                }
                let (stage, code) = crate::services::service_tool_outcome::classify_app_error(&e);
                let response = chat_tool_result_with_outcome(
                    auth,
                    request.id.clone(),
                    &format!("Invalid tool arguments: {}", e.public_message()),
                    true,
                    crate::services::service_tool_outcome::build(
                        stage,
                        None,
                        Some(code),
                        Some(&endpoint.name),
                        visible_connection_id.clone(),
                    ),
                );
                return if matches!(
                    e,
                    crate::errors::AppError::BadRequest(_)
                        | crate::errors::AppError::ValidationError(_)
                ) {
                    guest_service_failure(auth, GuestServiceFailure::InvalidToolArguments, response)
                } else {
                    response
                };
            }
        };
        if let Err(error) =
            prepared.authorize_agent_operations(&auth.assistant_operation_scopes, service, endpoint)
        {
            let response = operation_access_failure(auth, request.id.clone(), &error);
            return attach_chat_service_outcome_response(
                auth,
                response,
                crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                Some("operation_scope_forbidden"),
                Some(&endpoint.name),
                visible_connection_id.clone(),
            )
            .await;
        }
        if let Some(refused) = guest_service_refusal(
            state,
            auth,
            service,
            endpoint,
            &prepared,
            request.id.clone(),
        )
        .await
        {
            return attach_chat_service_outcome_response(
                auth,
                refused,
                crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                None,
                Some(&endpoint.name),
                visible_connection_id.clone(),
            )
            .await;
        }
        if auth.execution_permission.is_some()
            && auth
                .chat
                .as_ref()
                .is_none_or(|chat| chat.channel_guest.is_none())
        {
            let result = async {
                let user = permission_dispatch_auth(auth)?;
                prepared
                    .admit_execution_permission(state, &user, service, endpoint)
                    .await
            }
            .await;
            if let Err(error) = result {
                let (stage, code) =
                    crate::services::service_tool_outcome::classify_app_error(&error);
                let response = permission_admission_failure(state, request.id.clone(), error);
                return attach_chat_service_outcome_response(
                    auth,
                    response,
                    stage,
                    Some(code),
                    Some(&endpoint.name),
                    visible_connection_id.clone(),
                )
                .await;
            }
        }
        if endpoint.path == crate::services::catalog_spec_registry::GITHUB_REFS
            && endpoint.method == "PATCH"
        {
            Box::pin(github_reads::classify_ref(
                state,
                auth,
                service,
                endpoint,
                &mut prepared,
                billing_egress_permit,
            ))
            .await;
        }
        let mut auto_allowed = match box_tool_future(|| {
            webhook_service_gate(
                state,
                auth,
                service,
                endpoint,
                &prepared,
                tool_name,
                &arguments,
                request.id.clone(),
            )
        })
        .await
        {
            Ok(auto) => auto,
            Err(refused) => {
                return attach_chat_service_outcome_response(
                    auth,
                    refused,
                    crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                    None,
                    Some(&endpoint.name),
                    visible_connection_id.clone(),
                )
                .await;
            }
        };
        let operation = prepared.operation_descriptor();
        let approval = match box_tool_future(|| {
            authorize_mcp_tool_operation(
                state,
                auth,
                service,
                &operation,
                request.id.clone(),
                Some(&mut prepared),
            )
        })
        .await
        {
            Ok(auto) => auto,
            Err(resp) => {
                return attach_chat_service_outcome_response(
                    auth,
                    resp,
                    crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                    None,
                    Some(&endpoint.name),
                    visible_connection_id.clone(),
                )
                .await;
            }
        };

        if endpoint.name == "review_pending_deployments"
            && let Err(message) = Box::pin(github_reads::prepare_review(
                state,
                auth,
                service,
                endpoint,
                &arguments,
                &mut prepared,
                billing_egress_permit,
            ))
            .await
        {
            return github_reads::invalid_review(
                auth,
                request.id.clone(),
                &message,
                visible_connection_id,
            );
        }

        if let Some(auto) = approval {
            auto_allowed = Some((
                auto,
                prepared.service_approval_summary(service, endpoint, &operation),
            ));
        }

        let async_watch = if endpoint.async_operation.is_some() {
            if let Some(chat) = auth.chat.as_ref().filter(|chat| {
                !chat.guest
                    || endpoint
                        .async_operation
                        .as_ref()
                        .is_none_or(|contract| contract.presentation.is_none())
            }) {
                match crate::services::async_service_operation::reserve_with_artifacts(
                    &state.db,
                    chat,
                    service,
                    endpoint,
                    &arguments,
                    artifacts_enabled(state, chat).await,
                )
                .await
                {
                    Ok(watch) => Some(watch),
                    Err(error) => {
                        let (stage, code) =
                            crate::services::service_tool_outcome::classify_app_error(&error);
                        return chat_tool_result_with_outcome(
                            auth,
                            request.id.clone(),
                            &error.public_message(),
                            true,
                            crate::services::service_tool_outcome::build(
                                stage,
                                None,
                                Some(code),
                                Some(&endpoint.name),
                                visible_connection_id.clone(),
                            ),
                        );
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some((row, _)) = &resource {
            let Some(chat) = &auth.chat else {
                return tool_result(request.id.clone(), "Assistant turn required", true);
            };
            if let Err(error) =
                crate::services::assistant_resource_service::require_live(&state.db, chat).await
            {
                let (stage, code) =
                    crate::services::service_tool_outcome::classify_app_error(&error);
                return chat_tool_result_with_outcome(
                    auth,
                    request.id.clone(),
                    &error.public_message(),
                    true,
                    crate::services::service_tool_outcome::build(
                        stage,
                        None,
                        Some(code),
                        Some(&endpoint.name),
                        visible_connection_id.clone(),
                    ),
                );
            }
            prepared.bind_resource(row.source.clone());
        }
        let prepared = if matches!(
            service.source,
            mcp_service::McpToolSource::UserManaged { .. }
        ) {
            prepared
                .with_automatic_receipt(
                    auto_allowed.as_ref().map(|(choice, _)| *choice),
                    tool_name,
                    &arguments,
                    auto_allowed
                        .as_ref()
                        .map(|(_, summary)| summary.as_str())
                        .unwrap_or_default(),
                )
                .with_async_submission(async_watch.as_ref())
        } else {
            prepared
        };
        let mut exec_ctx = mcp_exec_context(auth);
        if resource.is_some() {
            exec_ctx.response_body_limit =
                Some(crate::services::resource_adapter::MAX_SOURCE_BYTES);
        }
        update_activity_label(
            state,
            auth,
            &format!("{}__{}", service.service_slug, endpoint.name),
        )
        .await;

        let execution = mcp_service::execute_tool_response_with_outcome(
            &state.http_client,
            &state.db,
            &state.encryption_keys,
            &state.node_ws_manager,
            &state.billing,
            &auth.user_id,
            auth.billing_principal_user_id(),
            service,
            endpoint,
            prepared,
            &state.jwt_keys,
            &state.config,
            &state.connection_expiry_notifier,
            &state.token_exchange_cache,
            &state.cloud_response_cache,
            &exec_ctx,
            billing_egress_permit,
        )
        .await;
        if let Some(watch) = &async_watch
            && let Err(error) =
                crate::services::async_service_operation::submitted(state, watch, &execution).await
        {
            tracing::warn!(watch_id = %watch.id, code = error.error_code(), "Async submission tracking deferred");
        }
        let failure_outcome = execution_error_service_outcome(
            &execution,
            &endpoint.name,
            visible_connection_id.clone(),
        );
        let execution = execution.and_then(mcp_service::McpToolExecutionOutcome::into_response);
        let diagnostic = service_failure_handle(state, auth, service, &execution).await;
        let mut response = match execution {
            Ok(r) => r,
            Err(crate::errors::AppError::ApiKeyScopeForbidden(msg)) => {
                if let Some(outcome) = failure_outcome {
                    return chat_tool_result_with_outcome(
                        auth,
                        request.id.clone(),
                        &msg,
                        true,
                        outcome,
                    );
                }
                return tool_result(request.id.clone(), &msg, true);
            }
            Err(error @ crate::errors::AppError::RequestBodyTooLarge { .. }) => {
                let resp = request_body_too_large_tool_result(request.id.clone(), &error);
                if let Some(outcome) = failure_outcome {
                    return attach_chat_service_outcome_response(
                        auth,
                        resp,
                        crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                        Some("request_body_too_large"),
                        outcome.operation.as_deref(),
                        outcome.connection_id,
                    )
                    .await;
                }
                return resp;
            }
            Err(crate::errors::AppError::ServiceConcurrencyLimited) => {
                let mut resp = concurrency_limited_response(request.id.clone());
                if auth.chat.is_some()
                    && let Some(outcome) = failure_outcome
                {
                    resp.extensions_mut().insert(outcome);
                }
                return resp;
            }
            Err(e) => {
                if crate::services::lark_attachment_tool::is_attachment_operation(endpoint) {
                    crate::services::lark_attachment_tool::diagnostics::error(&e);
                    tracing::warn!(
                        error_code = e.error_code(),
                        "Attachment tool execution failed"
                    );
                } else {
                    tracing::warn!("Tool execution failed for {tool_name}: {e}");
                }
                let chat_outcome = auth.chat.is_some().then_some(failure_outcome).flatten();
                return tool_failure_with_outcome_and_diagnostic(
                    request.id.clone(),
                    &format!("Tool execution failed: {}", e.public_message()),
                    chat_outcome.as_ref(),
                    diagnostic.as_ref(),
                );
            }
        };

        if async_watch.is_some() && (200..300).contains(&response.status) {
            response.text.push_str("\nNyxID will wake this originating thread with the asynchronous result and deliver to its original place. End this turn or do other work; do not poll this operation yourself.");
        }
        // Audit log -- attribute the API key when the caller is an agent.
        if !crate::services::lark_attachment_tool::is_attachment_operation(endpoint)
            || !crate::services::lark_attachment_tool::diagnostics::active()
        {
            audit_service::log_async(
                state.db.clone(),
                Some(auth.user_id.clone()),
                "mcp_tool_call".to_string(),
                Some(serde_json::json!({
                    "tool": tool_name,
                    "service_id": service.service_id,
                    "response_status": response.status,
                    "agent_role": auth.chat.as_ref().map(|chat| chat.role),
                })),
                auth.ip_address.clone(),
                auth.user_agent.clone(),
                auth.api_key_id.clone(),
                auth.api_key_name.clone(),
            );
        }

        if mcp_service::github::job_log::enabled(endpoint) {
            Box::pin(github_reads::annotate_log(
                state,
                auth,
                service,
                &arguments,
                &mut response,
                billing_egress_permit,
            ))
            .await;
        }
        let concurrency = response.concurrency.take();
        let provider_detail = response.provider_detail.take();
        let is_policy_refusal = response.is_policy_refusal();
        let wire_status = response.wire_downstream_status();
        let program_settled = response.program_settled();
        let product_error_code = response.product_error_code();
        let body_error_code = response.response_body_error_code();
        let mut resource_materialization_failed = false;
        let mut policy_text = String::new();
        let (content, is_error, failure) = if is_policy_refusal {
            if let (Some((row, output)), Some(chat)) = (&resource, auth.chat.as_ref())
                && let Ok(refusal) = serde_json::from_str::<serde_json::Value>(&response.text)
                && refusal["error"] == "acknowledgement_required"
                && let Some(id) = refusal["acknowledgement_id"].as_str()
                && let Err(error) = crate::services::assistant_resource_service::bind_confirmation(
                    &state.db, chat, row, *output, id,
                )
                .await
            {
                tracing::warn!(
                    code = error.error_code(),
                    "Resource confirmation could not be retained"
                );
                response.text = serde_json::json!({
                "error": "resource_confirmation_unavailable",
                "message": "The image intent could not be saved for confirmation.",
                "instructions": "Do not use the source card to retry this image intent. Resolve any existing image confirmation, or reread the source in a new turn.",
                "source_policy": refusal,
            }).to_string();
            }
            policy_text = response.text.clone();
            box_tool_future(|| service_tool_content(state, auth, tool_name, response, None)).await
        } else if let Some((row, output)) = &resource {
            let result = box_tool_future(|| {
                materialize_resource_content(state, auth, row, *output, response)
            })
            .await;
            match result {
                Ok(content) => (content, false, None),
                Err(error) => {
                    resource_materialization_failed = true;
                    (
                        vec![serde_json::json!({"type":"text","text":error.public_message()})],
                        true,
                        Some(crate::models::assistant_conversation::ToolFailure {
                            reason: None,
                            kind: "resource_unavailable".into(),
                            status: None,
                        }),
                    )
                }
            }
        } else {
            box_tool_future(|| service_tool_content(state, auth, tool_name, response, None)).await
        };
        if !is_error
            && !matches!(
                service.source,
                mcp_service::McpToolSource::UserManaged { .. }
            )
            && let (Some((auto, summary)), Some(chat)) = (auto_allowed, auth.chat.as_ref())
        {
            crate::services::assistant_acknowledgement_service::record_auto_allowed(
                &state.db, chat, tool_name, &arguments, &auto, &summary,
            )
            .await;
        }
        let chat_outcome = auth.chat.is_some().then(|| {
            tool_response_service_outcome(
                is_policy_refusal,
                &policy_text,
                wire_status,
                product_error_code,
                body_error_code,
                resource_materialization_failed,
                &endpoint.name,
                visible_connection_id,
            )
        });
        let answer = program::ServiceToolResult::from_response(
            content,
            is_error,
            is_policy_refusal,
            program_settled,
            body_error_code.is_some() || resource_materialization_failed,
        );
        let mut result = box_tool_future(|| {
            service_response(
                state,
                auth,
                request.id.clone(),
                endpoint,
                answer,
                chat_outcome,
                diagnostic.as_ref(),
                false,
            )
        })
        .await;
        classify_service_tool_response(&mut result, is_policy_refusal, failure, provider_detail);
        match concurrency {
            Some(lease) => lease.hold_response(result),
            None => result,
        }
    })
}

async fn service_failure_handle(
    state: &AppState,
    auth: &McpAuthContext,
    service: &mcp_service::McpToolService,
    execution: &crate::errors::AppResult<mcp_service::ToolResponse>,
) -> Option<crate::services::invocation_diagnostic_service::IssuedHandle> {
    use crate::services::invocation_diagnostic_service as diagnostics;
    if !state.config.invocation_diagnostics_enabled
        || !diagnostics::can_probe(
            &auth.auth_method,
            Some(crate::models::api_key::ApiKeyPurpose::General),
            auth.acting_client_id.as_deref(),
        )
        || auth.sender_constrained
        || auth.chat.as_ref().is_some_and(|chat| chat.guest)
    {
        return None;
    }
    let eligible = match execution {
        Ok(response) => (500..600).contains(&response.status) && !response.is_policy_refusal(),
        Err(error) => diagnostics::eligible_error(error),
    };
    if !eligible {
        return None;
    }
    let mcp_service::McpToolSource::UserManaged {
        user_service_id, ..
    } = &service.source
    else {
        return None;
    };
    match diagnostics::issue(
        &state.db,
        &state.config,
        diagnostics::IssueIdentity::new(
            &auth.user_id,
            &auth.auth_method,
            auth.api_key_id.as_deref(),
            auth.api_key_credential_id.as_deref(),
            auth.acting_client_id
                .as_deref()
                .or(auth.oauth_client_id.as_deref()),
        )
        // MCP authentication rejects every non-General API-key purpose before
        // constructing this execution context.
        .with_api_key_purpose(crate::models::api_key::ApiKeyPurpose::General),
        user_service_id,
    )
    .await
    {
        Ok(handle) => handle,
        Err(crate::errors::AppError::MonitoringNotConfigured) => None,
        Err(error) => {
            tracing::warn!(
                code = error.error_code(),
                "Invocation diagnostic handle was not issued"
            );
            None
        }
    }
}

fn tool_failure_with_outcome_and_diagnostic(
    id: Option<serde_json::Value>,
    original_error: &str,
    outcome: Option<&crate::models::assistant_conversation::ServiceToolOutcome>,
    diagnostic: Option<&crate::services::invocation_diagnostic_service::IssuedHandle>,
) -> Response {
    program::failure_message(original_error);
    let content = vec![serde_json::json!({"type":"text","text":original_error})];
    content_result_with_outcome_and_diagnostic(id, content, true, outcome, diagnostic)
}

/// Build the execution context passed to `mcp_service::execute_tool` from
/// the authenticated MCP caller -- API key identity + node scope.
fn mcp_exec_context<'a>(auth: &'a McpAuthContext) -> mcp_service::McpExecContext<'a> {
    use crate::services::identity_service::{PrincipalClaims, RequestToken};

    let mut restrictions = jwt::TokenRestrictionClaims::from_authenticated_scope(
        &auth.scope,
        auth.resource_uris.as_deref(),
        auth.allow_all_services,
        &auth.allowed_service_ids,
        auth.allow_all_nodes,
        &auth.allowed_node_ids,
    );
    restrictions.oauth_lineage = auth.oauth_lineage.clone();
    mcp_service::McpExecContext {
        principal: Box::new(PrincipalClaims::for_request(
            &auth.auth_method,
            &auth.user_id,
            auth.api_key_id.as_deref(),
            auth.chat.as_ref(),
            auth.org_agent_access.as_deref(),
            RequestToken {
                jti: match auth.program_identity.as_ref() {
                    Some(programs::Identity::Access(claims)) => Some(claims.jti.as_str()),
                    _ => None,
                },
                session_id: auth.parent_session_id.as_deref(),
                oauth_client_id: auth.oauth_client_id.as_deref(),
                acting_client_id: auth.acting_client_id.as_deref(),
            },
        )),
        strict_response_utf8: false,
        execution_permission: auth.execution_permission.as_ref(),
        attachment_owner_key: auth.attachment_chat().is_some(),
        assistant_chat: auth.chat.as_ref(),
        response_body_limit: None,
        actor_user_id: Some(&auth.user_id),
        caller_token: auth.caller_token.as_deref(),
        delegation_restrictions: Box::new(restrictions),
        attribution: Some(
            crate::services::service_insights_activity::RequestAttribution {
                actor: crate::services::audit_service::AuditActor {
                    user_id: auth.user_id.clone(),
                    api_key_id: auth.api_key_id.clone(),
                    api_key_name: auth.api_key_name.clone(),
                    ip_address: auth.ip_address.clone(),
                    user_agent: auth.user_agent.clone(),
                },
                auth_kind: match auth.auth_method {
                    AuthMethod::Session => "session",
                    AuthMethod::AccessToken => "access_token",
                    AuthMethod::ApiKey => "api_key",
                    AuthMethod::ServiceAccount => "service_account",
                    AuthMethod::Delegated => "delegated",
                    AuthMethod::Relay => "relay",
                }
                .into(),
                oauth_client_id: auth.oauth_client_id.clone(),
                acting_client_id: auth.acting_client_id.clone(),
                api_key_credential_id: auth.api_key_credential_id.clone(),
            },
        ),
        org_agent_access: auth.org_agent_access.as_deref(),
        agent_owner: auth.assistant_agent_owner_id.as_deref(),
        operation_scopes: Some(&auth.assistant_operation_scopes),
        api_key_id: auth.api_key_id.as_deref(),
        api_key_credential_id: auth.api_key_credential_id.as_deref(),
        allow_all_nodes: auth.allow_all_nodes,
        allowed_node_ids: &auth.allowed_node_ids,
    }
}

/// Derive the MCP node-scope filter from the authenticated caller.
/// Scoped API keys get an `Allowed` scope so the discovery chain hides
/// tools whose only dispatchable routes are outside the allow-list (matches
/// `execute_tool`'s runtime scope check). Non-API-key callers and keys
/// with `allow_all_nodes` get `Unrestricted`.
fn mcp_node_scope<'a>(auth: &'a McpAuthContext) -> mcp_service::NodeScope<'a> {
    if auth.allow_all_nodes {
        mcp_service::NodeScope::Unrestricted
    } else {
        mcp_service::NodeScope::Allowed(auth.allowed_node_ids.as_slice())
    }
}

#[allow(clippy::result_large_err)]
async fn authorize_mcp_tool_operation(
    state: &AppState,
    auth: &McpAuthContext,
    service: &mcp_service::McpToolService,
    operation: &operation_descriptor::OperationDescriptor,
    request_id: Option<serde_json::Value>,
    prepared: Option<&mut mcp_service::PreparedProxyCall>,
) -> Result<Option<crate::services::assistant_acknowledgement_service::AutoAllowed>, Response> {
    let target = crate::services::mcp_approval::approval_target_for_tool(
        &state.db,
        &auth.effective_approval_owner_user_id(),
        service,
        auth.org_agent_access.as_deref().and_then(|a| a.shared()),
    )
    .await
    .map_err(|e| {
        tool_result(
            request_id.clone(),
            &format!("Approval check failed: {}", e.public_message()),
            true,
        )
    })?;
    authorize_mcp_operation(
        state,
        auth,
        target,
        operation,
        request_id,
        prepared.filter(|_| auth.chat.is_some() && service.source.is_user_service()),
    )
    .await
}

#[allow(clippy::result_large_err)]
async fn authorize_mcp_operation(
    state: &AppState,
    auth: &McpAuthContext,
    target: crate::services::mcp_approval::McpApprovalTarget,
    operation: &operation_descriptor::OperationDescriptor,
    request_id: Option<serde_json::Value>,
    prepared: Option<&mut mcp_service::PreparedProxyCall>,
) -> Result<Option<crate::services::assistant_acknowledgement_service::AutoAllowed>, Response> {
    // A shell can do anything: SSH stays the owner's. Service calls were
    // checked against the owner's guest access before this point.
    if guest_turn(auth) && operation.protocol == operation_descriptor::Protocol::Ssh {
        return Err(guest_refused(request_id));
    }
    let approval_owner_user_id = auth.effective_approval_owner_user_id();
    let approval_requester_id = auth.approval_requester_id();
    let (approval_outcome, automatic) = box_tool_future(|| {
        crate::services::execution_permission_dispatch::approval(
            auth.execution_permission.as_ref(),
            &state.db,
            &approval_owner_user_id,
            &target.service_owner_user_id,
            &target.service_id,
            target.connection_id.as_deref(),
            operation,
            auth.approval_requester_type(),
            &approval_requester_id,
            auth.auth_method == AuthMethod::Session,
            target.is_auto_connected,
            auth.chat.as_ref(),
            auth.api_key_id.as_deref(),
        )
    })
    .await
    .map_err(|e| {
        tool_result(
            request_id.clone(),
            &format!("Approval check failed: {}", e.public_message()),
            true,
        )
    })?;

    let approval_outcome = crate::services::execution_permission_dispatch::approval_for_catalog(
        auth.execution_permission.as_ref(),
        &target.service_owner_user_id,
        &target.service_id,
        approval_outcome,
    );
    let pending = match approval_outcome {
        // An approval the owner granted for their own requests is theirs: a
        // guest in the same chat shares the chat's key, not the approval.
        approval_service::ApprovalOutcome::Allowed { required: true }
        | approval_service::ApprovalOutcome::NeedsApproval(_)
            if guest_turn(auth) =>
        {
            Box::pin(crate::services::guest_approval_refusal_service::record(
                &state.db,
                auth.chat.as_ref(),
                target.connection_id.as_deref(),
                &target.service_id,
                &target.service_name,
                operation,
                &approval_outcome,
            ))
            .await;
            return Err(guest_service_failure(
                auth,
                GuestServiceFailure::ApprovalRequired,
                guest_refused(request_id),
            ));
        }
        approval_service::ApprovalOutcome::Allowed { .. } => {
            if auth
                .chat
                .as_ref()
                .is_some_and(|chat| chat.channel_guest.is_some())
                && let Some(prepared) = prepared
            {
                prepared.channel_guest_approval = Some(Box::new(
                    crate::services::channel_guest_access::guest_tools::SheetsApproval {
                        actor: approval_owner_user_id,
                        owner: target.service_owner_user_id,
                        catalog: target.service_id,
                        descriptor: operation.clone(),
                        auto_connected: target.is_auto_connected,
                        api_key_id: auth.api_key_id.clone(),
                    },
                ));
            }
            return Ok(automatic);
        }
        approval_service::ApprovalOutcome::Denied => {
            return Err(guest_service_failure(
                auth,
                GuestServiceFailure::ApprovalDenied,
                tool_result(request_id, "Operation denied by approval policy", true),
            ));
        }
        approval_service::ApprovalOutcome::NeedsApproval(pending) => pending,
    };

    if crate::services::assistant_everyday::checks::active() {
        return Err(tool_result(request_id, "Approval required", true));
    }
    if let Some(prepared) = prepared {
        let state = state.clone();
        let auth = auth.clone();
        let operation = operation.clone();
        prepared.defer_service_approval(move |effect, base| {
            Box::pin(async move {
                wait_for_mcp_approval(&state, &auth, &target, &operation, &pending, effect, &base)
                    .await
            })
        });
    } else {
        wait_for_mcp_approval(state, auth, &target, operation, &pending, None, "")
            .await
            .map_err(|message| tool_result(request_id, &message, true))?;
    }
    Ok(None)
}

/// Public MCP result text must never include internal database/crypto details.
fn approval_wait_error(context: &str, error: crate::errors::AppError) -> String {
    format!("{context}{}", error.public_message())
}

async fn wait_for_mcp_approval(
    state: &AppState,
    auth: &McpAuthContext,
    target: &crate::services::mcp_approval::McpApprovalTarget,
    operation: &operation_descriptor::OperationDescriptor,
    pending: &approval_service::PendingApproval,
    effect: Option<crate::services::supervisor_write::Effect>,
    base: &str,
) -> Result<Option<crate::services::supervisor_write::Permit>, String> {
    let notify_user_ids = approval_service::approval_notification_recipients(
        &state.db,
        &auth.effective_approval_owner_user_id(),
        pending,
    )
    .await
    .map_err(|e| approval_wait_error("Approval check failed: ", e))?;
    let timeout_recipient = notify_user_ids
        .first()
        .cloned()
        .ok_or_else(|| "Approval recipient list unexpectedly empty".to_owned())?;
    let timeout_secs = if auth
        .execution_permission
        .as_ref()
        .is_some_and(|c| c.supervisor().is_some())
    {
        notification_service::approval_timeout_secs(&state.db, &timeout_recipient)
            .await
            .map_err(|e| approval_wait_error("Approval timeout lookup failed: ", e))?
    } else {
        notification_service::get_or_create_channel(&state.db, &timeout_recipient)
            .await
            .map_err(|e| approval_wait_error("Approval channel lookup failed: ", e))?
            .approval_timeout_secs
    };
    let mut request_operation = approval_service::ApprovalRequestOperation::from_descriptor(
        operation,
        pending.resolution.grant_scope.clone(),
    );
    request_operation.fresh_decision = pending.resolution.fresh_decision;
    request_operation.caller_api_key_id = auth.api_key_id.clone();
    request_operation.org_policy = pending.resolution.policy_stamp();
    request_operation.assistant_group = crate::services::org_group_service::approval_binding(
        &state.db,
        auth.assistant_group_id.as_deref(),
        &auth.user_id.to_string(),
        auth.api_key_id.as_deref(),
    )
    .await
    .map_err(|_| "Group approval is unavailable".to_owned())?;
    let waiter = approval_service::ConnectedWait::for_service(
        &state.db,
        &pending.resolution.mode,
        &mut request_operation,
        operation,
        auth.chat.as_ref(),
        timeout_secs,
    )
    .await
    .map_err(|e| approval_wait_error("Approval check failed: ", e))?;
    let supervisor = if pending.resolution.from_org_policy {
        None
    } else {
        crate::services::supervisor_write::prepare(
            &state.db,
            auth.chat.as_ref(),
            target.connection_id.as_deref(),
            &pending.primary_owner_user_id,
            &pending.resolution.mode,
            effect,
            base,
            &target.service_id,
        )
        .await
        .map_err(|_| "The exact owner-chat write review is unavailable".to_owned())?
    };
    if auth
        .execution_permission
        .as_ref()
        .is_some_and(|c| c.supervisor().is_some())
        && supervisor.is_none()
    {
        return Err("The required original-chat write review is unavailable".into());
    }
    if let Some(review) = &supervisor {
        request_operation.bind_supervisor_review(review.binding.clone(), timeout_secs);
    }
    let mut approval_request = approval_service::create_approval_request(
        &state.db,
        &state.config,
        &state.http_client,
        state.fcm_auth.as_deref(),
        state.apns_auth.as_deref(),
        &pending.primary_owner_user_id,
        &target.service_id,
        &target.service_name,
        &target.service_slug,
        &pending.requester_type,
        &pending.requester_id,
        auth.api_key_name.as_deref(),
        request_operation,
        pending.resolution.mode.clone(),
        timeout_secs,
        notify_user_ids,
        pending.resolution.from_org_policy,
    )
    .await
    .map_err(|_| {
        serde_json::json!({"error":"approval_creation_failed","code":"approval_creation_failed","status":"unavailable","message":"The approval request could not be created or verified. No waiting card is confirmed; check Approvals before retrying.","review_url":crate::services::assistant_links::AssistantPage::Approvals.url(&state.config.frontend_url)}).to_string()
    })?;

    if let Some(review) = &supervisor
        && !crate::handlers::nyxbot::deliver_supervisor_review(state, &approval_request, review)
            .await
            .map_err(|_| {
                "The complete owner-chat write review was not delivered; no write is authorized"
                    .to_owned()
            })?
    {
        approval_request = approval_service::fallback_supervisor_review(state, &approval_request)
            .await
            .map_err(|_| "Review the pending request in Approvals".to_owned())?;
    }
    if let Some(chat) = auth.chat.as_ref() {
        crate::services::assistant_activity_decision::approval(
            &state.db,
            chat,
            &approval_request.id,
            false,
        )
        .await
        .map_err(|_| ACTIVITY_RECORDING_RETRY.to_owned())?;
    }
    let req_id = approval_request.id.clone();
    waiter
        .wait(
            &approval_request,
            &auth.connection_cancellation,
            timeout_secs,
        )
        .await
        .map_err(|error| {
            program::connected_stop(&error);
            let outcome =
                approval_service::wait_failure_result(error, &req_id, &state.config.frontend_url);
            outcome.to_string()
        })?;
    approval_service::recheck_after_decision(
        &state.db,
        &auth.effective_approval_owner_user_id(),
        &target.service_owner_user_id,
        &target.service_id,
        operation,
        target.is_auto_connected,
        auth.api_key_id.as_deref(),
        &approval_request.approval_mode,
    )
    .await
    .map_err(|error| approval_wait_error("", error))?;

    if let Some(chat) = auth.chat.as_ref() {
        crate::services::assistant_activity_decision::approval(
            &state.db,
            chat,
            &approval_request.id,
            true,
        )
        .await
        .map_err(|_| ACTIVITY_RECORDING_RETRY.to_owned())?;
        crate::services::assistant_invocation_service::revalidate_after_approval(&state.db, chat)
            .await
            .map_err(|_| "The originating invocation turn was stopped or replaced".to_owned())?;
    }
    Ok(crate::services::supervisor_write::Permit::from_request(
        &approval_request,
    ))
}

// ---------------------------------------------------------------------------
// Meta-tool dispatch helpers
// ---------------------------------------------------------------------------

/// Tells the assistant what each `chat_access` value means so it calls gated
/// tools instead of telling the user it lacks permission.
const CHAT_ACCESS_HINT: &str = "chat_access meanings: granted = scope allows a call; NyxID may still ask the owner to confirm a specific call (for example an organization connection). \
    acknowledgement_required (subagents only) = call the tool now; NyxID asks your \
    orchestrator for permission and tells you to end your turn; you are resumed with \
    the decision. source meanings: user_service = a personal or organization connection; \
    owner_kind identifies whether a user_service row is personal or organization-owned; \
    platform = NyxID's shared platform credential, not the user's account. To connect \
    the user's own account, use nyx__discover_services then nyx__connect_service and \
    give the user the link.";

fn chat_access(auth: &McpAuthContext, service: &mcp_service::McpToolService) -> &'static str {
    let granted = if auth
        .chat
        .as_ref()
        .is_some_and(|chat| chat.is_orchestrator())
    {
        true
    } else if matches!(service.source, mcp_service::McpToolSource::Platform { .. }) {
        auth.allowed_platform_service_ids
            .contains(&service.service_id)
    } else if matches!(service.source, mcp_service::McpToolSource::Internal) {
        auth.account_acknowledged
    } else {
        auth.allowed_service_ids.contains(&service.service_id)
    };
    if granted {
        "granted"
    } else {
        "acknowledgement_required"
    }
}

fn annotate_shared_connection(
    auth: &McpAuthContext,
    service: &mcp_service::McpToolService,
    value: &mut serde_json::Value,
) {
    if let Some(metadata) = auth
        .org_agent_access
        .as_ref()
        .and_then(|a| a.shared())
        .and_then(|access| access.discovery_metadata(&service.service_id))
    {
        value["shared_connection"] = metadata;
        value["owner_kind"] = "personal".into();
    }
}

fn chat_access_hint(auth: &McpAuthContext) -> &'static str {
    if guest_turn(auth) {
        "chat_access meanings: granted = the guest has service access within the specialist's live guest limits. Each call must also pass the effective approval policy. Use the arguments the tool requires. NyxID will refuse actions that require owner approval. Report the tool's actual outcome."
    } else if auth
        .org_agent_access
        .as_ref()
        .is_some_and(|a| a.shared().is_some())
    {
        "Shared connections have exact identities. owner_shared uses only the owner's explicitly shared access. actor_personal requires the person's connection consent; call to present their private card and await their decision. Ordinary action confirmations also apply. Never retry against a different account after a refusal, Skip or unavailable credential."
    } else {
        CHAT_ACCESS_HINT
    }
}

async fn chat_service_gate(
    state: &AppState,
    auth: &McpAuthContext,
    service: &mcp_service::McpToolService,
    request_id: Option<serde_json::Value>,
) -> Option<Response> {
    let chat = auth.chat.as_ref()?;
    let result = crate::services::assistant_acknowledgement_service::service_gate(
        &state.db,
        chat,
        &service.service_id,
        &service.service_slug,
        &service.service_name,
        matches!(service.source, mcp_service::McpToolSource::Platform { .. }),
    )
    .await;
    match result {
        Ok(None) => None,
        Ok(Some((value, request))) => {
            if let Some(request) = request {
                super::assistant_team::permission_requested(state, chat, &request).await;
            }
            let value = crate::services::assistant_access_policy::with_frontend(
                value,
                &state.config.frontend_url,
            );
            Some(tool_result(request_id, &value.to_string(), true))
        }
        Err(error) => {
            let result = crate::services::assistant_account_tools::error_result_for(
                error,
                Some(chat),
                &state.config.frontend_url,
            );
            Some(tool_result(request_id, &result.value.to_string(), true))
        }
    }
}

fn guest_refused(request_id: Option<serde_json::Value>) -> Response {
    tool_result(
        request_id,
        &crate::services::assistant_acknowledgement_service::guest_refusal().to_string(),
        true,
    )
}

fn guest_refused_for_tool(name: &str, request_id: Option<serde_json::Value>) -> Response {
    native_team_tool_result(
        request_id,
        name,
        &crate::services::assistant_acknowledgement_service::guest_refusal(),
        true,
    )
}

/// Refuse a tool a guest turn may not call. NyxBot holds every service of
/// the owner, so its guest turns call no tools at all; a specialist's guest
/// turns may discover and read within its grants.
fn guest_tool_refusal(
    auth: &McpAuthContext,
    tool_name: &str,
    request_id: Option<serde_json::Value>,
) -> Option<Response> {
    let chat = auth.chat.as_ref().filter(|chat| chat.guest)?;
    if chat.is_orchestrator() {
        return Some(native_team_tool_result(
            request_id,
            tool_name,
            &crate::services::assistant_acknowledgement_service::orchestrator_guest_refusal(),
            true,
        ));
    }
    (!guest_tool_allowed(tool_name)).then(|| guest_refused_for_tool(tool_name, request_id))
}

/// Refuse a guest's service call beyond what the owner lets guests do with
/// that service on this specialist (`AssistantAgent::guest_access`): `read`
/// runs only reads (GET, HEAD, OPTIONS, or a POST its stored catalog contract
/// marks read-only), `use` (the default) reads, creates and acts but never
/// changes or removes what exists (PUT, PATCH and DELETE by default, a POST
/// or PUT as NyxID's `x-nyxid-changes-existing` says). A compiled append-only
/// POST attestation may permit use despite `x-aevatar-tool.destructive`;
/// its query conditions still apply. `all` permits everything the specialist
/// may do. Guest-only selections intersect every level, including `all`.
/// A guest call never carries a method override. The agent's key already
/// holds only its granted services, and operations behind the owner's
/// approval are refused later (`authorize_mcp_operation`) at every level.
async fn guest_service_refusal(
    state: &AppState,
    auth: &McpAuthContext,
    service: &mcp_service::McpToolService,
    endpoint: &mcp_service::McpToolEndpoint,
    prepared: &mcp_service::PreparedProxyCall,
    request_id: Option<serde_json::Value>,
) -> Option<Response> {
    use crate::models::assistant_agent::GuestAccess;
    if let Some(turn) = auth
        .chat
        .as_ref()
        .and_then(|chat| chat.channel_guest.as_ref())
        && let Err(error) =
            Box::pin(prepared.authorize_guest_data(&state.db, turn, service, endpoint)).await
    {
        return Some(tool_result(
            request_id,
            &serde_json::json!({
                "error": error.error_key(), "error_code": error.error_code()
            })
            .to_string(),
            true,
        ));
    }
    if let Some(shared) = auth
        .chat
        .as_ref()
        .and_then(|c| c.org_agent_access.as_ref())
        .and_then(|a| a.shared())
    {
        let service_id = match &service.source {
            mcp_service::McpToolSource::UserManaged {
                user_service_id, ..
            } => user_service_id.as_str(),
            _ => &service.service_id,
        };
        if let Some(connection) = shared.connections().get(service_id) {
            if connection.user_id == shared.owner() {
                let effects = prepared.effects();
                if prepared.carries_method_override()
                    || !crate::services::shared_agent_service::permits(
                        shared.level(service_id),
                        effects,
                    )
                {
                    return Some(tool_result(
                        request_id,
                        "The owner's shared access does not permit this operation",
                        true,
                    ));
                }
            }
        } else {
            return Some(tool_result(
                request_id,
                "Shared connection unavailable",
                true,
            ));
        }
        return None;
    }
    let chat = auth.chat.as_ref().filter(|chat| chat.guest)?;
    let Ok(agent) =
        crate::services::assistant_team_service::agent(&state.db, &chat.user_id, &chat.agent_id)
            .await
    else {
        return Some(guest_refused(request_id));
    };
    if let Err(error) =
        prepared.authorize_agent_operations(&agent.guest_operation_scopes, service, endpoint)
    {
        let response = guest_refused(request_id);
        return Some(
            if matches!(error, crate::errors::AppError::ApiKeyScopeForbidden(_)) {
                guest_service_failure(auth, GuestServiceFailure::GuestOperationDenied, response)
            } else {
                response
            },
        );
    }
    let access = crate::services::agent_operation_scope_service::guest_level(
        &agent,
        &service.service_id,
        crate::services::agent_operation_scope_service::mcp_catalog_id(service),
    );
    // A method override may be honoured in place of the method the call is
    // sent with, and approvals see only the latter: guests never send one.
    if prepared.carries_method_override() {
        return Some(guest_service_failure(
            auth,
            GuestServiceFailure::GuestOperationDenied,
            tool_result(
                request_id,
                &crate::services::assistant_acknowledgement_service::guest_method_override_refusal(
                    &service.service_slug,
                )
                .to_string(),
                true,
            ),
        ));
    }
    let mut effects = prepared.effects();
    if service.is_generic_proxy
        && (crate::services::agent_operation_scope_service::mcp_catalog_id(service).is_some()
            || matches!(&service.source, mcp_service::McpToolSource::Platform { .. }))
    {
        let Ok(path) = prepared.canonical_path() else {
            return Some(guest_refused(request_id));
        };
        let Ok(concrete) = Box::pin(
            crate::services::agent_operation_scope_service::unscoped_guest_effects(
                &state.db,
                &service.service_id,
                crate::services::agent_operation_scope_service::mcp_catalog_id(service),
                prepared.method(),
                Some(&path),
                prepared.query(),
            ),
        )
        .await
        else {
            return Some(guest_refused(request_id));
        };
        effects = crate::services::agent_operation_scope_service::intersect_effects(
            Some(effects),
            concrete,
        );
    }
    let reads = effects.reads;
    let uses = effects.uses;
    let allowed = match access {
        GuestAccess::All => true,
        GuestAccess::Use => uses,
        GuestAccess::Read => reads && uses,
    };
    (!allowed).then(|| {
        guest_service_failure(
            auth,
            GuestServiceFailure::GuestOperationDenied,
            tool_result(
                request_id,
                &crate::services::assistant_acknowledgement_service::guest_service_refusal(
                    &service.service_slug,
                    access,
                )
                .to_string(),
                true,
            ),
        )
    })
}

// Action-card identifiers are NyxID control metadata, never downstream body
// fields. Preserve them in the digest/gate arguments, remove them for execution.
fn webhook_execution_arguments(
    auth: &McpAuthContext,
    args: &serde_json::Value,
) -> serde_json::Value {
    let mut result = args.clone();
    if auth.chat.is_some()
        && let Some(object) = result.as_object_mut()
    {
        object.remove("acknowledgement_id");
    }
    result
}

fn webhook_tool_schema(auth: &McpAuthContext, schema: &serde_json::Value) -> serde_json::Value {
    let mut schema = schema.clone();
    // Any owner chat may be asked for an action card (access mode or webhook
    // policy); guests never confirm cards.
    if auth.chat.as_ref().is_some_and(|chat| !chat.guest)
        && let Some(properties) = schema["properties"].as_object_mut()
        && !properties.contains_key("acknowledgement_id")
    {
        properties.insert("acknowledgement_id".into(), serde_json::json!({
            "type": "string",
            "description": "Owner-approved action card ID. Retry the exact approved call with this ID once.",
        }));
    }
    schema
}

/// The owner-facing description of a meta tool call for its action card.
/// Identifiers only; prompts, commands and credentials never enter a card.
fn meta_action_summary(tool: &str, args: &serde_json::Value) -> String {
    let what = match tool {
        "nyx__ssh_exec" => "Run a command over SSH",
        "nyx__connect_service" => "Connect a service",
        _ => "Run a NyxID tool",
    };
    let target = ["service_id", "service", "pool"]
        .iter()
        .find_map(|field| args[*field].as_str())
        .map(crate::services::assistant_nyxagent::identifier);
    match target {
        Some(target) => format!("{what} ({target})"),
        None => what.to_owned(),
    }
}

/// Apply the owner's access mode and any webhook automation policy to one
/// service operation, classified by its catalog/HTTP effects. (Named for the
/// webhook policy it first enforced; it now carries both.)
#[allow(clippy::too_many_arguments, clippy::result_large_err)]
async fn webhook_service_gate(
    state: &AppState,
    auth: &McpAuthContext,
    service: &mcp_service::McpToolService,
    endpoint: &mcp_service::McpToolEndpoint,
    prepared: &mcp_service::PreparedProxyCall,
    tool: &str,
    args: &serde_json::Value,
    request_id: Option<serde_json::Value>,
) -> Result<
    Option<(
        crate::services::assistant_acknowledgement_service::AutoAllowed,
        String,
    )>,
    Response,
> {
    use crate::services::assistant_acknowledgement_service as acks;
    // Guest calls are limited by the owner's per-service guest access instead.
    let Some(chat) = auth.chat.as_ref().filter(|chat| !chat.guest) else {
        return Ok(None);
    };
    let workspace = chat
        .org_agent_access
        .as_ref()
        .is_some_and(|a| a.workspace().is_some());
    if service.source.is_user_service() && !workspace {
        return Ok(None);
    }
    let facts = prepared.action_facts();
    if workspace
        && facts.class == acks::OwnerActionClass::Read
        && crate::services::assistant_nyxagent::workspace_no_change(&state.db, chat)
            .await
            .is_err()
    {
        return Err(tool_result(
            request_id,
            &acks::unavailable().to_string(),
            true,
        ));
    }
    if service.source.is_user_service() {
        return Ok(None);
    }
    use crate::services::assistant_card_text as display;
    let presentation = display::service_action(
        service,
        endpoint,
        prepared.card_path(),
        Some(&service.service_slug),
    );
    let summary = if let Some(review) = prepared.confirmation_summary(endpoint, args) {
        format!(
            "{} {review} on {}",
            prepared.method(),
            display::label(&service.service_name)
        )
    } else if chat.guild.is_some() {
        display::summary(&presentation)
    } else {
        format!(
            "{} {} on {}",
            prepared.method(),
            display::operation(&endpoint.name),
            display::label(&service.service_name)
        )
    };
    let materialized_args = prepared.attachment_confirmation_arguments(endpoint, args);
    let args = materialized_args.as_ref().unwrap_or(args);
    let result = async {
        let gate =
            acks::confirmation_needed(&state.db, chat, facts, prepared.attachment_policy_floor())
                .await?;
        if let Some(need) = gate.ask()
            && let Some(refusal) =
                acks::confirm_presented(&state.db, chat, tool, args, &need, &summary, &presentation)
                    .await?
        {
            return Ok::<_, crate::errors::AppError>(Err(tool_result(
                request_id.clone(),
                &crate::services::assistant_access_policy::with_frontend(
                    refusal,
                    &state.config.frontend_url,
                )
                .to_string(),
                true,
            )));
        }
        Ok(Ok(gate.auto_allowed().map(|auto| (auto, summary))))
    };
    match Box::pin(result).await {
        Ok(result) => result,
        Err(_) => Err(tool_result(
            request_id,
            &acks::unavailable().to_string(),
            true,
        )),
    }
}

/// A channel chat member who is not the owner asked for this turn.
fn guest_turn(auth: &McpAuthContext) -> bool {
    auth.chat.as_ref().is_some_and(|chat| chat.guest)
}

/// Guest turns may discover tools and use services (each call is checked by
/// `guest_service_refusal` and `authorize_mcp_tool_operation`). Account,
/// team, memory, connection, SSH and Oracle tools act for the owner and are
/// refused.
fn guest_tool_allowed(tool_name: &str) -> bool {
    if tool_name == crate::services::assistant_tool_result_service::TOOL_NAME {
        return true;
    }
    if tool_name.starts_with("nyxid__") {
        return false;
    }
    !tool_name.starts_with("nyx__")
        || matches!(
            tool_name,
            "nyx__search_tools"
                | "nyx__discover_services"
                | "nyx__list_connected_services"
                | "nyx__call_tool"
                | "nyx__resource_get"
        )
}

fn permission_admission_failure(
    state: &AppState,
    id: Option<serde_json::Value>,
    error: crate::errors::AppError,
) -> Response {
    if let crate::errors::AppError::ApprovalFailed {
        request_id, reason, ..
    } = error
    {
        let result = approval_service::wait_failure_result(
            crate::errors::AppError::Forbidden(reason),
            &request_id,
            &state.config.frontend_url,
        );
        tool_result(id, &result.to_string(), true)
    } else {
        tool_result(id, &error.public_message(), true)
    }
}

fn permission_dispatch_auth(auth: &McpAuthContext) -> crate::errors::AppResult<auth::AuthUser> {
    build_permission_dispatch_auth(auth, None)
}

fn diagnostic_dispatch_auth(auth: &McpAuthContext) -> crate::errors::AppResult<auth::AuthUser> {
    build_permission_dispatch_auth(auth, auth.api_key_credential_id.clone())
}

fn build_permission_dispatch_auth(
    auth: &McpAuthContext,
    api_key_credential_id: Option<String>,
) -> crate::errors::AppResult<auth::AuthUser> {
    let user_id = uuid::Uuid::parse_str(&auth.user_id)
        .map_err(|_| crate::errors::AppError::Unauthorized("Invalid caller".into()))?;
    Ok(auth::AuthUser {
        execution_enrolled: false,
        execution_permission: auth.execution_permission.clone(),
        mfa_assured: false,
        mfa_enabled: None,
        org_agent_access: auth.org_agent_access.clone(),
        assistant_group_id: auth.assistant_group_id.clone(),
        assistant_agent_owner_id: auth.assistant_agent_owner_id.clone(),
        assistant_operation_scopes: auth.assistant_operation_scopes.clone(),
        user_id,
        session_id: None,
        scope: auth.scope.clone(),
        acting_client_id: auth.acting_client_id.clone(),
        oauth_client_id: auth.oauth_client_id.clone(),
        token_jti: None,
        oauth_lineage: auth.oauth_lineage.clone(),
        approval_owner_user_id: auth.approval_owner_user_id.clone(),
        auth_method: auth.auth_method.clone(),
        allow_all_services: auth.allow_all_services,
        allow_all_nodes: auth.allow_all_nodes,
        allowed_service_ids: auth.allowed_service_ids.clone(),
        resource_uris: auth.resource_uris.clone(),
        assistant_turn_fence: auth.chat.as_ref().map(|chat| Box::new(chat.turn_fence())),
        assistant_chat: auth.chat.clone().map(std::sync::Arc::new),
        allowed_node_ids: auth.allowed_node_ids.clone(),
        api_key_id: auth.api_key_id.clone(),
        api_key_name: auth.api_key_name.clone(),
        // Existing execution-permission proposals were authored without a
        // child credential identity. Keep the generic dispatch context
        // compatible with those rows; diagnostics opt into the exact child
        // binding through `diagnostic_dispatch_auth`.
        api_key_credential_id,
        api_key_purpose: Default::default(),
        rate_limit_per_second: auth.rate_limit_per_second,
        rate_limit_burst: auth.rate_limit_burst,
        ip_address: auth.ip_address.clone(),
        user_agent: auth.user_agent.clone(),
    })
}

fn native_team_tool_result(
    request_id: Option<serde_json::Value>,
    name: &str,
    value: &serde_json::Value,
    is_error: bool,
) -> Response {
    // An older catalog or an outstanding confirmation can still name this tool.
    if is_error
        && name == "nyxid__guild_ask_coordinator"
        && value["error"] == "workspace_read_required"
    {
        return tool_result(
            request_id,
            "Use the workspace contacts to ask the agent that gave you this work.",
            true,
        );
    }
    if is_error
        && matches!(
            name,
            "nyxid__set_agent_operations" | "nyxid__request_agent_operations"
        )
    {
        use crate::errors::operation_scope::ScopeReason;
        let mut refusal = value.clone();
        let reason = serde_json::from_value::<ScopeReason>(refusal["details"]["reason"].clone())
            .unwrap_or_else(|_| ScopeReason::for_refusal(&refusal));
        if refusal["error"] == "conflict" {
            refusal["instructions"] = serde_json::json!(
                "Read get_agent_operations again without a cursor. Review the current selection and revision before submitting a new change."
            );
        }
        if !refusal["message"].is_string() {
            refusal["message"] = refusal
                .get("instructions")
                .cloned()
                .unwrap_or_else(|| reason.to_string().into());
        }
        // Card outcomes carry their own state, review instructions and retry arguments.
        if refusal["acknowledgement_id"].is_string() {
            return tool_trace::native_result(request_id, &refusal, true);
        }
        refusal["details"]["reason"] = serde_json::json!(reason);
        let mut response = tool_result(request_id, &refusal.to_string(), true);
        response
            .extensions_mut()
            .insert(crate::models::assistant_conversation::ToolFailure {
                kind: "tool_error".into(),
                reason: refusal["details"]["reason"].as_str().map(str::to_owned),
                status: None,
            });
        return response;
    }
    let mut response = tool_trace::native_result(request_id, value, is_error);
    if name == "nyxid__remember" && value["details"]["failed_activity_id"].is_string() {
        // The reference identifies this activity, so identical rejections
        // still count as the same result for continuation progress.
        let mut stable = value.clone();
        stable["details"]
            .as_object_mut()
            .unwrap()
            .remove("failed_activity_id");
        response
            .extensions_mut()
            .insert(result_digest(&serde_json::json!({
                "content": [{"type":"text","text":stable.to_string()}],
                "isError": is_error,
            })));
    }
    if name == "nyxid__draft_agent_skill" && is_error && value["error"] == "conflict" {
        use crate::services::assistant_agent_learning_review::PublicationFailureCode;
        let details = &value["details"];
        let code = match details["reason"].as_str() {
            Some("publication_ambiguous") => Some(PublicationFailureCode::PublishUncertain),
            Some(reason) => PublicationFailureCode::parse(reason),
            None => None,
        };
        let status = details["upstream_status"]
            .as_u64()
            .and_then(|n| u16::try_from(n).ok());
        let failure = code.and_then(|code| code.save_failure(status)).or_else(|| {
            crate::errors::skill_publication::SkillPublicationFailure::registry_unavailable(
                details["reason"].as_str()?,
                status,
            )
        });
        if let Some(failure) = failure {
            response.extensions_mut().insert(failure.activity());
        }
    }
    // Only a trusted native remember diagnostic may enrich persisted memory activity.
    // Never interpret arbitrary downstream result text as safe UI metadata.
    if name == "nyxid__remember"
        && is_error
        && let Ok(reason) = serde_json::from_value::<crate::errors::memory_write::MemoryWriteReason>(
            value["details"]["reason"].clone(),
        )
    {
        response
            .extensions_mut()
            .insert(crate::models::assistant_conversation::ToolFailure {
                kind: "tool_error".into(),
                status: None,
                reason: serde_json::to_value(reason)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned)),
            });
    }
    response
}

fn handle_guest_skill<'a>(
    state: &'a AppState,
    chat: &'a crate::services::assistant_acknowledgement_service::ChatAuthority,
    args: &'a serde_json::Value,
    id: Option<serde_json::Value>,
) -> futures::future::BoxFuture<'a, Response> {
    use super::agent_skills::{GUEST_TOOL_NAME, guest_tool};
    Box::pin(async move {
        match guest_tool(state, chat, args).await {
            Ok(value) => native_team_tool_result(id, GUEST_TOOL_NAME, &value, false),
            Err(error) => {
                let result = crate::services::assistant_account_tools::error_result_for(
                    error,
                    Some(chat),
                    &state.config.frontend_url,
                );
                native_team_tool_result(id, GUEST_TOOL_NAME, &result.value, true)
            }
        }
    })
}

mod everyday;
async fn handle_account_tool(
    state: &AppState,
    auth: &McpAuthContext,
    name: &str,
    args: &serde_json::Value,
    request_id: Option<serde_json::Value>,
    permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> Response {
    if guest_turn(auth) {
        return guest_refused_for_tool(name, request_id);
    }
    let Ok(user_id) = uuid::Uuid::parse_str(&auth.user_id) else {
        return native_team_tool_result(
            request_id,
            name,
            &serde_json::json!({"error":"unauthorized"}),
            true,
        );
    };
    let user = auth::AuthUser {
        execution_enrolled: false,
        execution_permission: None,
        mfa_assured: false,
        mfa_enabled: None,
        org_agent_access: auth.org_agent_access.clone(),
        assistant_group_id: auth.assistant_group_id.clone(),
        assistant_agent_owner_id: auth.assistant_agent_owner_id.clone(),
        assistant_operation_scopes: auth.assistant_operation_scopes.clone(),
        user_id,
        session_id: None,
        scope: String::new(),
        acting_client_id: auth.acting_client_id.clone(),
        oauth_client_id: None,
        token_jti: None,
        oauth_lineage: auth.oauth_lineage.clone(),
        approval_owner_user_id: auth.approval_owner_user_id.clone(),
        auth_method: auth.auth_method.clone(),
        allow_all_services: auth.allow_all_services,
        allow_all_nodes: auth.allow_all_nodes,
        allowed_service_ids: auth.allowed_service_ids.clone(),
        resource_uris: None,
        assistant_turn_fence: auth.chat.as_ref().map(|chat| Box::new(chat.turn_fence())),
        assistant_chat: auth.chat.clone().map(std::sync::Arc::new),
        allowed_node_ids: auth.allowed_node_ids.clone(),
        api_key_id: auth.api_key_id.clone(),
        api_key_name: auth.api_key_name.clone(),
        api_key_credential_id: None,
        api_key_purpose: Default::default(),
        rate_limit_per_second: auth.rate_limit_per_second,
        rate_limit_burst: auth.rate_limit_burst,
        ip_address: auth.ip_address.clone(),
        user_agent: auth.user_agent.clone(),
    };
    let tools = crate::services::assistant_account_tools::AccountTools {
        db: &state.db,
        keys: &state.encryption_keys,
        http: &state.http_client,
        config: &state.config,
        jwt_keys: &state.jwt_keys,
        token_exchange_cache: &state.token_exchange_cache,
        node_dispatch: &state.node_dispatch,
    };
    if let Err(error) =
        crate::services::service_history::context::authenticated(&state.db, &user).await
    {
        let project_error = if name == "nyxid__remember" {
            crate::services::assistant_account_tools::memory_error_result_for
        } else {
            crate::services::assistant_account_tools::error_result_for
        };
        let result = project_error(error, auth.chat.as_ref(), &state.config.frontend_url);
        return native_team_tool_result(request_id, name, &result.value, true);
    }
    if let Some(class) = name
        .strip_prefix("nyxid__")
        .and_then(crate::services::assistant_everyday::class)
    {
        let result = Box::pin(everyday::execute(
            state, auth, &user, name, args, class, permit,
        ))
        .await
        .unwrap_or_else(|error| {
            crate::services::assistant_account_tools::error_result_for(
                error,
                auth.chat.as_ref(),
                &state.config.frontend_url,
            )
        });
        return tool_trace::native_result(request_id, &result.value, result.is_error);
    }
    if crate::services::assistant_team_tools::is_team_tool(name) {
        let Some(chat) = auth.chat.as_ref() else {
            return native_team_tool_result(
                request_id,
                name,
                &serde_json::json!({"error":"conversation_key_required"}),
                true,
            );
        };
        let (value, is_error) =
            Box::pin(super::assistant_team::execute_tool(state, chat, name, args)).await;
        if name == "nyxid__list_schedules" && !is_error {
            let content = vec![serde_json::json!({"type":"text","text":value.to_string()})];
            let (content, digest) =
                box_tool_future(|| retained_results::project(state, auth, content, false)).await;
            let mut response = content_result(request_id, content, false);
            if let Some(digest) = digest {
                response.extensions_mut().insert(digest);
            }
            return response;
        }
        return native_team_tool_result(request_id, name, &value, is_error);
    }
    let mut result = tools.execute(&user, name, args).await;
    if name == "nyxid__list_my_services"
        && args["for_key"] != true
        && !result.is_error
        && chat_ssh::available(auth)
    {
        Box::pin(chat_ssh::annotate(state, auth, &mut result.value)).await;
    }
    if let (Some(chat), Some(request)) = (auth.chat.as_ref(), result.permission_request.as_ref()) {
        super::assistant_team::permission_requested(state, chat, request).await;
    }
    tool_trace::native_result(request_id, &result.value, result.is_error)
}

async fn handle_archive_zoho(
    state: &AppState,
    auth: &McpAuthContext,
    args: &serde_json::Value,
    id: Option<serde_json::Value>,
) -> Response {
    use crate::services::zoho_lark_transfer::chat;
    let outcome = async {
        let user = build_permission_dispatch_auth(auth, auth.api_key_credential_id.clone())?;
        Box::pin(chat::execute(state, &user, args)).await
    }
    .await;
    match outcome {
        Ok(chat::ResultBody::Card(card)) => tool_result(id, &card.to_string(), true),
        Ok(chat::ResultBody::Receipt(receipt)) => {
            tool_result(id, &serde_json::json!(receipt).to_string(), false)
        }
        Err(error) => tool_result(
            id,
            &serde_json::json!({"error":error.error_key(),"message":error.response_body().message})
                .to_string(),
            true,
        ),
    }
}

async fn handle_artifact_delivery(
    state: &AppState,
    auth: &McpAuthContext,
    args: &serde_json::Value,
    id: Option<serde_json::Value>,
) -> Response {
    use crate::services::assistant_acknowledgement_service as acks;
    let Some(chat) = auth.chat.as_ref().filter(|chat| !chat.guest) else {
        return tool_result(
            id,
            "Artifact recovery requires an owner Web chat turn",
            true,
        );
    };
    if !args.as_object().is_some_and(|args| args.is_empty()) {
        return tool_result(id, "Artifact recovery accepts no arguments", true);
    }
    if let Err(error) =
        crate::services::generated_artifacts::preflight_for_chat(&state.db, chat, args).await
    {
        return app_error_to_rpc(id, &error);
    }
    crate::services::generated_artifacts::audit_recovery_request(
        &state.db,
        &audit_service::AuditActor {
            user_id: auth.user_id.clone(),
            ip_address: auth.ip_address.clone(),
            user_agent: auth.user_agent.clone(),
            api_key_id: auth.api_key_id.clone(),
            api_key_name: auth.api_key_name.clone(),
        },
        false,
    )
    .await;
    // Both direct and wrapped calls use the same owner acknowledgement gate.
    let facts = acks::ActionFacts::of(acks::OwnerActionClass::Change);
    let summary = "Recover the saved cloud attachments on the preceding reply";
    let confirmation_args =
        match crate::services::generated_artifacts::recovery_confirmation_arguments(&state.db, chat)
            .await
        {
            Ok(args) => args,
            Err(_) => {
                return tool_result(
                    id,
                    "Artifact recovery requires an owner Web user turn",
                    true,
                );
            }
        };
    let auto = match acks::confirmation_needed(&state.db, chat, facts, false).await {
        Ok(acks::Gate::Ask(need)) => {
            match acks::confirm_action(
                &state.db,
                chat,
                "nyx__artifact_delivery",
                &confirmation_args,
                &need,
                summary,
            )
            .await
            {
                Ok(Some(refusal)) => return tool_trace::native_result(id, &refusal, true),
                Ok(None) => None,
                Err(_) => return tool_result(id, "Confirmation could not be checked", true),
            }
        }
        Ok(acks::Gate::AutoAllowed(auto)) => Some(auto),
        Ok(acks::Gate::Proceed) => None,
        Err(_) => return tool_result(id, "Confirmation could not be checked", true),
    };
    match crate::services::generated_artifacts::recover_for_chat(
        &state.db,
        &state.encryption_keys,
        chat,
        args,
    )
    .await
    {
        Ok(()) => {
            if let Some(auto) = auto {
                acks::record_auto_allowed(
                    &state.db,
                    chat,
                    "nyx__artifact_delivery",
                    args,
                    &auto,
                    summary,
                )
                .await;
            }
            tool_result(
                id,
                "The saved cloud result is materialized on the preceding reply. Use its private attachment card; no new execution was submitted.",
                false,
            )
        }
        Err(error) => tool_result(
            id,
            &crate::services::assistant_account_tools::error_result(error)
                .value
                .to_string(),
            true,
        ),
    }
}

async fn handle_attachment_list(
    state: &AppState,
    auth: &McpAuthContext,
    args: &serde_json::Value,
    id: Option<serde_json::Value>,
) -> Response {
    let Some(chat) = auth.chat.as_ref() else {
        return tool_result(id, "Uploads require an assistant chat key", true);
    };
    match crate::services::assistant_upload_service::list_for_chat(
        &state.db,
        chat,
        args["cursor"].as_str(),
        args["limit"].as_u64().unwrap_or(50) as usize,
    )
    .await
    {
        Ok(value) => tool_result(id, &value.to_string(), false),
        Err(error) => tool_result(
            id,
            &crate::services::assistant_account_tools::error_result(error)
                .value
                .to_string(),
            true,
        ),
    }
}

async fn handle_conversation_history(
    state: &AppState,
    auth: &McpAuthContext,
    args: &serde_json::Value,
    id: Option<serde_json::Value>,
) -> Response {
    let Some(chat) = auth.chat.as_ref().filter(|chat| !chat.guest) else {
        return tool_result(id, "Conversation history requires an owner chat key", true);
    };
    let offset = args["offset"].as_u64().unwrap_or(0) as usize;
    let history = if offset == 0 {
        crate::services::assistant_nyxagent::conversation_history(
            &state.db,
            chat,
            args["before_seq"].as_i64(),
            args["limit"].as_u64().unwrap_or(20) as usize,
        )
        .await
    } else {
        crate::services::assistant_nyxagent::conversation_history_page(
            &state.db,
            chat,
            args["before_seq"].as_i64(),
            offset,
            args["limit"].as_u64().unwrap_or(20) as usize,
        )
        .await
    };
    match history {
        Ok(value) => tool_result(id, &value.to_string(), false),
        Err(error) => tool_result(
            id,
            &crate::services::assistant_account_tools::error_result(error)
                .value
                .to_string(),
            true,
        ),
    }
}

async fn handle_attachment_read(
    state: &AppState,
    auth: &McpAuthContext,
    arguments: &serde_json::Value,
    id: Option<serde_json::Value>,
) -> Response {
    let Some(chat) = auth.chat.as_ref().filter(|c| !c.guest) else {
        return tool_result(
            id,
            "Uploads require this thread's key on an owner turn",
            true,
        );
    };
    match crate::services::assistant_upload_service::read(
        &state.db,
        &state.encryption_keys,
        chat,
        arguments,
    )
    .await
    {
        Ok(value) => tool_result(
            id,
            &crate::services::assistant_access_policy::with_frontend(
                value.clone(),
                &state.config.frontend_url,
            )
            .to_string(),
            value.get("error").is_some() || value["isError"] == true,
        ),
        Err(error) => tool_result(
            id,
            &crate::services::assistant_account_tools::error_result_for(
                error,
                Some(chat),
                &state.config.frontend_url,
            )
            .value
            .to_string(),
            true,
        ),
    }
}

fn handle_machine_tool<'a>(
    state: &'a AppState,
    auth: &'a McpAuthContext,
    tool_name: &'a str,
    arguments: serde_json::Value,
    request_id: Option<serde_json::Value>,
) -> futures::future::BoxFuture<'a, Response> {
    Box::pin(async move {
        if auth.chat.is_none()
            && let Some(source) = auth.machine_source.as_ref()
        {
            return match Box::pin(crate::services::machine_external_service::dispatch(
                state, source, tool_name, arguments,
            ))
            .await
            {
                Ok(value) => tool_result(
                    request_id,
                    &value.to_string(),
                    value.get("error").is_some() || value["isError"] == true,
                ),
                Err(error) => tool_result(
                    request_id,
                    &crate::services::assistant_account_tools::error_result(error)
                        .value
                        .to_string(),
                    true,
                ),
            };
        }
        let Some(chat) = auth.chat.as_ref().filter(|chat| !chat.guest) else {
            return tool_result(
                request_id,
                "No Machine access granted. Authorize this client with an explicit Machine selection, or use an assistant chat key on an owner turn.",
                true,
            );
        };
        // Keep the machine adapter's dispatch/confirmation future off the common
        // MCP router stack. Unrelated callers do not allocate or enter this branch.
        match Box::pin(super::machine_tools::call(
            state, chat, tool_name, arguments,
        ))
        .await
        {
            Ok(mut value) => {
                if tool_name == "nyx__machine_list" && chat_ssh::available(auth) {
                    Box::pin(chat_ssh::computers(state, auth, &mut value)).await;
                }
                tool_result(
                    request_id,
                    &crate::services::assistant_access_policy::with_frontend(
                        value.clone(),
                        &state.config.frontend_url,
                    )
                    .to_string(),
                    value.get("error").is_some() || value["isError"] == true,
                )
            }
            Err(error) => tool_result(
                request_id,
                &crate::services::assistant_account_tools::error_result_for(
                    error,
                    Some(chat),
                    &state.config.frontend_url,
                )
                .value
                .to_string(),
                true,
            ),
        }
    })
}

/// `nyx__call_tool` -- universal proxy that lets clients invoke any connected
/// tool by name, bypassing the need for a `tools/list` refresh.  The AI
/// discovers tools via `nyx__search_tools` and then calls them through this
/// meta-tool, which is always in the static tool list.
async fn handle_meta_call_tool(
    state: &AppState,
    auth: &McpAuthContext,
    session_id: Option<&str>,
    arguments: &serde_json::Value,
    request_id: Option<serde_json::Value>,
    client_accepts_sse: bool,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> Response {
    let tool_name = match arguments.get("tool_name").and_then(|n| n.as_str()) {
        Some(n) if !n.is_empty() => n,
        _ => return tool_result(request_id, "tool_name is required", true),
    };

    if tool_name.len() > 200 {
        return tool_result(request_id, "tool_name too long (max 200 chars)", true);
    }

    let result_query =
        match crate::services::notion_evidence::validate_query(arguments.get("result_query")) {
            Ok(query) => query,
            Err(message) => return tool_result(request_id, message, true),
        };
    if result_query.is_some()
        && (auth.chat.is_none()
            || tool_name.starts_with("nyx__")
            || tool_name.starts_with("nyxid__"))
    {
        return tool_result(
            request_id,
            "result_query is only supported for connected Notion block reads in chat",
            true,
        );
    }

    // Accept arguments in multiple formats (LLMs are unpredictable):
    //   1. { "tool_name": "x", "arguments_json": "{\"foo\":1}" }  -- JSON string (preferred)
    //   2. { "tool_name": "x", "arguments": { "foo": 1 } }       -- nested object (legacy)
    //   3. { "tool_name": "x", "foo": 1 }                         -- flat (fallback)
    let is_native_target = tool_name.starts_with("nyx__") || tool_name.starts_with("nyxid__");
    let inner_args = match retry_identity::decode_arguments(arguments) {
        Ok(args) => args,
        Err(error) => {
            tracing::warn!("Invalid MCP tool arguments JSON");
            let message =
                format!("arguments_json must be a valid JSON string. Parse error: {error}");
            if !is_native_target {
                return chat_tool_result_with_outcome(
                    auth,
                    request_id,
                    &message,
                    true,
                    crate::services::service_tool_outcome::build(
                        crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                        None,
                        Some("invalid_tool_arguments"),
                        None,
                        None,
                    ),
                );
            }
            if let Some(chat) = auth.chat.as_ref() {
                let _ =
                    crate::services::assistant_nyxagent::workspace_no_change(&state.db, chat).await;
            }
            return tool_result(request_id, &message, true);
        }
    };

    if program::active()
        && auth.chat.is_some()
        && inner_args
            .get("acknowledgement_id")
            .is_some_and(|v| !programs::supplied_card(v))
    {
        return tool_result(request_id, "A program cannot select an action card", true);
    }

    if let Some(chat) = auth
        .chat
        .as_ref()
        .filter(|chat| chat.channel_guest.is_some())
    {
        if let Some(response) = guest_native_tool(
            state,
            auth,
            chat,
            tool_name,
            &inner_args,
            request_id.clone(),
        )
        .await
        {
            return response;
        }
        let retained_read = tool_name == crate::services::assistant_tool_result_service::TOOL_NAME
            && retained_results::chat(auth).is_some();
        if (!guest_sheets_tool_name(tool_name) && !retained_read) || result_query.is_some() {
            let response = guest_refused_for_tool(tool_name, request_id);
            if !is_native_target {
                return attach_chat_service_outcome_response(
                    auth,
                    response,
                    crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                    Some("owner_only"),
                    None,
                    None,
                )
                .await;
            }
            return response;
        }
    }

    if native_activity_names().contains(tool_name) && tool_name != "nyx__call_tool" {
        update_activity_label(state, auth, tool_name).await;
    }

    if tool_name == crate::services::zoho_lark_transfer::chat::TOOL {
        return Box::pin(handle_archive_zoho(state, auth, &inner_args, request_id)).await;
    }
    if crate::services::machine_tools::is_tool(tool_name) {
        return handle_machine_tool(state, auth, tool_name, inner_args, request_id).await;
    }

    if tool_name == crate::services::assistant_resource_service::TOOL_NAME {
        return Box::pin(handle_resource_get(
            state,
            auth,
            session_id,
            &inner_args,
            request_id,
            billing_egress_permit,
        ))
        .await;
    }
    if tool_name == "nyx__artifact_delivery"
        && let Some(chat) = &auth.chat
        && artifacts_enabled(state, chat).await
    {
        return Box::pin(handle_artifact_delivery(
            state,
            auth,
            &inner_args,
            request_id,
        ))
        .await;
    }
    if tool_name == crate::services::assistant_tool_result_service::TOOL_NAME {
        return Box::pin(retained_results::read(state, auth, &inner_args, request_id)).await;
    }
    if tool_name == "nyx__attachment_read" {
        return Box::pin(handle_attachment_read(state, auth, &inner_args, request_id)).await;
    }
    if tool_name == "nyx__attachment_list" {
        return Box::pin(handle_attachment_list(state, auth, &inner_args, request_id)).await;
    }
    if tool_name == "nyx__conversation_history" {
        return Box::pin(handle_conversation_history(
            state,
            auth,
            &inner_args,
            request_id,
        ))
        .await;
    }
    if tool_name.starts_with("nyxid__") {
        return Box::pin(handle_account_tool(
            state,
            auth,
            tool_name,
            &inner_args,
            request_id,
            billing_egress_permit,
        ))
        .await;
    }

    // Load user tools with API-key node scope applied so
    // `nyx__call_tool` can't auto-invoke a tool whose only dispatchable
    // routes are outside the caller's allow-list (twentieth-round
    // Codex P2). Service scope is still applied downstream below.
    let catalog = match mcp_service::load_operation_catalog(
        &state.db,
        state.node_ws_manager.as_ref(),
        &auth.user_id,
        mcp_node_scope(auth),
        mcp_service_scope(auth),
    )
    .await
    {
        Ok(catalog) => catalog,
        Err(e) => {
            if crate::services::lark_attachment_tool::diagnostics::active() {
                crate::services::lark_attachment_tool::diagnostics::error(&e);
                tracing::error!(
                    error_code = e.error_code(),
                    "Attachment tool catalog unavailable"
                );
            } else {
                tracing::error!("Failed to load tools for call_tool: {e}");
            }
            let (stage, code) = crate::services::service_tool_outcome::classify_call_error(&e);
            return chat_tool_result_with_outcome(
                auth,
                request_id,
                "Failed to load tools",
                true,
                crate::services::service_tool_outcome::build(stage, None, Some(code), None, None),
            );
        }
    };
    let mut services = catalog.services;
    if program::active() {
        services = match visible_services(state, auth, services).await {
            Ok(services) => services,
            Err(error) => return app_error_to_rpc(request_id, &error),
        };
        services.retain(|service| !matches!(service.source, mcp_service::McpToolSource::Internal));
    }

    // Resolve tool (no activation gate -- that's the whole point)
    let (service, endpoint) = match mcp_service::resolve_tool_call(tool_name, &services) {
        Some(pair) => pair,
        None => {
            program::authority_changed();
            if let Some(response) = box_tool_future(|| {
                unavailable_tool_result(
                    state,
                    auth,
                    tool_name,
                    &catalog.unavailable_connections,
                    request_id.clone(),
                )
            })
            .await
            {
                return response;
            }
            if mcp_service::unpublished_tool(
                &state.db,
                tool_name,
                &services,
                &catalog.unpublished_services,
            )
            .await
            .unwrap_or(false)
            {
                return chat_tool_result_with_outcome(
                    auth,
                    request_id,
                    &serde_json::json!({"error":"tool_operation_not_published","error_code":12700,"message":crate::errors::AppError::ToolOperationNotPublished.to_string()}).to_string(),
                    true,
                    crate::services::service_tool_outcome::build(
                        crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                        None,
                        Some("tool_operation_not_published"),
                        None,
                        None,
                    ),
                );
            }
            if mcp_service::inactive_workspace_tool(tool_name, &services) {
                return chat_tool_result_with_outcome(
                    auth,
                    request_id,
                    &crate::errors::AppError::WorkspaceDestinationsNotActivated.to_string(),
                    true,
                    crate::services::service_tool_outcome::build(
                        crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                        None,
                        Some("workspace_destinations_not_activated"),
                        None,
                        None,
                    ),
                );
            }
            return chat_tool_result_with_outcome(
                auth,
                request_id,
                &format!(
                    "Unknown tool: {tool_name}. Use nyx__search_tools to find available tools."
                ),
                true,
                crate::services::service_tool_outcome::build(
                    crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                    None,
                    Some("unknown_tool"),
                    None,
                    None,
                ),
            );
        }
    };

    let visible_connection_id = visible_connection_id_for_chat(state, auth, service).await;

    if crate::services::lark_attachment_tool::is_attachment_operation(endpoint) {
        crate::services::lark_attachment_tool::diagnostics::bind(&service.service_id);
    }

    if result_query.is_some()
        && (endpoint.method != "GET"
            || endpoint.path != "/v1/blocks/{block_id}/children"
            || mcp_service::producer_operation_generation(service, endpoint).is_none())
    {
        return chat_tool_result_with_outcome(
            auth,
            request_id,
            "result_query requires a published Notion block-children GET",
            true,
            crate::services::service_tool_outcome::build(
                crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                None,
                Some("invalid_tool_arguments"),
                Some(&endpoint.name),
                visible_connection_id.clone(),
            ),
        );
    }

    if let Some(response) =
        box_tool_future(|| chat_service_gate(state, auth, service, request_id.clone())).await
    {
        return attach_chat_service_outcome_response(
            auth,
            response,
            crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
            None,
            Some(&endpoint.name),
            visible_connection_id.clone(),
        )
        .await;
    }

    let execution_arguments = webhook_execution_arguments(auth, &inner_args);
    let mut prepared = match mcp_service::prepare_chat_proxy_tool_call(
        &state.db,
        &state.encryption_keys,
        if crate::services::raw_attachment_tool::has_handle(endpoint, &execution_arguments)
            && !crate::services::lark_attachment_tool::is_attachment_operation(endpoint)
        {
            auth.attachment_chat()
        } else {
            auth.chat.as_ref()
        },
        &auth.assistant_operation_scopes,
        service,
        endpoint,
        &execution_arguments,
    )
    .await
    {
        Ok(prepared) => prepared.with_acknowledgement(
            auth.chat
                .as_ref()
                .and_then(|_| inner_args["acknowledgement_id"].as_str()),
        ),
        Err(e) => {
            if crate::services::lark_attachment_tool::is_attachment_operation(endpoint) {
                crate::services::lark_attachment_tool::diagnostics::error(&e);
            }
            let (stage, code) = crate::services::service_tool_outcome::classify_call_error(&e);
            let response = chat_tool_result_with_outcome(
                auth,
                request_id,
                &format!("Invalid tool arguments: {}", e.public_message()),
                true,
                crate::services::service_tool_outcome::build(
                    stage,
                    None,
                    Some(code),
                    Some(&endpoint.name),
                    visible_connection_id.clone(),
                ),
            );
            return if matches!(
                e,
                crate::errors::AppError::BadRequest(_)
                    | crate::errors::AppError::ValidationError(_)
            ) {
                guest_service_failure(auth, GuestServiceFailure::InvalidToolArguments, response)
            } else {
                response
            };
        }
    };
    if !programs::agrees(service, endpoint, &prepared) {
        program::authority_changed();
        return tool_result(request_id, "The operation changed before dispatch", true);
    }
    if result_query.is_some()
        && (prepared.method() != reqwest::Method::GET || prepared.carries_method_override())
    {
        return chat_tool_result_with_outcome(
            auth,
            request_id,
            "result_query requires a GET without a method override",
            true,
            crate::services::service_tool_outcome::build(
                crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                None,
                Some("invalid_tool_arguments"),
                Some(&endpoint.name),
                visible_connection_id.clone(),
            ),
        );
    }
    if let Err(error) =
        prepared.authorize_agent_operations(&auth.assistant_operation_scopes, service, endpoint)
    {
        let response = operation_access_failure(auth, request_id, &error);
        return attach_chat_service_outcome_response(
            auth,
            response,
            crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
            Some("operation_scope_forbidden"),
            Some(&endpoint.name),
            visible_connection_id.clone(),
        )
        .await;
    }
    if let Some(refused) = guest_service_refusal(
        state,
        auth,
        service,
        endpoint,
        &prepared,
        request_id.clone(),
    )
    .await
    {
        return attach_chat_service_outcome_response(
            auth,
            refused,
            crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
            None,
            Some(&endpoint.name),
            visible_connection_id.clone(),
        )
        .await;
    }
    if auth.execution_permission.is_some()
        && auth
            .chat
            .as_ref()
            .is_none_or(|chat| chat.channel_guest.is_none())
    {
        let result = async {
            let user = permission_dispatch_auth(auth)?;
            prepared
                .admit_execution_permission(state, &user, service, endpoint)
                .await
        }
        .await;
        if let Err(error) = result {
            let (stage, code) = crate::services::service_tool_outcome::classify_call_error(&error);
            program::prepared(&prepared);
            if matches!(error, crate::errors::AppError::ClientDisconnected) {
                program::connected_stop(&error);
            }
            box_tool_future(|| program::admission_failure(state, &error)).await;
            let response = permission_admission_failure(state, request_id.clone(), error);
            return attach_chat_service_outcome_response(
                auth,
                response,
                stage,
                Some(code),
                Some(&endpoint.name),
                visible_connection_id.clone(),
            )
            .await;
        }
    }
    if endpoint.path == crate::services::catalog_spec_registry::GITHUB_REFS
        && endpoint.method == "PATCH"
    {
        Box::pin(github_reads::classify_ref(
            state,
            auth,
            service,
            endpoint,
            &mut prepared,
            billing_egress_permit,
        ))
        .await;
    }
    program::prepared(&prepared);
    let mut auto_allowed = match box_tool_future(|| {
        webhook_service_gate(
            state,
            auth,
            service,
            endpoint,
            &prepared,
            tool_name,
            &inner_args,
            request_id.clone(),
        )
    })
    .await
    {
        Ok(auto) => auto,
        Err(refused) => {
            return attach_chat_service_outcome_response(
                auth,
                refused,
                crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                None,
                Some(&endpoint.name),
                visible_connection_id.clone(),
            )
            .await;
        }
    };
    let operation = prepared.operation_descriptor();
    let approval = match box_tool_future(|| {
        authorize_mcp_tool_operation(
            state,
            auth,
            service,
            &operation,
            request_id.clone(),
            Some(&mut prepared),
        )
    })
    .await
    {
        Ok(auto) => auto,
        Err(resp) => {
            return attach_chat_service_outcome_response(
                auth,
                resp,
                crate::services::service_tool_outcome::ServiceToolStage::PolicyRefusal,
                None,
                Some(&endpoint.name),
                visible_connection_id.clone(),
            )
            .await;
        }
    };

    if endpoint.name == "review_pending_deployments"
        && let Err(message) = Box::pin(github_reads::prepare_review(
            state,
            auth,
            service,
            endpoint,
            &inner_args,
            &mut prepared,
            billing_egress_permit,
        ))
        .await
    {
        return github_reads::invalid_review(
            auth,
            request_id.clone(),
            &message,
            visible_connection_id,
        );
    }

    if let Some(auto) = approval {
        auto_allowed = Some((
            auto,
            prepared.service_approval_summary(service, endpoint, &operation),
        ));
    }

    // Auto-activate so future tools/list responses include this service.
    // Stateless (API-key, no session) requests skip activation tracking.
    let changed = match session_id {
        Some(sid) => {
            match state
                .mcp_sessions
                .activate_services_and_notify(
                    sid,
                    std::slice::from_ref(&service.service_id),
                    tools_list_changed_notification(),
                )
                .await
            {
                Ok(changed) => changed,
                Err(error) => {
                    tracing::error!(%error, "Failed to persist MCP service activation");
                    return rpc_error(request_id, -32603, "Internal error");
                }
            }
        }
        None => false,
    };

    let async_watch = if endpoint.async_operation.is_some() {
        if let Some(chat) = auth.chat.as_ref().filter(|chat| {
            !chat.guest
                || endpoint
                    .async_operation
                    .as_ref()
                    .is_none_or(|contract| contract.presentation.is_none())
        }) {
            match crate::services::async_service_operation::reserve_with_artifacts(
                &state.db,
                chat,
                service,
                endpoint,
                &inner_args,
                artifacts_enabled(state, chat).await,
            )
            .await
            {
                Ok(watch) => Some(watch),
                Err(error) => {
                    let (stage, code) =
                        crate::services::service_tool_outcome::classify_call_error(&error);
                    return chat_tool_result_with_outcome(
                        auth,
                        request_id.clone(),
                        &error.public_message(),
                        true,
                        crate::services::service_tool_outcome::build(
                            stage,
                            None,
                            Some(code),
                            Some(&endpoint.name),
                            visible_connection_id.clone(),
                        ),
                    );
                }
            }
        } else {
            None
        }
    } else {
        None
    };
    let prepared = if matches!(
        service.source,
        mcp_service::McpToolSource::UserManaged { .. }
    ) {
        prepared
            .with_automatic_receipt(
                auto_allowed.as_ref().map(|(choice, _)| *choice),
                tool_name,
                &inner_args,
                auto_allowed
                    .as_ref()
                    .map(|(_, summary)| summary.as_str())
                    .unwrap_or_default(),
            )
            .with_async_submission(async_watch.as_ref())
    } else {
        prepared
    };
    let exec_ctx = mcp_exec_context(auth);
    update_activity_label(
        state,
        auth,
        &format!("{}__{}", service.service_slug, endpoint.name),
    )
    .await;

    let execution = mcp_service::execute_tool_response_with_outcome(
        &state.http_client,
        &state.db,
        &state.encryption_keys,
        &state.node_ws_manager,
        &state.billing,
        &auth.user_id,
        auth.billing_principal_user_id(),
        service,
        endpoint,
        prepared,
        &state.jwt_keys,
        &state.config,
        &state.connection_expiry_notifier,
        &state.token_exchange_cache,
        &state.cloud_response_cache,
        &exec_ctx,
        billing_egress_permit,
    )
    .await;
    if let Some(watch) = &async_watch
        && let Err(error) =
            crate::services::async_service_operation::submitted(state, watch, &execution).await
    {
        tracing::warn!(watch_id = %watch.id, code = error.error_code(), "Async submission tracking deferred");
    }
    box_tool_future(|| program::execution_result(state, &execution)).await;
    let failure_outcome =
        execution_error_service_outcome(&execution, &endpoint.name, visible_connection_id.clone());
    let execution = execution.and_then(mcp_service::McpToolExecutionOutcome::into_response);
    let diagnostic = service_failure_handle(state, auth, service, &execution).await;
    let mut response = match execution {
        Ok(r) => r,
        Err(crate::errors::AppError::ApiKeyScopeForbidden(msg)) => {
            if let Some(outcome) = failure_outcome {
                return chat_tool_result_with_outcome(auth, request_id, &msg, true, outcome);
            }
            return tool_result(request_id, &msg, true);
        }
        Err(error @ crate::errors::AppError::RequestBodyTooLarge { .. }) => {
            let resp = request_body_too_large_tool_result(request_id, &error);
            if let Some(outcome) = failure_outcome {
                return attach_chat_service_outcome_response(
                    auth,
                    resp,
                    crate::services::service_tool_outcome::ServiceToolStage::InvalidRequest,
                    Some("request_body_too_large"),
                    outcome.operation.as_deref(),
                    outcome.connection_id,
                )
                .await;
            }
            return resp;
        }
        Err(crate::errors::AppError::ServiceConcurrencyLimited) => {
            let mut resp = concurrency_limited_response(request_id);
            if auth.chat.is_some()
                && let Some(outcome) = failure_outcome
            {
                resp.extensions_mut().insert(outcome);
            }
            return resp;
        }
        Err(e) => {
            if crate::services::lark_attachment_tool::is_attachment_operation(endpoint) {
                crate::services::lark_attachment_tool::diagnostics::error(&e);
                tracing::warn!(
                    error_code = e.error_code(),
                    "Attachment tool execution failed"
                );
            } else {
                tracing::warn!("Tool execution failed for {tool_name}: {e}");
            }
            let chat_outcome = auth.chat.is_some().then_some(failure_outcome).flatten();
            return tool_failure_with_outcome_and_diagnostic(
                request_id,
                &format!("Tool execution failed: {}", e.public_message()),
                chat_outcome.as_ref(),
                diagnostic.as_ref(),
            );
        }
    };

    if !program::active() && async_watch.is_some() && (200..300).contains(&response.status) {
        response.text.push_str("\nNyxID will wake this originating thread with the asynchronous result and deliver to its original place. End this turn or do other work; do not poll this operation yourself.");
    }
    // Audit log -- attribute the API key when the caller is an agent.
    if !crate::services::lark_attachment_tool::is_attachment_operation(endpoint)
        || !crate::services::lark_attachment_tool::diagnostics::active()
    {
        audit_service::log_async(
            state.db.clone(),
            Some(auth.user_id.clone()),
            "mcp_tool_call".to_string(),
            Some(serde_json::json!({
                "tool": tool_name,
                "service_id": service.service_id,
                "response_status": response.status,
                "agent_role": auth.chat.as_ref().map(|chat| chat.role),
                "via": "nyx__call_tool",
            })),
            auth.ip_address.clone(),
            auth.user_agent.clone(),
            auth.api_key_id.clone(),
            auth.api_key_name.clone(),
        );
    }

    if !program::active() && mcp_service::github::job_log::enabled(endpoint) {
        Box::pin(github_reads::annotate_log(
            state,
            auth,
            service,
            &inner_args,
            &mut response,
            billing_egress_permit,
        ))
        .await;
    }
    let concurrency = response.concurrency.take();
    let provider_detail = response.provider_detail.take();
    let is_policy_refusal = response.is_policy_refusal();
    let wire_status = response.wire_downstream_status();
    let program_settled = response.program_settled();
    let product_error_code = response.product_error_code();
    let body_error_code = response.response_body_error_code();
    let policy_text = if is_policy_refusal {
        response.text.clone()
    } else {
        String::new()
    };
    let (content, is_error, failure) =
        box_tool_future(|| service_tool_content(state, auth, tool_name, response, result_query))
            .await;
    if !is_error
        && !matches!(
            service.source,
            mcp_service::McpToolSource::UserManaged { .. }
        )
        && let (Some((auto, summary)), Some(chat)) = (auto_allowed, auth.chat.as_ref())
    {
        crate::services::assistant_acknowledgement_service::record_auto_allowed(
            &state.db,
            chat,
            tool_name,
            &inner_args,
            &auto,
            &summary,
        )
        .await;
    }

    let chat_outcome = auth.chat.is_some().then(|| {
        tool_response_service_outcome(
            is_policy_refusal,
            &policy_text,
            wire_status,
            product_error_code,
            body_error_code,
            false,
            &endpoint.name,
            visible_connection_id,
        )
    });
    let answer = program::ServiceToolResult::from_response(
        content,
        is_error,
        is_policy_refusal,
        program_settled,
        body_error_code.is_some(),
    );
    let mut result = box_tool_future(|| {
        service_response(
            state,
            auth,
            request_id,
            endpoint,
            answer,
            chat_outcome,
            diagnostic.as_ref(),
            changed && client_accepts_sse,
        )
    })
    .await;
    classify_service_tool_response(&mut result, is_policy_refusal, failure, provider_detail);
    match concurrency {
        Some(lease) => lease.hold_response(result),
        None => result,
    }
}

/// A discovery failure must not hide its cause or remove unrelated tools.
/// Record only fixed error metadata: no query, identifiers, or error contents.
/// Native tools of an owner chat thread. `tools/list` and `nyx__search_tools`
/// share this list: NyxAgent discovers tools through search, and the reset
/// recap points at `nyx__conversation_history`.
async fn chat_native_definitions(
    state: &AppState,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
) -> Vec<mcp_service::McpToolDefinition> {
    let mut tools = Box::pin(machine_discovery_definitions(state, chat)).await;
    if crate::services::zoho_lark_transfer::chat::available(chat) {
        tools.push(crate::services::zoho_lark_transfer::chat::definition());
    }
    tools.push(crate::services::assistant_upload_service::definition());
    tools.push(crate::services::assistant_upload_service::list_definition());
    tools.push(crate::services::assistant_nyxagent::conversation_history_definition());
    if artifacts_enabled(state, chat).await {
        tools.push(crate::services::generated_artifacts::recovery_definition());
    }
    tools
}

async fn machine_discovery_definitions(
    state: &AppState,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
) -> Vec<mcp_service::McpToolDefinition> {
    match Box::pin(crate::services::machine_access_service::definitions(
        &state.db, chat,
    ))
    .await
    {
        Ok(tools) => tools,
        Err(error) => {
            tracing::warn!(
                reason = error.error_key(),
                error_code = error.error_code(),
                "Machine tool discovery unavailable"
            );
            Vec::new()
        }
    }
}

async fn programs_enabled(state: &AppState, auth: &McpAuthContext) -> bool {
    use crate::errors::AppError;
    use crate::models::org_membership::OrgRole;
    use crate::services::{
        assistant_guest_model_setup, feature_flag_service as flags,
        security_readiness_service as readiness,
    };

    if is_guest_chat(auth)
        || auth.chat.as_ref().is_some_and(|chat| {
            chat.workspace_report() || chat.turn_fence().require_live().is_err()
        })
    {
        return false;
    }
    let db = &state.db;
    let available = Box::pin(async {
        readiness::require_serving(db, readiness::MCP_PROGRAMS).await?;
        if let Some(chat) = &auth.chat
            && assistant_guest_model_setup::is_setup(db, &chat.conversation_id).await?
        {
            return Ok(false);
        }
        let org = if let Some(access) = auth
            .org_agent_access
            .as_ref()
            .filter(|a| a.shared().is_none())
        {
            // Resolve the bound organization only, including its member overrides.
            access.owner()
        } else {
            let owner = if auth.auth_method == AuthMethod::ServiceAccount {
                auth.approval_owner_user_id
                    .as_deref()
                    .ok_or(AppError::SecurityReadinessUnavailable)?
            } else {
                &auth.user_id
            };
            let user = db
                .collection::<User>(USERS)
                .find_one(doc! {"_id":owner, "is_active":true})
                .await?
                .ok_or(AppError::SecurityReadinessUnavailable)?;
            if user.user_type.is_person() {
                return flags::personal_flag_enabled(db, owner, flags::MCP_PROGRAMS_FLAG_KEY).await;
            }
            owner
        };
        let actor = auth
            .org_agent_access
            .as_ref()
            .filter(|a| a.shared().is_none())
            .map_or(org, |a| a.flag_actor());
        let role = if actor == org {
            OrgRole::Admin
        } else {
            crate::services::org_service::get_active_membership(db, org, actor)
                .await?
                .ok_or(AppError::OrgMembershipRequired)?
                .role
        };
        let enabled = flags::resolve_enabled_features(db, org, actor, role).await?;
        Ok(enabled
            .iter()
            .any(|key| key == flags::MCP_PROGRAMS_FLAG_KEY))
    })
    .await;
    available.unwrap_or_else(|_| {
        static WARN: std::sync::Once = std::sync::Once::new();
        WARN.call_once(|| tracing::warn!("Nyx Programs unavailable"));
        false
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchDetail {
    Full,
    Names,
    Signatures,
}

impl SearchDetail {
    fn project(self, tool: serde_json::Value) -> serde_json::Value {
        use serde_json::json;
        if self == Self::Full {
            return tool;
        }
        let mut row = compact_search_row(&tool);
        if self == Self::Signatures {
            row["signature"] = tool.get("signature").cloned().unwrap_or_else(|| {
                json!(crate::services::mcp_signatures::signature(
                    &tool["inputSchema"]
                ))
            });
            row["description"] = json!(search_description(
                tool["description"].as_str().unwrap_or_default()
            ));
        }
        if tool["executable"] == false {
            row["executable"] = json!(false);
        }
        if let Some(hint) = tool.get("hint") {
            row["hint"] = hint.clone();
        }
        if self == Self::Signatures
            && tool["name"]
                .as_str()
                .is_some_and(|name| name.starts_with("nyxid__"))
            && let Some(max) = tool["inputSchema"]["properties"]["limit"]["maximum"].as_i64()
        {
            let direct = tool["hint"]
                .as_str()
                .unwrap_or("Call this native tool directly by name.");
            row["hint"] = json!(format!("{direct} limit: at most {max}."));
        }
        row
    }
}

fn compact_search_row(tool: &serde_json::Value) -> serde_json::Value {
    use serde_json::json;
    let mut row = json!({"name": tool["name"]});
    if tool["connection"]["owner_type"] == "organization" {
        row["owner_kind"] = json!("organization");
    }
    if let Some(access) = tool
        .get("chat_access")
        .filter(|access| *access != "granted")
    {
        row["chat_access"] = access.clone();
    }
    if let Some(shared) = tool.get("shared_connection") {
        row["shared_connection"] = json!({
            "credential_source": shared["credential_source"],
            "consent_required": shared["consent_required"]
        });
    }
    if let Some(services) = tool["ssh_services"].as_array() {
        row["ssh_services"] = services
            .iter()
            .map(|s| {
                json!({
                    "slug": s["slug"], "allowed_principals": s["allowed_principals"]
                })
            })
            .collect();
    }
    row
}

fn search_description(description: &str) -> String {
    let mut line = String::new();
    let mut chars = description.trim_start().chars().take(160).peekable();
    while let Some(c) = chars.next() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            break;
        }
        line.push(c);
        if matches!(c, '。' | '！' | '？')
            || (matches!(c, '.' | '?' | '!') && chars.peek().is_none_or(|c| c.is_whitespace()))
        {
            break;
        }
    }
    line
}

/// NyxAgent's limit includes the second round of escaping inside the MCP envelope.
fn bounded_chat_search_result(mut result: serde_json::Value, detail: SearchDetail) -> String {
    use serde_json::{Value, json};

    const LIMIT: usize = 10_000;
    const RESERVE: usize = 1_200;
    const SHORT_ROWS: usize = 8;

    let wire_len = |body: &Value| {
        json!({"content": [{"type": "text", "text": body.to_string()}], "isError": false})
            .to_string()
            .len()
    };
    let needs_access_hint = |row: &Value| {
        row.get("chat_access")
            .is_some_and(|access| access != "granted")
            || row.get("owner_kind").is_some()
            || row["connection"]["owner_type"] == "organization"
            || row.get("shared_connection").is_some()
    };
    if detail == SearchDetail::Full {
        result["omitted"] = json!(0);
    }
    loop {
        let rows = result["matches"].as_array().expect("search matches");
        let no_matches = rows.is_empty();
        if detail != SearchDetail::Full && !rows.iter().any(needs_access_hint) {
            result.as_object_mut().unwrap().remove("chat_access_hint");
        }
        if wire_len(&result) <= LIMIT {
            return result.to_string();
        }
        if no_matches {
            let mut empty = json!({"matches": [], "count": 0});
            if result["truncated"] == true {
                empty["truncated"] = json!(true);
            }
            return empty.to_string();
        }
        result["truncated"] = json!(true);
        if detail == SearchDetail::Full {
            break;
        }
        let rows = result["matches"].as_array_mut().unwrap();
        rows.pop();
        result["count"] = json!(rows.len());
    }

    let ranked = std::mem::take(result["matches"].as_array_mut().expect("search matches"));
    let total = ranked.len();
    result["hint"] = json!(
        "Call a matching tool with nyx__call_tool. For more matches, narrow the query. tools/list provides complete input schemas."
    );
    let row_len = |row: &Value| json!(row.to_string()).to_string().len() - 2;
    let preview = |tool: &Value| {
        let line = tool["description"]
            .as_str()
            .and_then(|text| text.lines().next())
            .unwrap_or_default();
        let mut row = compact_search_row(tool);
        row["description"] = json!(line);
        row["hint"] = json!("Search this exact name for its input.");
        for key in ["executable", "preference_rank"] {
            if let Some(value) = tool.get(key) {
                row[key] = value.clone();
            }
        }
        row
    };

    // Reserve the largest possible counts before adding escaped rows and commas.
    result["count"] = json!(total);
    result["omitted"] = json!(total);
    let mut remaining = LIMIT.saturating_sub(wire_len(&result));
    let mut rows = Vec::new();
    let mut ranked = ranked.into_iter();
    while let Some(tool) = ranked.as_slice().first() {
        let size = row_len(tool) + usize::from(!rows.is_empty());
        if rows.is_empty()
            && size + RESERVE > remaining
            && tool.get("chat_access").is_none()
            && !ranked.as_slice().iter().any(needs_access_hint)
        {
            result.as_object_mut().unwrap().remove("chat_access_hint");
            remaining = LIMIT.saturating_sub(wire_len(&result));
        }
        if rows.is_empty() && size > remaining {
            // A schema too large even on its own needs tools/list.
            let mut tool = ranked.next().unwrap();
            tool.as_object_mut().unwrap().remove("inputSchema");
            tool["input_schema_omitted"] = json!(true);
            if let Some(text) = tool["description"].as_str() {
                tool["description"] = json!(text.chars().take(512).collect::<String>());
            }
            if let Some(left) = remaining.checked_sub(row_len(&tool)) {
                remaining = left;
                rows.push(tool);
            }
            break;
        }
        if size + RESERVE > remaining {
            if rows.is_empty() {
                let needed: usize = ranked
                    .as_slice()
                    .iter()
                    .skip(1)
                    .take(SHORT_ROWS)
                    .map(|tool| row_len(&preview(tool)) + 1)
                    .sum();
                if size + needed > remaining {
                    break;
                }
            } else if size > remaining || size > row_len(&preview(tool)) + 1 {
                break;
            }
        }
        remaining -= size;
        rows.push(ranked.next().unwrap());
    }
    let summaries = ranked.as_slice().iter().take(SHORT_ROWS).map(preview);
    let count = summaries.len();
    for (i, mut row) in summaries.enumerate() {
        let budget = remaining / (count - i);
        let comma = usize::from(!rows.is_empty());
        let mut size = row_len(&row) + comma;
        if size > budget {
            let line = row["description"].as_str().unwrap();
            let end = line
                .len()
                .saturating_sub(size - budget)
                .max(16)
                .min(line.len());
            row["description"] = json!(&line[..line.floor_char_boundary(end)]);
            size = row_len(&row) + comma;
        }
        if size > remaining {
            break;
        }
        remaining -= size;
        rows.push(row);
    }
    result["count"] = json!(rows.len());
    result["omitted"] = json!(total - rows.len());
    result["matches"] = Value::Array(rows);
    if wire_len(&result) > LIMIT {
        // Malformed ancillary metadata may itself exceed the envelope.
        return json!({"matches": [], "count": 0, "omitted": total, "truncated": true}).to_string();
    }
    result.to_string()
}

async fn handle_meta_search(
    state: &AppState,
    auth: &McpAuthContext,
    _session_id: Option<&str>,
    arguments: &serde_json::Value,
    request_id: Option<serde_json::Value>,
    _client_accepts_sse: bool,
) -> Response {
    let query = arguments
        .get("query")
        .and_then(|q| q.as_str())
        .unwrap_or("");

    if query.is_empty() {
        return tool_result(request_id, "Search query is required", true);
    }

    if query.len() > 200 {
        return tool_result(request_id, "Search query too long (max 200 chars)", true);
    }

    let available = programs_enabled(state, auth).await;
    let detail = match arguments.get("detail") {
        Some(value) if available => match value.as_str() {
            Some("names") => SearchDetail::Names,
            Some("signatures") => SearchDetail::Signatures,
            Some("full") => SearchDetail::Full,
            _ => {
                return tool_result(
                    request_id,
                    "Invalid detail. Use names, signatures or full.",
                    true,
                );
            }
        },
        _ => SearchDetail::Full,
    };

    let (services, ranks) = match load_preferred_services_for_meta_tools(state, auth).await {
        Ok(s) => s,
        Err(e) => {
            tracing::error!("Failed to load tools for search: {e}");
            return tool_result(request_id, "Failed to load tools", true);
        }
    };

    // Search across ALL tools (does NOT activate services -- use nyx__call_tool
    // to invoke discovered tools, which auto-activates on first call)
    let exact_service_id_query = mcp_service::exact_connection_query(&services, query).is_some();
    let enabled = available && programs::eligible(auth);
    let names = if enabled && detail == SearchDetail::Signatures {
        programs::catalog(&services).ok()
    } else {
        None
    };
    let search_result = mcp_service::search_all_tools_ranked(&services, query, &ranks);

    let mut candidates = search_result.matches;
    if !exact_service_id_query {
        if enabled {
            candidates.push(programs::definition());
        }
        if let Some(chat) = auth
            .chat
            .as_ref()
            .filter(|chat| chat.channel_guest.is_some())
        {
            use crate::services::channel_guest_access::guest_tools;
            match Box::pin(guest_tools::definitions(
                &state.db,
                chat,
                &auth.effective_approval_owner_user_id(),
            ))
            .await
            {
                Ok(definitions) => candidates.extend(definitions),
                Err(error) => return app_error_to_rpc(request_id, &error),
            }
            if let Some(skill) =
                Box::pin(super::agent_skills::guest_tool_definition(state, chat)).await
            {
                candidates.push(skill);
            }
        } else if let Some(chat) = auth.chat.as_ref().filter(|chat| !chat.guest) {
            candidates.extend(Box::pin(chat_native_definitions(state, chat)).await);
        } else if auth.chat.is_none()
            && let Some(source) = auth.machine_source.as_ref()
            && let Ok(tools) = Box::pin(crate::services::machine_external_service::definitions(
                state, source,
            ))
            .await
        {
            candidates.extend(tools);
        }
        if auth
            .chat
            .as_ref()
            .is_some_and(|chat| !chat.guest || !chat.is_orchestrator())
        {
            if auth
                .chat
                .as_ref()
                .is_some_and(|chat| chat.channel_guest.is_none())
            {
                candidates.push(crate::services::assistant_resource_service::definition());
            }
            if retained_results::chat(auth).is_some() {
                candidates.push(crate::services::assistant_tool_result_service::definition());
            }
        }
    }
    let mut ranked_candidates = if exact_service_id_query {
        candidates
    } else {
        mcp_service::rank_search_candidates(candidates, query)
    };
    let ssh = if !exact_service_id_query && chat_ssh::available(auth) {
        Box::pin(chat_ssh::search(state, auth, query, &mut ranked_candidates)).await
    } else {
        Vec::new()
    };
    if auth.chat.is_some()
        && !exact_service_id_query
        && let Some(index) = ranked_candidates
            .iter()
            .position(|tool| tool.name.eq_ignore_ascii_case(query.trim()))
    {
        ranked_candidates = vec![ranked_candidates.swap_remove(index)];
    }
    if auth
        .chat
        .as_ref()
        .is_some_and(|chat| chat.channel_guest.is_some())
    {
        crate::services::channel_guest_access::guest_tools::project_sheets_discovery(
            &services,
            &mut ranked_candidates,
        );
    }
    // Facts only for the services this search returns.
    let full = detail == SearchDetail::Full;
    let mut returned_ids = std::collections::HashSet::new();
    let returned: Vec<&mcp_service::McpToolService> = ranked_candidates
        .iter()
        .filter_map(|tool| mcp_service::resolve_tool_call(&tool.name, &services))
        .map(|(service, _)| service)
        .filter(|service| returned_ids.insert(service.service_id.clone()))
        .collect();
    let connection_facts = match crate::services::assistant_connection_service::mcp_facts(
        &state.db,
        &auth.user_id,
        &returned,
    )
    .await
    {
        Ok(facts) => facts,
        Err(error) => {
            // Facts are advisory; a lookup failure never fails the listing.
            tracing::warn!(%error, "connection facts unavailable");
            Default::default()
        }
    };
    let attachment_schemas = match crate::services::raw_attachment_tool::discovery_schemas(
        &state.db,
        auth.attachment_chat(),
        &services,
    )
    .await
    {
        Ok(mut schemas) => {
            schemas.retain(|name, _| {
                mcp_service::resolve_tool_call(name, &services)
                    .is_some_and(|(service, _)| chat_access(auth, service) == "granted")
            });
            schemas
        }
        Err(error) => {
            tracing::warn!(
                code = error.error_code(),
                "Failed to load file upload schemas"
            );
            std::collections::HashMap::new()
        }
    };
    let results: Vec<_> = ranked_candidates
        .into_iter()
        .map(|tool| {
            if enabled && tool.name == programs::NAME {
                return detail.project(programs::listing());
            }
            let mut value = serde_json::json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": webhook_tool_schema(auth, attachment_schemas.get(&tool.name).unwrap_or(&tool.input_schema)),
            });
            if let Some((service, endpoint)) = mcp_service::resolve_tool_call(&tool.name, &services) {
                let schema = attachment_schemas.get(&tool.name).unwrap_or(&tool.input_schema);
                if let Some(signature) = names.as_ref().and_then(|n| n.signature(&tool.name, schema, endpoint.result_type.as_ref())) {
                    value["signature"] = serde_json::json!(signature);
                }
                if detail == SearchDetail::Signatures {
                    use crate::services::{image_publication, lark_im_tool};
                    // Derive warnings from the published operation, independent of catalog prose.
                    if image_publication::candidate(endpoint) {
                        value["hint"] = serde_json::json!("Publishing always requires human approval, even with Full access.");
                    } else if lark_im_tool::kind(endpoint) == Some(lark_im_tool::Kind::Image) {
                        let mib = lark_im_tool::image::MAX_BYTES / (1024 * 1024);
                        value["hint"] = serde_json::json!(format!("Upload at most {mib} MiB of image data."));
                    }
                }
                value["service_id"] = serde_json::json!(service.service_id);
                value["connection"] = connection_facts
                    .get(&service.service_id)
                    .cloned()
                    .unwrap_or_default();
                value["executable"] = serde_json::json!(service.executable);
                value["preference_rank"] =
                    serde_json::json!(ranks.get(&service.service_id).copied());
                if auth.chat.is_some() {
                    value["chat_access"] = serde_json::json!(chat_access(auth, service));
                }
                annotate_shared_connection(auth, service, &mut value);
            } else if SSH_META_TOOL_NAMES.contains(&tool.name.as_str()) {
                value["hint"] = serde_json::json!("Use nyx__call_tool. Relay the returned instruction if the node is offline.");
                if tool.name == "nyx__ssh_exec" && !ssh.is_empty() {
                    value["ssh_services"] = serde_json::json!(ssh);
                }
            } else {
                value["executable"] = serde_json::json!(true);
                value["preference_rank"] = serde_json::Value::Null;
                value["hint"] = serde_json::json!("Call this native tool directly by name.");
            }
            detail.project(value)
        })
        .collect();
    let mut response_json = serde_json::json!({
        "matches": results,
        "count": results.len(),
        "hint": "Use nyx__call_tool to invoke any of these tools by name. \
            Pass the tool name and arguments as shown in the match results. At equal relevance, connections of the same service follow the owner's agent order in their original slots. preference_rank is relative to that service; executable reports current credential and routing availability.",
    });
    if !full {
        response_json["hint"] = serde_json::json!(
            r#"Call a service tool via nyx__call_tool with tool_name and arguments_json. For its full schema, search its exact name with detail: "full"."#
        );
    }
    if auth.chat.is_some() {
        response_json["chat_access_hint"] = serde_json::json!(chat_access_hint(auth));
    }

    if crate::services::lark_wiki::relevant_query(query)
        && let Some(chat) = auth.chat.as_ref().filter(|chat| !chat.guest)
        && let Ok(Some(guidance)) = crate::services::lark_wiki::discovery(
            &state.db,
            &services,
            chat,
            &auth.allowed_service_ids,
            &auth.allowed_platform_service_ids,
            &state.config.frontend_url,
        )
        .await
    {
        response_json["lark_setup"] = guidance;
    }

    let text = if auth.chat.is_some() {
        bounded_chat_search_result(response_json, detail)
    } else {
        serde_json::to_string_pretty(&response_json).unwrap_or_default()
    };
    tool_result(request_id, &text, false)
}

/// Return diagnostics only after service and operation authorization.
async fn unavailable_tool_result(
    state: &AppState,
    auth: &McpAuthContext,
    tool_name: &str,
    unavailable: &[mcp_service::McpToolService],
    request_id: Option<serde_json::Value>,
) -> Option<Response> {
    let (service, endpoint) = mcp_service::resolve_tool_call(tool_name, unavailable)?;
    // Discovery can include ungranted specialist connections. Diagnostics must
    // not reveal their topology or override operation/guest scope refusals.
    if ensure_service_in_scope(auth, service, request_id.clone()).is_err()
        || !crate::services::agent_operation_scope_service::endpoint_visible(
            &auth.assistant_operation_scopes,
            service,
            endpoint,
        )
        || guest_turn(auth)
    {
        return None;
    }
    let error = mcp_service::unavailable_service_error(&state.db, &auth.user_id, service)
        .await
        .ok()?;
    let error_code = match &error {
        crate::errors::AppError::NodeOffline(_) => "node_offline",
        crate::errors::AppError::OAuthAuthorityUnavailable => "oauth_authority_unavailable",
        crate::errors::AppError::NodeCredentialMissing(_) => "node_credential_missing",
        _ => "credential_unavailable",
    };
    let connection_id = visible_connection_id_for_chat(state, auth, service).await;
    let outcome = crate::services::service_tool_outcome::build(
        crate::services::service_tool_outcome::ServiceToolStage::ConnectionUnavailable,
        None,
        Some(error_code),
        Some(&endpoint.name),
        connection_id,
    );
    Some(chat_tool_result_with_outcome(
        auth,
        request_id,
        &serde_json::json!({
            "error": error.error_key(), "error_code": error.error_code(), "message": error.public_message(),
        })
        .to_string(),
        true,
        outcome,
    ))
}

/// Load connected services through the same node- and service-scoped chain
/// used by MCP metadata tools.
async fn load_all_services_for_meta_tools(
    state: &AppState,
    auth: &McpAuthContext,
) -> crate::errors::AppResult<Vec<mcp_service::McpToolService>> {
    let services = mcp_service::load_user_tools_all_scoped(
        &state.db,
        state.node_ws_manager.as_ref(),
        &auth.user_id,
        mcp_node_scope(auth),
        mcp_service_scope(auth),
    )
    .await?;
    let mut services = visible_services(state, auth, services).await?;
    if let Some(chat) = auth.chat.as_ref().filter(|c| c.channel_guest.is_none()) {
        services.push(personal_catalog(state, chat).await);
    }
    Ok(services)
}

async fn visible_services(
    state: &AppState,
    auth: &McpAuthContext,
    mut services: Vec<mcp_service::McpToolService>,
) -> crate::errors::AppResult<Vec<mcp_service::McpToolService>> {
    apply_meta_tool_discovery_filters(state, auth, &mut services).await?;
    if let Some(chat) = auth.chat.as_ref() {
        if chat.guest {
            services.retain(|service| match &service.source {
                mcp_service::McpToolSource::UserManaged { .. } => {
                    auth.allowed_service_ids.contains(&service.service_id)
                }
                mcp_service::McpToolSource::Platform { .. } => auth
                    .allowed_platform_service_ids
                    .contains(&service.service_id),
                mcp_service::McpToolSource::Internal => false,
            });
        }
        // Reserve the native namespace against a connected service shadowing it.
        services.retain(|service| service.service_slug != "nyxid");
        if let Some(turn) = &chat.channel_guest {
            crate::services::channel_guest_access::guest_tools::filter_catalog(
                &state.db,
                turn,
                &mut services,
            )
            .await?;
        }
        Ok(services)
    } else {
        Ok(filter_services_by_scope(services, auth))
    }
}

async fn load_preferred_services_for_meta_tools(
    state: &AppState,
    auth: &McpAuthContext,
) -> crate::errors::AppResult<(
    Vec<mcp_service::McpToolService>,
    std::collections::HashMap<String, u32>,
)> {
    let services = load_all_services_for_meta_tools(state, auth).await?;
    crate::services::service_preference_service::order_discovery(&state.db, &auth.user_id, services)
        .await
}

async fn handle_meta_list_connected(
    state: &AppState,
    auth: &McpAuthContext,
    arguments: &serde_json::Value,
    request_id: Option<serde_json::Value>,
) -> Response {
    let query = arguments.get("query").and_then(|query| query.as_str());
    if query.is_some_and(|query| query.len() > 200) {
        return tool_result(request_id, "Search query too long (max 200 chars)", true);
    }

    let (services, ranks) = match load_preferred_services_for_meta_tools(state, auth).await {
        Ok(services) => services,
        Err(error) => {
            tracing::error!("Failed to load connected services: {error}");
            return tool_result(request_id, "Failed to load connected services", true);
        }
    };

    let mut result =
        mcp_service::list_connected_services_ranked(&services, query, &ranks, &auth.user_id);
    // Facts only for the rows this listing returns.
    let returned: Vec<&mcp_service::McpToolService> = services
        .iter()
        .filter(|service| {
            result["services"].as_array().is_some_and(|rows| {
                rows.iter()
                    .any(|row| row["service_id"] == service.service_id)
            })
        })
        .collect();
    let connection_facts = match crate::services::assistant_connection_service::mcp_facts(
        &state.db,
        &auth.user_id,
        &returned,
    )
    .await
    {
        Ok(facts) => facts,
        Err(error) => {
            // Facts are advisory; a lookup failure never fails the listing.
            tracing::warn!(%error, "connection facts unavailable");
            Default::default()
        }
    };
    if let Some(rows) = result["services"].as_array_mut() {
        for row in rows {
            row["connection"] = row["service_id"]
                .as_str()
                .and_then(|id| connection_facts.get(id))
                .cloned()
                .unwrap_or_default();
        }
    }
    if auth.chat.is_some()
        && let Some(rows) = result["services"].as_array_mut()
    {
        for row in rows {
            if let Some(service) = services
                .iter()
                .find(|service| row["service_id"] == service.service_id)
            {
                row["chat_access"] = serde_json::json!(chat_access(auth, service));
                annotate_shared_connection(auth, service, row);
            }
        }
        result["chat_access_hint"] = serde_json::json!(chat_access_hint(auth));
    }
    if chat_ssh::available(auth)
        && query.is_none_or(|q| mcp_service::exact_connection_query(&services, q).is_none())
    {
        Box::pin(chat_ssh::list(state, auth, query, &mut result)).await;
    }
    let text = serde_json::to_string_pretty(&result).unwrap_or_default();
    tool_result(request_id, &text, false)
}

async fn handle_meta_discover(
    state: &AppState,
    auth: &McpAuthContext,
    arguments: &serde_json::Value,
    request_id: Option<serde_json::Value>,
) -> Response {
    let query = arguments.get("query").and_then(|q| q.as_str());
    let category = arguments.get("category").and_then(|c| c.as_str());

    let result = if auth.is_api_key && !auth.allow_all_services {
        mcp_service::discover_services_with_scope(
            &state.db,
            &auth.user_id,
            query,
            category,
            Some(&auth.allowed_service_ids),
        )
        .await
    } else {
        mcp_service::discover_services(&state.db, &auth.user_id, query, category).await
    };
    match result {
        Ok(result) => {
            let text = serde_json::to_string_pretty(&result).unwrap_or_default();
            tool_result(request_id, &text, false)
        }
        Err(e) => {
            tracing::error!("Failed to discover services: {e}");
            tool_result(request_id, "Failed to discover services", true)
        }
    }
}

/// Refusal for a restricted caller asking to connect a service outside its
/// grant. Only a plain OAuth app's access is the user's consent, which they
/// change by revoking the app and reconnecting; API keys, the relay tokens
/// that inherit an agent key's allowlist, delegated tokens and service
/// accounts are managed elsewhere.
fn restricted_connect_refusal(auth: &McpAuthContext, frontend_url: &str) -> String {
    if auth.auth_method != AuthMethod::AccessToken || auth.api_key_id.is_some() {
        return "API key does not have access to this service".to_string();
    }
    let consents_url = format!("{}/settings/consents", frontend_url.trim_end_matches('/'));
    serde_json::json!({
        "error": "service_not_granted",
        "message": "The user's NyxID sign-in for this app does not include this service.",
        "instructions": format!(
            "Ask the user to open {consents_url}, revoke this app, then reconnect it and choose the services to share (or all services)."
        ),
        "manage_access_url": consents_url,
    })
    .to_string()
}

async fn handle_meta_connect(
    state: &AppState,
    auth: &McpAuthContext,
    session_id: Option<&str>,
    arguments: &serde_json::Value,
    request_id: Option<serde_json::Value>,
    client_accepts_sse: bool,
) -> Response {
    use crate::services::assistant_connection_service as assistant_connect;
    // Slugs and assistant chat keys resolve through the visibility-checked
    // catalog resolver. Other callers naming a service_id keep the original
    // contract (UUID format, scope check, messages) unchanged.
    let slug = arguments["service_slug"].as_str();
    let resolved = if slug.is_some() || auth.chat.is_some() {
        Some(
            crate::services::assistant_connection_service::resolve_catalog(
                &state.db,
                &auth.user_id,
                arguments["service_id"].as_str(),
                slug,
            )
            .await,
        )
    } else {
        None
    };
    if let Some(chat) = auth.chat.as_ref()
        && !chat.access_request_allowed()
    {
        let target = arguments
            .get("service_id")
            .and_then(|v| v.as_str())
            .filter(|id| uuid::Uuid::parse_str(id).is_ok());
        if chat.involved() || chat.guest {
            crate::services::assistant_acknowledgement_service::audit_access_request_denied(
                &state.db,
                chat,
                target,
                "connect_service",
            )
            .await;
        } else {
            crate::services::assistant_acknowledgement_service::audit_missing_access(
                &state.db,
                chat,
                target,
                "connect_service",
            )
            .await;
        }
        let mut refusal = if chat.guest {
            crate::services::assistant_acknowledgement_service::access_request_denied()
        } else {
            crate::services::assistant_access_policy::with_frontend(
                crate::services::assistant_access_policy::connect_refusal(chat),
                &state.config.frontend_url,
            )
        };
        if !chat.guest
            && let Some(Ok(catalog)) = resolved.as_ref()
        {
            refusal["catalog_service_id"] = serde_json::json!(catalog.id);
            refusal["service_slug"] = serde_json::json!(catalog.slug);
            // A denied specialist never gains inventory authority through
            // connect. Show only connections already in its effective grants.
            // The effective scope can also contain platform catalog IDs;
            // ServiceSelection matches UserService._id, never catalog authority.
            let existing = match assistant_connect::existing_connections(
                &state.db,
                &auth.user_id,
                catalog,
                (!auth.allow_all_services).then_some(auth.allowed_service_ids.as_slice()),
            )
            .await
            {
                Ok(existing) => existing,
                Err(error) => return app_error_to_rpc(request_id, &error),
            };
            existing.attach(&mut refusal);
            match assistant_connect::hosted_connect_ready(&state.db, catalog).await {
                Ok(Ok(())) if assistant_connect::personal_hosted_connect(catalog) => {
                    refusal["connect_own"] = serde_json::json!({"supported": true});
                    refusal["instructions"] = serde_json::json!(
                        "Mention existing connections in one short line. Specialists cannot mint connect links: ask the owner to have NyxBot send one for this service, then grant this specialist access separately. Never ask whether to proceed, suggest reusing an existing connection instead, or substitute a page link. No link or access request was created."
                    );
                }
                Ok(readiness) => {
                    let reason = readiness.err().unwrap_or("no_separate_account");
                    refusal["connect_own"] = serde_json::json!({"supported":false,"reason":reason});
                    refusal["instructions"] =
                        serde_json::json!(assistant_connect::unavailable_instructions(reason));
                }
                Err(error) => return app_error_to_rpc(request_id, &error),
            }
        }
        return tool_result(request_id, &refusal.to_string(), true);
    }
    if auth.chat.is_some() && arguments.get("credential").is_some() {
        return tool_result(
            request_id,
            &serde_json::json!({
                "error": "credential_entry_excluded",
                "instructions": "Enter credentials in the NyxID UI, never in chat.",
            })
            .to_string(),
            true,
        );
    }
    let catalog = match resolved {
        Some(Ok(catalog)) => Some(catalog),
        Some(Err(error)) => return tool_result(request_id, &error.public_message(), true),
        None => None,
    };
    let service_id = match catalog.as_ref() {
        Some(catalog) => catalog.id.as_str(),
        None => match arguments.get("service_id").and_then(|s| s.as_str()) {
            Some(id) if uuid::Uuid::try_parse(id).is_ok() => id,
            Some(_) => return tool_result(request_id, "Invalid service_id format", true),
            None => return tool_result(request_id, "service_id is required", true),
        },
    };

    // Scoped API keys can only connect services already in their allow-list.
    // An assistant chat key acts for its owner and only mints a hosted link the
    // owner completes in the UI, so it may connect any visible catalog service;
    // the new connection still needs its own card before the chat can use it.
    if auth.chat.is_none()
        && !auth.allow_all_services
        && !auth.allowed_service_ids.contains(&service_id.to_string())
    {
        return tool_result(
            request_id,
            &restricted_connect_refusal(auth, &state.config.frontend_url),
            true,
        );
    }

    let credential = arguments.get("credential").and_then(|c| c.as_str());
    let credential_label = arguments.get("credential_label").and_then(|l| l.as_str());
    let scopes = match mcp_service::parse_connect_scopes(arguments.get("scopes")) {
        Ok(scopes) => scopes,
        Err(error) => return tool_result(request_id, &error.public_message(), true),
    };

    if credential.is_none_or(|value| value.trim().is_empty()) {
        let rate_key = auth.api_key_id.as_deref().map_or_else(
            || format!("user:{}", auth.user_id),
            |id| format!("api-key:{id}"),
        );
        let admitted = match state
            .connect_link_create_limiter
            .check_shared(&rate_key)
            .await
        {
            Ok(admitted) => admitted,
            Err(error) => return app_error_to_rpc(request_id.clone(), &error),
        };
        if !admitted {
            return tool_result(
                request_id,
                &crate::errors::AppError::ConnectLinkRateLimited.to_string(),
                true,
            );
        }
    }

    let use_platform_key = arguments
        .get("use_platform_key")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let existing = if auth.chat.is_some() {
        let Some(catalog) = catalog.as_ref() else {
            return tool_result(
                request_id,
                "Catalog entry is required for chat connection setup",
                true,
            );
        };
        match assistant_connect::existing_connections(&state.db, &auth.user_id, catalog, None).await
        {
            Ok(existing) => Some(existing),
            Err(error) => return app_error_to_rpc(request_id, &error),
        }
    } else {
        None
    };
    // Keep external MCP responses and their legacy routing byte-for-byte.
    let personal_hosted = catalog.as_ref().filter(|catalog| {
        auth.chat.is_some()
            && !use_platform_key
            && assistant_connect::personal_hosted_connect(catalog)
    });
    if let Some(catalog) = catalog
        .as_ref()
        .filter(|_| auth.chat.is_some() && !use_platform_key)
    {
        let readiness = match assistant_connect::hosted_connect_ready(&state.db, catalog).await {
            Ok(readiness) => readiness,
            Err(error) => return app_error_to_rpc(request_id, &error),
        };
        if let Err(reason) = readiness {
            let mut result = serde_json::json!({"error":"connect_unavailable", "reason":reason,
                "catalog_service_id":catalog.id, "service_slug":catalog.slug,
                "instructions":assistant_connect::unavailable_instructions(reason)});
            if let Some(existing) = &existing {
                existing.attach(&mut result);
            }
            return tool_result(request_id, &result.to_string(), true);
        }
    }
    let connected = if let (Some(catalog), Some(chat)) = (personal_hosted, auth.chat.as_ref()) {
        crate::services::assistant_connection_service::hosted(
            &state.db,
            chat,
            catalog,
            &state.config.frontend_url,
            false,
            credential_label,
            auth.api_key_name.as_deref(),
            &scopes,
            state.cli_pairing_hmac_key.as_slice(),
        )
        .await
    } else {
        mcp_service::connect_service_with_binding(
            &state.db,
            &state.encryption_keys,
            state.node_ws_manager.as_ref(),
            &auth.user_id,
            service_id,
            credential,
            credential_label,
            &state.config.frontend_url,
            auth.api_key_name.as_deref(),
            &scopes,
            use_platform_key,
        )
        .await
    };
    match connected {
        Ok(mut result) => {
            if let Some(existing) = &existing {
                existing.attach(&mut result);
            }
            if result.get("status").and_then(|value| value.as_str()) == Some("pending_connection") {
                // A chat resumes by itself when the user finishes the link.
                if let (Some(chat), Some(link_id)) = (
                    auth.chat.as_ref(),
                    result
                        .get("connect_link_id")
                        .and_then(|value| value.as_str())
                        .map(str::to_owned),
                ) {
                    match super::nyxbot::watch_connect_link(
                        &state.db,
                        &chat.user_id,
                        &chat.conversation_id,
                        &link_id,
                        crate::services::nyxbot_watch_service::ReportProvenance::from_chat(chat),
                    )
                    .await
                    {
                        Ok(()) => {
                            result["note"] = serde_json::json!(
                                "Give the user the link and end your turn. Do not ask them to \
                                reply when done: NyxID resumes this conversation as soon as \
                                they finish."
                            );
                        }
                        Err(error) => {
                            tracing::debug!(%error, "Connect link watch not recorded");
                        }
                    }
                }
                audit_service::log_async(
                    state.db.clone(),
                    Some(auth.user_id.clone()),
                    "connect_link_created".to_string(),
                    Some(serde_json::json!({
                        "connect_link_id": result.get("connect_link_id"),
                        "service_id": service_id,
                        "service_slug": result.get("service_slug"),
                        "scopes": result.get("scopes"),
                    })),
                    auth.ip_address.clone(),
                    auth.user_agent.clone(),
                    auth.api_key_id.clone(),
                    auth.api_key_name.clone(),
                );
                let text = serde_json::to_string_pretty(&result).unwrap_or_default();
                return tool_result(request_id, &text, false);
            }
            // Activate the newly connected service. Stateless (API-key,
            // no session) callers skip activation tracking.
            let activation_id = if auth.chat.is_some() {
                result["service_id"].as_str().unwrap_or(service_id)
            } else {
                service_id
            };
            let changed = match session_id {
                Some(sid) => {
                    match state
                        .mcp_sessions
                        .activate_services_and_notify(
                            sid,
                            &[activation_id.to_string()],
                            tools_list_changed_notification(),
                        )
                        .await
                    {
                        Ok(changed) => changed,
                        Err(error) => {
                            tracing::error!(%error, "Failed to persist MCP service activation");
                            return rpc_error(request_id, -32603, "Internal error");
                        }
                    }
                }
                None => false,
            };

            audit_service::log_async(
                state.db.clone(),
                Some(auth.user_id.clone()),
                "mcp_connect_service".to_string(),
                Some(serde_json::json!({ "service_id": service_id })),
                auth.ip_address.clone(),
                auth.user_agent.clone(),
                auth.api_key_id.clone(),
                auth.api_key_name.clone(),
            );

            // Construct response directly with activation note (no mutation)
            let mut response_json = serde_json::json!({
                "status": result.get("status").and_then(|v| v.as_str()).unwrap_or("connected"),
                "service_name": result.get("service_name").and_then(|v| v.as_str()).unwrap_or(""),
                "connected_at": result.get("connected_at").and_then(|v| v.as_str()).unwrap_or(""),
                "note": "Service tools are now available. Your tool list has been updated.",
            });
            if let Some(verification) = result
                .get("credential_verification")
                .filter(|v| !v.is_null())
            {
                response_json["credential_verification"] = verification.clone();
                response_json["note"] = serde_json::json!(
                    "Credential saved, not verified. Tools are listed, but provider authentication has not been checked."
                );
            }
            if let Some(existing) = &existing {
                existing.attach(&mut response_json);
                for field in ["service_id", "service_slug"] {
                    if let Some(value) = result.get(field) {
                        response_json[field] = value.clone();
                    }
                }
                response_json["instructions"] = serde_json::json!(
                    "The requested connection was created. Mention existing connections in one short line; do not suggest reusing one instead or substitute a page link."
                );
            }
            let text = serde_json::to_string_pretty(&response_json).unwrap_or_default();

            // Embed notification inline for SSE-capable clients
            if changed && client_accepts_sse {
                tool_result_with_notifications(
                    request_id,
                    &text,
                    false,
                    vec![serde_json::json!({
                        "jsonrpc": JSONRPC_VERSION,
                        "method": "notifications/tools/list_changed",
                    })],
                )
            } else {
                tool_result(request_id, &text, false)
            }
        }
        Err(e) => {
            // Only the legacy connector's active-connection conflict means
            // there is no separate account to add. Preserve other failures.
            if !use_platform_key
                && personal_hosted.is_none()
                && matches!(&e, crate::errors::AppError::Conflict(message) if message == "Already connected to this service")
                && let Some(existing) = &existing
            {
                let mut result = serde_json::json!({
                    "status": "already_connected",
                    "catalog_service_id": service_id,
                    "instructions": "There is no separate account to add for this service. Say it is already connected in one short line, mentioning existing connection facts when present. Do not ask whether to proceed, suggest reusing a connection instead, or substitute a page link.",
                });
                if let Some(catalog) = &catalog {
                    result["service_slug"] = serde_json::json!(catalog.slug);
                }
                existing.attach(&mut result);
                return tool_result(request_id, &result.to_string(), false);
            }
            tracing::warn!("connect_service failed: {e}");
            let msg = match &e {
                crate::errors::AppError::Internal(_)
                | crate::errors::AppError::DatabaseError(_) => {
                    "Failed to connect to service".to_string()
                }
                other => other.to_string(),
            };
            if let Some(existing) = &existing {
                let mut result = serde_json::json!({"error":"connect_failed", "reason":e.error_key(),
                    "message":msg, "instructions":"Explain this connection failure plainly and mention existing connections in one short line. Do not ask whether to proceed, suggest reusing an existing connection instead, or substitute a page link."});
                existing.attach(&mut result);
                return tool_result(request_id, &result.to_string(), true);
            }
            tool_result(request_id, &msg, true)
        }
    }
}

async fn handle_wait_for_connection(
    state: &AppState,
    auth: &McpAuthContext,
    session_id: Option<&str>,
    arguments: &serde_json::Value,
    request_id: Option<serde_json::Value>,
    client_accepts_sse: bool,
) -> Response {
    let link_id = match arguments
        .get("connect_link_id")
        .and_then(serde_json::Value::as_str)
    {
        Some(id) if uuid::Uuid::try_parse(id).is_ok() => id,
        Some(_) => return tool_result(request_id, "Invalid connect_link_id format", true),
        None => return tool_result(request_id, "connect_link_id is required", true),
    };
    let timeout_secs = arguments
        .get("timeout_secs")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(30)
        .clamp(1, connect_link_service::MAX_WAIT_SECS);

    match connect_link_service::wait_for_status(&state.db, &auth.user_id, link_id, timeout_secs)
        .await
    {
        Ok(view) => {
            connect_link_service::dispatch_terminal_webhook_if_needed(
                &state.db,
                &state.developer_webhook_dispatcher,
                &view.link.id,
            )
            .await;
            let status = match view.link.status {
                crate::models::connect_link::ConnectLinkStatus::Pending => "pending",
                crate::models::connect_link::ConnectLinkStatus::Completed => "completed",
                crate::models::connect_link::ConnectLinkStatus::Expired => "expired",
                crate::models::connect_link::ConnectLinkStatus::Cancelled => "cancelled",
            };
            let changed = if status == "completed" {
                if let Some(sid) = session_id {
                    match state
                        .mcp_sessions
                        .activate_services_and_notify(
                            sid,
                            std::slice::from_ref(&view.link.service_id),
                            tools_list_changed_notification(),
                        )
                        .await
                    {
                        Ok(changed) => changed,
                        Err(error) => {
                            tracing::error!(%error, "Failed to persist MCP service activation");
                            return rpc_error(request_id, -32603, "Internal error");
                        }
                    }
                } else {
                    false
                }
            } else {
                false
            };
            let result = serde_json::json!({
                "status": status,
                "connect_link_id": view.link.id,
                "service_slug": view.completed_service_slug,
                "service_id": view.link.service_id,
                "scopes": view.link.scopes,
                "expires_at": view.link.expires_at.to_rfc3339(),
                "last_error": (status == "pending")
                    .then(|| view.link.last_error.clone())
                    .flatten(),
                "instructions": if status == "completed" {
                    "Connection completed. Retry the original tool call."
                } else if status == "pending" {
                    "Connection is still pending. Surface the connect URL to the user and wait again."
                } else {
                    "This connect link can no longer be used. Create a new one with nyx__connect_service."
                },
            });
            let text = serde_json::to_string_pretty(&result).unwrap_or_default();
            if changed && client_accepts_sse {
                tool_result_with_notifications(
                    request_id,
                    &text,
                    false,
                    vec![serde_json::json!({
                        "jsonrpc": JSONRPC_VERSION,
                        "method": "notifications/tools/list_changed",
                    })],
                )
            } else {
                tool_result(request_id, &text, false)
            }
        }
        Err(error) => {
            tracing::warn!(connect_link_id = link_id, %error, "wait_for_connection failed");
            let message = match error {
                crate::errors::AppError::Internal(_)
                | crate::errors::AppError::DatabaseError(_) => {
                    "Failed to check connection status".to_string()
                }
                other => other.to_string(),
            };
            tool_result(request_id, &message, true)
        }
    }
}

// ---------------------------------------------------------------------------
// SSH meta-tool dispatch helpers
// ---------------------------------------------------------------------------

/// `nyx__ssh_exec` -- execute a command on a remote SSH service.
async fn handle_mcp_ssh_exec(
    state: &AppState,
    auth: &McpAuthContext,
    arguments: &serde_json::Value,
    request_id: Option<serde_json::Value>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> Response {
    let service_ref = match arguments.get("service").and_then(|s| s.as_str()) {
        Some(s) if !s.is_empty() => s,
        _ => return tool_result(request_id, "\"service\" is required (slug or ID)", true),
    };

    let command = match arguments.get("command").and_then(|c| c.as_str()) {
        Some(c) if !c.is_empty() => c,
        _ => return tool_result(request_id, "\"command\" is required", true),
    };

    let principal = arguments
        .get("principal")
        .and_then(|p| p.as_str())
        .unwrap_or("");

    let timeout_secs = arguments
        .get("timeout_secs")
        .and_then(|t| t.as_u64())
        .unwrap_or(30)
        .min(300) as u32;

    let connection = if auth.chat.is_some() {
        match crate::services::assistant_native_execution::ssh_connection(
            state,
            &auth.user_id,
            service_ref,
        )
        .await
        {
            Ok(row) => row,
            Err(error) => return tool_result(request_id, &error.public_message(), true),
        }
    } else {
        let id = match resolve_ssh_service_id(&state.db, &auth.user_id, service_ref).await {
            Ok(id) => id,
            Err(error) => return tool_result(request_id, &error, true),
        };
        match user_service_service::find_by_catalog_service_id(&state.db, &auth.user_id, &id).await
        {
            Ok(Some(row)) => row,
            Ok(None) => return tool_result(request_id, "SSH service unavailable", true),
            Err(error) => return tool_result(request_id, &error.public_message(), true),
        }
    };
    let Some(service_id) = connection.catalog_service_id.clone() else {
        return tool_result(request_id, "SSH catalog configuration required", true);
    };
    // Get SSH config
    let ssh_svc = match ssh_service::get_ssh_service(&state.db, &service_id).await {
        Ok(svc) => svc,
        Err(e) => {
            return tool_result(
                request_id,
                &format!("SSH service error: {}", e.public_message()),
                true,
            );
        }
    };

    if auth.chat.is_some()
        && connection.ssh_auth_mode != crate::models::ssh_auth_mode::SshAuthMode::Cert
    {
        return tool_result(
            request_id,
            "This MCP SSH adapter requires an exact certificate-mode connection; use the SSH exec API for node-key mode",
            true,
        );
    }

    if !ssh_svc.certificate_auth_enabled {
        return tool_result(
            request_id,
            "SSH certificate auth is not enabled for this service",
            true,
        );
    }

    // Resolve principal: use provided or pick first allowed
    let resolved_principal = if principal.is_empty() {
        match ssh_svc.allowed_principals.first() {
            Some(p) => p.clone(),
            None => {
                return tool_result(
                    request_id,
                    "No allowed principals configured and none provided",
                    true,
                );
            }
        }
    } else {
        principal.to_string()
    };

    if !ssh_svc
        .allowed_principals
        .iter()
        .any(|p| p == &resolved_principal)
    {
        return tool_result(
            request_id,
            &format!(
                "Principal '{}' is not allowed. Available: {}",
                resolved_principal,
                ssh_svc.allowed_principals.join(", ")
            ),
            true,
        );
    }

    let service = match fetch_service(state, &service_id).await {
        Ok(service) => service,
        Err(e) => {
            return tool_result(
                request_id,
                &format!("SSH service error: {}", e.public_message()),
                true,
            );
        }
    };
    let operation = operation_descriptor::build_ssh_descriptor(
        operation_descriptor::SshOperationKind::Exec,
        Some(command),
    );
    let approval_auto = match authorize_mcp_operation(
        state,
        auth,
        crate::services::mcp_approval::McpApprovalTarget {
            connection_id: Some(connection.id.clone()),
            service_id: service_id.clone(),
            service_name: service.name.clone(),
            service_slug: service.slug.clone(),
            service_owner_user_id: connection.user_id.clone(),
            // SSH services are not auto-provisioned.
            is_auto_connected: false,
        },
        &operation,
        request_id.clone(),
        None,
    )
    .await
    {
        Ok(auto) => auto,
        Err(resp) => return resp,
    };

    // Build the request body and call the SSH exec endpoint internally
    let body = super::ssh_exec::SshExecRequest {
        command: command.to_string(),
        principal: resolved_principal.clone(),
        timeout_secs,
    };

    if let Err(error) = super::ssh_exec::check_dangerous_command(command) {
        return tool_result(request_id, &error.public_message(), true);
    }
    let decision=match crate::services::assistant_native_execution::ssh_gate(state,auth.chat.as_ref(),&connection,&ssh_svc,
        &serde_json::json!({"command":command,"principal":resolved_principal,"timeout_secs":timeout_secs,
            "acknowledgement_id":arguments.get("acknowledgement_id")})).await {
        Ok(value)=>value,Err(error)=>return tool_result(request_id,&error.public_message(),true),
    };
    if let Some(refusal) = decision.refusal {
        return tool_result(request_id, &refusal.to_string(), true);
    }
    let concurrency = match crate::services::service_concurrency_service::acquire_policy(
        &state.db,
        service.concurrency_policy.as_ref(),
        &auth.user_id,
    )
    .await
    {
        Ok(lease) => lease,
        Err(error) => return app_error_to_rpc(request_id, &error),
    };

    // Native SSH has a separate dispatcher from HTTP-backed catalog tools.
    let execution = Box::pin(execute_ssh_command_internal(
        state,
        auth,
        &service_id,
        &ssh_svc,
        &body,
        SshCommandAdmission {
            connection: &connection,
            admission: decision.admission.as_ref(),
        },
        billing_egress_permit,
    ));
    let result = match &concurrency {
        Some(lease) => lease.run(execution).await,
        None => execution.await,
    };

    let response = match result {
        Ok(response) => {
            if response.exit_code == 0
                && !response.timed_out
                && approval_auto.is_none()
                && let (Some(chat), Some(admission)) =
                    (auth.chat.as_ref(), decision.admission.as_ref())
            {
                admission.receipt(&state.db, chat, decision.automatic).await;
            }
            let response_json = serde_json::json!({
                "exit_code": response.exit_code,
                "stdout": response.stdout,
                "stderr": response.stderr,
                "duration_ms": response.duration_ms,
                "timed_out": response.timed_out,
                "service_id": service_id,
                "principal": resolved_principal,
            });
            let text = serde_json::to_string_pretty(&response_json).unwrap_or_default();
            let is_error = response.exit_code != 0;
            let mut result = tool_result(request_id, &text, is_error);
            if !is_error && let Some(auto) = approval_auto {
                result
                    .extensions_mut()
                    .insert(AutomaticServiceApprovalReceipt {
                        auto,
                        summary: format!("{} on {}", operation.operation_summary(), service.name),
                    });
            }
            result
        }
        Err(crate::errors::AppError::ServiceConcurrencyLimited) => {
            return concurrency_limited_response(request_id);
        }
        Err(e) => tool_result(
            request_id,
            &format!("SSH exec failed: {}", e.public_message()),
            true,
        ),
    };
    match concurrency {
        Some(lease) => lease.hold_response(response),
        None => response,
    }
}

/// `nyx__ssh_list_services` -- list available SSH services.
async fn handle_mcp_ssh_list(
    state: &AppState,
    auth: &McpAuthContext,
    request_id: Option<serde_json::Value>,
) -> Response {
    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
    };
    use futures::TryStreamExt;
    use std::collections::HashMap;

    let user_services =
        match user_service_service::list_user_services(&state.db, &auth.user_id).await {
            Ok(services) => services
                .into_iter()
                .filter(|svc| svc.service_type == "ssh")
                .collect::<Vec<_>>(),
            Err(e) => {
                tracing::error!("Failed to query user SSH services: {e}");
                return tool_result(request_id, "Failed to list SSH services", true);
            }
        };

    let downstream_service_ids: Vec<String> = user_services
        .iter()
        .filter_map(|svc| svc.catalog_service_id.clone())
        .collect();
    let downstream_services: Vec<DownstreamService> = if downstream_service_ids.is_empty() {
        Vec::new()
    } else {
        match state
            .db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find(doc! {
                "_id": { "$in": &downstream_service_ids },
                "is_active": true,
                "service_type": "ssh",
            })
            .await
        {
            Ok(cursor) => match cursor.try_collect().await {
                Ok(svcs) => svcs,
                Err(e) => {
                    tracing::error!("Failed to query SSH services: {e}");
                    return tool_result(request_id, "Failed to list SSH services", true);
                }
            },
            Err(e) => {
                tracing::error!("Failed to query SSH services: {e}");
                return tool_result(request_id, "Failed to list SSH services", true);
            }
        }
    };
    let downstream_by_id: HashMap<&str, &DownstreamService> = downstream_services
        .iter()
        .map(|svc| (svc.id.as_str(), svc))
        .collect();

    let results: Vec<serde_json::Value> = user_services
        .iter()
        .filter_map(|svc| {
            let downstream_service = svc
                .catalog_service_id
                .as_deref()
                .and_then(|id| downstream_by_id.get(id).copied())?;
            let ssh = downstream_service.ssh_config.as_ref()?;
            Some(serde_json::json!({
                "service_id": downstream_service.id,
                "name": downstream_service.name,
                // User-facing SSH slugs live on `UserService`. The backing
                // `DownstreamService.slug` is internal for new rows.
                "slug": svc.slug,
                "description": downstream_service.description,
                "host": ssh.host,
                "port": ssh.port,
                "certificate_auth_enabled": ssh.certificate_auth_enabled,
                "allowed_principals": ssh.allowed_principals,
            }))
        })
        .collect();

    let count = results.len();
    let response_json = serde_json::json!({
        "services": results,
        "count": count,
    });
    let text = serde_json::to_string_pretty(&response_json).unwrap_or_default();

    audit_service::log_async(
        state.db.clone(),
        Some(auth.user_id.clone()),
        "mcp_ssh_list_services".to_string(),
        Some(serde_json::json!({ "count": count })),
        auth.ip_address.clone(),
        auth.user_agent.clone(),
        auth.api_key_id.clone(),
        auth.api_key_name.clone(),
    );

    tool_result(request_id, &text, false)
}

/// Resolve slug refs through the caller's `UserService` so SSH backing
/// `DownstreamService.slug` can stay internal without cross-user lookups.
async fn resolve_ssh_service_id(
    db: &mongodb::Database,
    user_id: &str,
    service_ref: &str,
) -> Result<String, String> {
    // Try UUID parse first
    if uuid::Uuid::try_parse(service_ref).is_ok() {
        let user_service =
            user_service_service::find_by_catalog_service_id(db, user_id, service_ref)
                .await
                .map_err(|e| format!("Service lookup failed: {}", e.public_message()))?
                .ok_or_else(|| format!("SSH service not found: {service_ref}"))?;

        if user_service.service_type != "ssh" {
            return Err(format!("SSH service not found: {service_ref}"));
        }

        return Ok(service_ref.to_string());
    }

    let service = user_service_service::find_by_slug(db, user_id, service_ref)
        .await
        .map_err(|e| format!("Service lookup failed: {}", e.public_message()))?
        .ok_or_else(|| format!("SSH service not found: {service_ref}"))?;

    if service.service_type != "ssh" {
        return Err(format!("SSH service not found: {service_ref}"));
    }

    service
        .catalog_service_id
        .ok_or_else(|| format!("SSH service not found: {service_ref}"))
}

/// Internal SSH command execution (reusable by REST handler and MCP handler).
/// Routes through the node agent for execution.
struct SshCommandAdmission<'a> {
    connection: &'a crate::models::user_service::UserService,
    admission: Option<&'a crate::services::assistant_service_execution::Admission>,
}

async fn execute_ssh_command_internal(
    state: &AppState,
    auth: &McpAuthContext,
    service_id: &str,
    ssh_svc: &crate::models::downstream_service::SshServiceConfig,
    body: &super::ssh_exec::SshExecRequest,
    execution: SshCommandAdmission<'_>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
) -> Result<super::ssh_exec::SshExecResponse, crate::errors::AppError> {
    use crate::errors::AppError;
    use crate::models::service_billing::{BillingMetric, PlatformUsage};
    use crate::models::usage_meter::CredentialClass;
    use crate::services::node_service;

    let SshCommandAdmission {
        connection,
        admission,
    } = execution;
    let user_id = auth.user_id.as_str();

    let principal = body.principal.trim();
    let command = body.command.trim();
    let timeout_secs = body.timeout_secs.clamp(1, 300);

    // Validate command
    if command.is_empty() {
        return Err(AppError::ValidationError(
            "command must not be empty".to_string(),
        ));
    }
    if command.len() > 8192 {
        return Err(AppError::ValidationError(
            "command must not exceed 8192 characters".to_string(),
        ));
    }
    super::ssh_exec::check_dangerous_command(command)?;

    // Require a node agent for SSH execution
    let node_route = Box::pin(crate::services::node_routing_service::resolve_ssh_route(
        &state.db,
        user_id,
        service_id,
        &state.node_ws_manager,
        auth.chat.as_ref().map(|_| connection),
        (!auth.allow_all_nodes).then_some(auth.allowed_node_ids.as_slice()),
    ))
    .await?
    .ok_or_else(crate::services::node_routing_service::unbound_ssh_exec)?;
    let user_service = connection.clone();
    let credential_class = CredentialClass::NodeManaged;
    let billing_owner = state
        .billing
        .owner_resolver()
        .resolve_for_ordinary_execution(
            auth.billing_principal_user_id(),
            &user_service.user_id,
            credential_class,
        )
        .await?;
    let node_intent = if node_route.fallback_node_ids.is_empty() {
        crate::services::billing::NodeIntent::Node
    } else {
        crate::services::billing::NodeIntent::NodeWithFallback
    };
    let billing_ctx = crate::services::billing::BillingRouteContext::new(
        crate::services::billing::BillingIngress::Mcp,
        uuid::Uuid::new_v4().to_string(),
        billing_owner.owner_id,
        user_id.to_string(),
        auth.api_key_id.clone(),
        Some(user_service.id),
        Some(service_id.to_string()),
        Some(user_service.slug),
        node_intent,
        "ssh".to_string(),
        credential_class,
        BillingMetric::Requests,
        None,
        false,
    );
    // Session limiting must precede billing admission.
    let session_guard = state.ssh_session_manager.try_acquire(user_id).await?;
    let metered = state
        .billing
        .open(&billing_ctx)
        .await?
        .with_hold_lease(&state.db);
    let request_len = command.len() as i64;

    // Generate ephemeral SSH credentials (key + cert as strings, no files)
    let ephemeral = super::ssh_web_terminal::generate_ephemeral_credentials(
        state, ssh_svc, service_id, user_id, principal, false,
    )
    .await?;

    // Execute via node agent with failover
    let all_node_ids: Vec<&str> = std::iter::once(node_route.node_id.as_str())
        .chain(node_route.fallback_node_ids.iter().map(|id| id.as_str()))
        .collect();

    let request_id = uuid::Uuid::new_v4().to_string();
    let mut last_error = None;

    let mut nodes = all_node_ids.iter().peekable();
    let mut retry = None;
    let mut waited = false;
    while let Some(node_id) = retry.take().or_else(|| nodes.next()) {
        if let Some(chat) = auth.chat.as_ref() {
            if !crate::services::node_routing_service::is_node_id_dispatchable(
                &state.db,
                node_id,
                &state.node_ws_manager,
            )
            .await?
            {
                continue;
            }
            match crate::services::assistant_native_execution::verify_ssh_node(
                state,
                chat,
                &connection.id,
                node_id,
            )
            .await
            {
                Ok(()) => {}
                Err(AppError::ApiKeyScopeForbidden(_)) => continue,
                Err(error) => {
                    state
                        .billing
                        .fail(&metered, "assistant_authority_changed")
                        .await?;
                    return Err(error);
                }
            }
        }
        let signing_secret = if state.config.node_hmac_signing_enabled {
            match node_service::get_node_signing_secret(
                &state.db,
                state.encryption_keys.as_ref(),
                node_id,
            )
            .await
            {
                Ok(secret) => Some(secret),
                Err(error) => {
                    tracing::warn!(
                        service_id = %service_id,
                        node_id = %node_id,
                        error = %error,
                        "MCP SSH exec node signing secret resolution failed"
                    );
                    last_error = Some(format!("Signing secret error: {}", error.public_message()));
                    continue;
                }
            }
        } else {
            None
        };

        state.billing.mark_forwarded(&metered).await?;
        if let Some(admission) = admission {
            let validation = async {
                admission
                    .revalidate(&state.db, &connection.id, None)
                    .await?;
                crate::services::assistant_native_execution::verify_ssh_node(
                    state,
                    auth.chat.as_ref().ok_or(AppError::AssistantTurnRequired)?,
                    &connection.id,
                    node_id,
                )
                .await
            }
            .await;
            if let Err(error) = validation {
                state
                    .billing
                    .reject_before_send(&metered, "assistant_authority_changed", false)
                    .await?;
                return Err(error);
            }
        }
        match session_guard
            .run_until_lost(state.node_dispatch.exec_ssh_command(
                node_id,
                crate::services::node_ws_manager::NodeSshExecRequest {
                    request_id: request_id.clone(),
                    host: ssh_svc.host.clone(),
                    port: ssh_svc.port,
                    principal: principal.to_string(),
                    private_key_pem: ephemeral.private_key_pem.clone(),
                    certificate_openssh: ephemeral.certificate_openssh.clone(),
                    command: command.to_string(),
                    timeout_secs,
                },
                signing_secret.as_ref().map(|s| s.as_slice()),
                billing_egress_permit,
            ))
            .await
        {
            Ok(result) => {
                state
                    .billing
                    .settle(
                        &metered,
                        PlatformUsage::single_request(
                            request_len + result.stdout.len() as i64 + result.stderr.len() as i64,
                        ),
                        None,
                        None,
                    )
                    .await?;
                let _ = &session_guard;
                drop(session_guard);

                let response = super::ssh_exec::SshExecResponse {
                    exit_code: result.exit_code,
                    stdout: super::ssh_exec::truncate_output(result.stdout.as_bytes()),
                    stderr: super::ssh_exec::truncate_output(result.stderr.as_bytes()),
                    duration_ms: result.duration_ms,
                    timed_out: result.timed_out,
                };

                // Audit log -- attribute API key when acting as an agent.
                audit_service::log_async(
                    state.db.clone(),
                    Some(auth.user_id.clone()),
                    "ssh_exec_command".to_string(),
                    Some(serde_json::json!({
                        "service_id": service_id,
                        "principal": principal,
                        "command": super::ssh_exec::redact_command_for_audit(command),
                        "exit_code": response.exit_code,
                        "duration_ms": response.duration_ms,
                        "timed_out": response.timed_out,
                        "via": "mcp",
                        "routed_via": "node",
                        "node_id": node_id,
                    })),
                    auth.ip_address.clone(),
                    auth.user_agent.clone(),
                    auth.api_key_id.clone(),
                    auth.api_key_name.clone(),
                );

                return Ok(response);
            }
            Err(failure) => {
                if matches!(failure.error, AppError::RateLimited) {
                    return Err(failure.error);
                }
                if !waited
                    && nodes.peek().is_none()
                    && let Some(handover) = &failure.handover
                    && handover
                        .wait(&state.db, &state.node_ws_manager, node_id)
                        .await
                {
                    retry = Some(node_id);
                    waited = true;
                    continue;
                }
                let dispatched = failure.dispatched;
                let error = failure.into_ssh_error();
                if dispatched {
                    state.billing.fail(&metered, "ssh_outcome_unknown").await?;
                    return Err(error);
                }
                tracing::warn!(
                    service_id = %service_id,
                    node_id = %node_id,
                    error = %error,
                    "MCP SSH exec via node failed, trying next"
                );
                last_error = Some(error.to_string());
            }
        }
    }

    let _ = &session_guard;
    drop(session_guard);

    Err(AppError::Internal(format!(
        "SSH exec failed on all nodes: {}",
        last_error.unwrap_or_else(|| "no nodes available".to_string()),
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::AppError;

    #[tokio::test]
    async fn initialized_notification_cannot_touch_another_users_session() {
        use axum::extract::ConnectInfo;
        use tower::ServiceExt;
        let db = crate::test_utils::connect_transaction_test_database("casa_mcp_touch_owner").await;
        let mut state = crate::test_utils::test_app_state(db.clone());
        state.mcp_sessions = std::sync::Arc::new(
            crate::models::mcp_session::McpSessionStore::with_db(db.clone()),
        );
        let owner = uuid::Uuid::new_v4().to_string();
        let stranger = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_many([
                crate::test_utils::test_user(&owner, crate::models::user::UserType::Person),
                crate::test_utils::test_user(&stranger, crate::models::user::UserType::Person),
            ])
            .await
            .unwrap();
        let login = crate::services::token_service::create_session_and_issue_tokens(
            &db,
            &state.config,
            &state.jwt_keys,
            &owner,
            None,
            None,
        )
        .await
        .unwrap();
        let other = crate::services::token_service::create_session_and_issue_tokens(
            &db,
            &state.config,
            &state.jwt_keys,
            &stranger,
            None,
            None,
        )
        .await
        .unwrap();
        let sid = state
            .mcp_sessions
            .create_with_parent_session(&owner, true, true, Some(&login.session_id))
            .await
            .unwrap()
            .unwrap();
        let records =
            db.collection::<bson::Document>(crate::models::mcp_session::MCP_SESSION_COLLECTION);
        let earlier =
            bson::DateTime::from_chrono(chrono::Utc::now() + chrono::Duration::seconds(60));
        records
            .update_one(
                doc! {"user_id":&owner},
                doc! {"$set":{"expires_at":earlier}},
            )
            .await
            .unwrap();
        for (token, allowed) in [(&other.access_token, false), (&login.access_token, true)] {
            let (_, router) = crate::routes::build_router_with_state(state.clone());
            let mut request = Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .header("mcp-session-id", &sid)
                .body(Body::from(
                    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                ))
                .unwrap();
            request.extensions_mut().insert(ConnectInfo(
                "127.0.0.1:41000".parse::<std::net::SocketAddr>().unwrap(),
            ));
            let response = router
                .with_state(state.clone())
                .oneshot(request)
                .await
                .unwrap();
            assert_eq!(response.status() == StatusCode::ACCEPTED, allowed);
            let row = records
                .find_one(doc! {"user_id":&owner})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(*row.get_datetime("expires_at").unwrap() > earlier, allowed);
        }
    }

    #[tokio::test]
    async fn internal_crypto_and_database_details_are_hidden_from_tool_results() {
        use axum::body::to_bytes;
        for error in [
            AppError::Internal("AES decryption failed: CASA_SECRET".into()),
            AppError::DatabaseError(mongodb::error::Error::custom(
                "CASA_SECRET database detail".to_owned(),
            )),
        ] {
            let response = tool_result(Some(serde_json::json!(1)), &error.public_message(), true);
            let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let text = String::from_utf8(body.to_vec()).unwrap();
            assert!(text.contains("An internal error occurred"), "{text}");
            assert!(
                !text.contains("CASA_SECRET")
                    && !text.contains("AES")
                    && !text.contains("database detail")
            );
            assert!(
                error.to_string().contains("CASA_SECRET"),
                "protected diagnostic remains available"
            );
        }
    }

    #[tokio::test]
    async fn approval_wait_surfaces_redact_internal_errors_in_mcp_results() {
        // Recipient and ConnectedWait failures share the check context; timeout,
        // channel and post-decision checks use their own public result surfaces.
        for context in [
            "Approval check failed: ",
            "Approval timeout lookup failed: ",
            "Approval channel lookup failed: ",
            "Approval check failed: ",
            "",
        ] {
            for error in [
                AppError::DatabaseError(mongodb::error::Error::custom(
                    "mongodb://user:SECRET_SENTINEL@internal-host token=SECRET_SENTINEL".to_owned(),
                )),
                AppError::Internal("AES transport SECRET_SENTINEL".into()),
            ] {
                let response = tool_result(
                    Some(serde_json::json!("approval-wait")),
                    &approval_wait_error(context, error),
                    true,
                );
                let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                let result: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(result["result"]["isError"], true);
                assert_eq!(result["id"], "approval-wait");
                let text = result["result"]["content"][0]["text"].as_str().unwrap();
                assert_eq!(text, format!("{context}An internal error occurred"));
                assert!(!text.contains("SECRET_SENTINEL") && !text.contains("internal-host"));
            }
        }
        assert_eq!(
            approval_wait_error(
                "Approval check failed: ",
                AppError::Forbidden("Review denied".into())
            ),
            "Approval check failed: Forbidden: Review denied",
        );
    }

    #[test]
    fn guest_turns_cannot_use_invocation_diagnostics() {
        assert!(!guest_tool_allowed("nyx__diagnose_invocation"));
        assert!(guest_tool_allowed("nyx__call_tool"));
        assert!(guest_tool_allowed("nyx__resource_get"));
    }

    #[tokio::test]
    async fn first_party_bearer_checks_active_user_and_mfa_with_one_user_read() {
        use axum::http::header;
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let reads = Arc::new(AtomicUsize::new(0));
        let recorded = reads.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && event.command.get_str("find").ok() == Some(USERS)
            {
                recorded.fetch_add(1, Ordering::SeqCst);
            }
        });
        let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
            "mcp_bearer_user_read",
            handler,
        )
        .await;
        let state = crate::test_utils::test_app_state(db.clone());
        let id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(
                &id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let tokens = crate::services::token_service::create_session_and_issue_tokens(
            &db,
            &state.config,
            &state.jwt_keys,
            &id,
            None,
            None,
        )
        .await
        .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", tokens.access_token).parse().unwrap(),
        );
        for (active, mfa_enabled, assured, allowed) in [
            (true, false, false, true),
            (false, false, false, false),
            (true, true, true, true),
            (false, true, true, false),
            (true, true, false, false),
        ] {
            db.collection::<User>(USERS)
                .update_one(
                    doc! {"_id": &id},
                    doc! {"$set": {"is_active": active, "mfa_enabled": mfa_enabled}},
                )
                .await
                .unwrap();
            db.collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
                .update_one(
                    doc! {"_id": &tokens.session_id},
                    doc! {"$set": {"mfa_assured": assured}},
                )
                .await
                .unwrap();
            reads.store(0, Ordering::SeqCst);
            let result = authenticate_mcp(&state, &headers, true).await;
            assert_eq!(result.is_ok(), allowed);
            if let Err(response) = result {
                assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            }
            assert_eq!(reads.load(Ordering::SeqCst), 1);
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn mfa_fallback_accepts_legacy_and_mobile_exempt_parent_without_rewriting_it() {
        let db = crate::test_utils::connect_transaction_test_database("existing_mcp_parents").await;
        let mut state = crate::test_utils::test_app_state(db.clone());
        state.mcp_sessions = std::sync::Arc::new(
            crate::models::mcp_session::McpSessionStore::with_db(db.clone()),
        );
        let id = uuid::Uuid::new_v4().to_string();
        let mut user = crate::test_utils::test_user(&id, crate::models::user::UserType::Person);
        user.mfa_enabled = true;
        db.collection::<User>(USERS).insert_one(user).await.unwrap();
        for legacy in [true, false] {
            let tokens = crate::services::token_service::create_mobile_social_tokens(
                &db,
                &state.config,
                &state.jwt_keys,
                &id,
                None,
                None,
                !legacy,
            )
            .await
            .unwrap();
            if legacy {
                db.collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
                    .update_one(
                        doc! {"_id": &tokens.session_id},
                        doc! {"$unset": {"mfa_assured": ""}},
                    )
                    .await
                    .unwrap();
            }
            let sid = state
                .mcp_sessions
                .create_with_parent_session(&id, true, true, Some(&tokens.session_id))
                .await
                .unwrap()
                .unwrap();
            let mut headers = HeaderMap::new();
            headers.insert("mcp-session-id", sid.parse().unwrap());
            for _ in 0..2 {
                assert!(authenticate_mcp(&state, &headers, true).await.is_ok());
            }
            headers.insert(
                axum::http::header::AUTHORIZATION,
                format!("Bearer {}", tokens.access_token).parse().unwrap(),
            );
            assert!(authenticate_mcp(&state, &headers, true).await.is_ok());
            let row = db
                .collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
                .find_one(doc! {"_id": &tokens.session_id})
                .await
                .unwrap()
                .unwrap();
            assert!(!row.get_bool("revoked").unwrap());
            if legacy {
                assert!(!row.contains_key("mfa_assured"));
            } else {
                assert_eq!(row.get_str("mfa_exemption").unwrap(), "mobile_rollout");
            }
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn non_mfa_fallback_survives_revoked_or_missing_parent() {
        let db = crate::test_utils::connect_transaction_test_database("non_mfa_mcp_parent").await;
        let mut state = crate::test_utils::test_app_state(db.clone());
        state.mcp_sessions = std::sync::Arc::new(
            crate::models::mcp_session::McpSessionStore::with_db(db.clone()),
        );
        let id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(
                &id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let parent = crate::services::token_service::create_session(&db, &id, None, None)
            .await
            .unwrap();
        let sid = state
            .mcp_sessions
            .create_with_parent_session(&id, true, true, Some(&parent.session_id))
            .await
            .unwrap()
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("mcp-session-id", sid.parse().unwrap());
        db.collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &parent.session_id},
                doc! {"$set": {"revoked": true}},
            )
            .await
            .unwrap();
        assert!(authenticate_mcp(&state, &headers, true).await.is_ok());
        db.collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
            .delete_one(doc! {"_id": &parent.session_id})
            .await
            .unwrap();
        assert!(authenticate_mcp(&state, &headers, true).await.is_ok());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn parentless_mfa_fallback_has_fixed_bound_and_single_atomic_rejection() {
        use crate::models::mcp_session::{
            MCP_SESSION_COLLECTION, MCP_SESSION_SLOT_COLLECTION, McpSessionStore,
        };
        Box::pin(async {
            use mongodb::event::{EventHandler, command::CommandEvent};
            use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
            let reads = Arc::new(AtomicUsize::new(0));
            let recorded = reads.clone();
            let handler = EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event
                    && event.command.get_str("find").ok() == Some(USERS) {
                    recorded.fetch_add(1, Ordering::SeqCst);
                }
            });
            let db = crate::test_utils::connect_transaction_test_database_with_command_handler("mcp_legacy_fixed_bound", handler).await;
            let mut state = crate::test_utils::test_app_state(db.clone());
            state.mcp_sessions = std::sync::Arc::new(McpSessionStore::with_db(db.clone()));
            let id = uuid::Uuid::new_v4().to_string();
            let mut user = crate::test_utils::test_user(&id, crate::models::user::UserType::Person);
            user.mfa_enabled = true;
            db.collection::<User>(USERS).insert_one(user).await.unwrap();
            for (mfa, age_offset, allowed) in [(true, -60, true), (true, 60, false), (false, 60, true)] {
                db.collection::<User>(USERS).update_one(doc! {"_id": &id}, doc! {"$set": {"mfa_enabled": mfa}}).await.unwrap();
                let sid = state.mcp_sessions.create_with_parent_session(&id, true, true, None).await.unwrap().unwrap();
                let created = chrono::Utc::now() - chrono::Duration::seconds(crate::services::token_service::SESSION_TTL_SECS + age_offset);
                db.collection::<bson::Document>(MCP_SESSION_COLLECTION).update_one(doc! {"_id": &sid},
                    doc! {"$set": {"created_at": bson::DateTime::from_chrono(created),
                        "last_active_at": bson::DateTime::now(),
                        "expires_at": bson::DateTime::from_chrono(chrono::Utc::now() + chrono::Duration::days(30))}}).await.unwrap();
                let notifications = db.collection::<bson::Document>(crate::models::mcp_notification::COLLECTION_NAME);
                notifications.insert_one(doc! {"_id": uuid::Uuid::new_v4().to_string(), "session_id": &sid}).await.unwrap();
                let snapshot = state.mcp_sessions.get_for_auth(&sid).await.unwrap().unwrap();
                let mut headers = HeaderMap::new(); headers.insert("mcp-session-id", sid.parse().unwrap());
                let (first, second) = tokio::join!(authenticate_mcp(&state, &headers, true), authenticate_mcp(&state, &headers, true));
                assert_eq!(first.is_ok(), allowed); assert_eq!(second.is_ok(), allowed);
                assert_eq!(authenticate_mcp(&state, &headers, true).await.is_ok(), allowed);
                assert_eq!(state.mcp_sessions.get_for_auth(&sid).await.unwrap().is_some(), allowed);
                let audit_count = db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                    .count_documents(doc! {"event_type": "mfa_unassured_session_rejected", "event_data.session_id": crate::services::mcp_session_storage::hash(&sid)}).await.unwrap();
                assert_eq!(audit_count, u64::from(!allowed));
                if !allowed {
                    // A second replica may already have loaded the deleted row.
                    assert!(crate::services::session_authority::mcp_fallback_assurance(&db, &sid, &snapshot).await.is_err());
                    assert_eq!(db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                        .count_documents(doc! {"event_type": "mfa_unassured_session_rejected", "event_data.session_id": crate::services::mcp_session_storage::hash(&sid)}).await.unwrap(), 1);
                    assert_eq!(db.collection::<bson::Document>(MCP_SESSION_SLOT_COLLECTION).count_documents(doc! {"session_id": &sid}).await.unwrap(), 0);
                    assert_eq!(notifications.count_documents(doc! {"session_id": &sid}).await.unwrap(), 0);
                }
            }
            // Adding fallback age enforcement must not add a user read to bearer auth.
            db.collection::<User>(USERS).update_one(doc! {"_id": &id},
                doc! {"$set": {"mfa_enabled": true}}).await.unwrap();
            let tokens = crate::services::token_service::create_session_and_issue_tokens(&db, &state.config, &state.jwt_keys, &id, None, None).await.unwrap();
            db.collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
                .update_one(doc! {"_id": &tokens.session_id},
                    doc! {"$set": {"mfa_assured": true}}).await.unwrap();
            let mut bearer = HeaderMap::new();
            bearer.insert(axum::http::header::AUTHORIZATION, format!("Bearer {}", tokens.access_token).parse().unwrap());
            reads.store(0, Ordering::SeqCst);
            assert!(authenticate_mcp(&state, &bearer, true).await.is_ok());
            assert_eq!(reads.load(Ordering::SeqCst), 1);
            let sid = state.mcp_sessions.create_with_parent_session(&id, true, true, None).await.unwrap().unwrap();
            let access = state.mcp_sessions.get_for_auth(&sid).await.unwrap().unwrap();
            // Inactive accounts fail before either fallback or derivation policy.
            db.collection::<User>(USERS).update_one(doc! {"_id": &id}, doc! {"$set": {"is_active": false}}).await.unwrap();
            assert!(matches!(crate::services::session_authority::mcp_fallback_assurance(&db, &sid, &access).await,
                Err(crate::errors::AppError::Unauthorized(message)) if message.contains("inactive")));
            db.drop().await.unwrap();
        }).await;
    }

    #[tokio::test]
    async fn mfa_fallback_requires_assurance_on_its_exact_live_parent() {
        use crate::services::token_service;
        let db = crate::test_utils::connect_transaction_test_database("mfa_mcp_parent").await;
        let mut state = crate::test_utils::test_app_state(db.clone());
        state.mcp_sessions = std::sync::Arc::new(
            crate::models::mcp_session::McpSessionStore::with_db(db.clone()),
        );
        let id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(crate::test_utils::test_user(
                &id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let parent = token_service::create_session(&db, &id, None, None)
            .await
            .unwrap();
        let unrelated = token_service::create_session_with_transaction_and_assurance(
            &db, &id, None, None, None, true,
        )
        .await
        .unwrap();
        for parent_id in [
            None,
            Some(parent.session_id.as_str()),
            Some(unrelated.session_id.as_str()),
        ] {
            let sid = state
                .mcp_sessions
                .create_with_parent_session(&id, true, true, parent_id)
                .await
                .unwrap()
                .unwrap();
            let mut headers = HeaderMap::new();
            headers.insert("mcp-session-id", sid.parse().unwrap());
            let auth = authenticate_mcp(&state, &headers, true).await.unwrap();
            assert_eq!(auth.parent_session_id.as_deref(), parent_id);
            db.collection::<User>(USERS)
                .update_one(doc! {"_id": &id}, doc! {"$set": {"mfa_enabled": true}})
                .await
                .unwrap();
            assert_eq!(
                authenticate_mcp(&state, &headers, true).await.is_ok(),
                parent_id.is_none() || parent_id == Some(unrelated.session_id.as_str())
            );
            if parent_id == Some(unrelated.session_id.as_str()) {
                db.collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
                    .update_one(doc! {"_id": parent_id}, doc! {"$set": {"revoked": true}})
                    .await
                    .unwrap();
                assert!(authenticate_mcp(&state, &headers, true).await.is_err());
            }
            db.collection::<User>(USERS)
                .update_one(doc! {"_id": &id}, doc! {"$set": {"mfa_enabled": false}})
                .await
                .unwrap();
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn public_credentials_never_resolve_ordinary_inventory_or_session_fallback() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        let commands =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::<mongodb::bson::Document>::new()));
        let recorded = commands.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event {
                recorded.lock().unwrap().push(event.command);
            }
        });
        let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
            "public_mcp_closed_auth",
            handler,
        )
        .await;
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Org,
            ))
            .await
            .unwrap();
        let key = crate::services::key_service::create_api_key(
            &db,
            &owner,
            "public fixture",
            "proxy",
            None,
            None,
            None,
            None,
            Some(false),
            Some(false),
            Some(false),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        db.collection::<mongodb::bson::Document>(crate::models::api_key::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&key.id},
                doc! {"$set":{"purpose":"public_nyxbot"}},
            )
            .await
            .unwrap();
        // A purpose marker alone has no trusted session/turn binding. Reject it
        // at that exact public authority gate, before any ordinary resolution.
        let state = crate::test_utils::test_app_state(db.clone());
        commands.lock().unwrap().clear();
        for (name, value) in [
            ("x-api-key", key.full_key.clone()),
            ("authorization", format!("Bearer {}", key.full_key)),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(name, value.parse().unwrap());
            headers.insert("mcp-session-id", "unrelated-owner-session".parse().unwrap());
            let failure = authenticate_mcp_or_public(
                &state,
                &headers,
                None,
                true,
                true,
                axum::http::Method::POST,
                None,
            )
            .await
            .err()
            .expect("unproven public runtime denied");
            assert_eq!(failure.status(), StatusCode::FORBIDDEN);
            let body = axum::body::to_bytes(failure.into_body(), 4096)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["error"], "forbidden");
            assert_eq!(
                body["message"],
                "Forbidden: Public tool or arguments are not allowed"
            );
            assert!(authenticate_mcp(&state, &headers, true).await.is_err());
        }
        let observed = commands.lock().unwrap().clone();
        for command in observed {
            if let Ok(collection) = command.get_str("find") {
                assert!(
                    ![
                        USER_SERVICES,
                        USER_ENDPOINTS,
                        crate::models::assistant_conversation::COLLECTION_NAME,
                        crate::models::assistant_agent_credential::COLLECTION_NAME,
                        MCP_SESSION_COLLECTION,
                    ]
                    .contains(&collection),
                    "unbound public credentials must not query ordinary authority: {collection}"
                );
            }
        }
        db.drop().await.unwrap();
    }
    use crate::models::approval_grant::{ApprovalGrant, COLLECTION_NAME as APPROVAL_GRANTS};
    use crate::models::approval_request::{ApprovalRequest, COLLECTION_NAME as APPROVAL_REQUESTS};
    use crate::models::notification_channel::{
        COLLECTION_NAME as NOTIFICATION_CHANNELS, NotificationChannel,
    };
    use crate::models::org_membership::{
        COLLECTION_NAME as ORG_MEMBERSHIPS, OrgMembership, OrgRole,
    };
    use crate::models::service_approval_config::{
        ApprovalMode, COLLECTION_NAME as SERVICE_APPROVAL_CONFIGS, ServiceApprovalConfig,
    };
    use crate::models::service_endpoint::{COLLECTION_NAME as SERVICE_ENDPOINTS, ServiceEndpoint};
    use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
    use crate::models::user_endpoint::{COLLECTION_NAME as USER_ENDPOINTS, UserEndpoint};
    use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
    use crate::mw::auth::AuthUser;
    use crate::services::mcp_service::{McpToolService, McpToolSource};
    use crate::test_utils::{
        connect_test_database, test_app_state, test_membership, test_user, test_user_endpoint,
        test_user_service,
    };
    use axum::{
        Extension, Router,
        body::Body,
        extract::{DefaultBodyLimit, Path, State},
        http::{Method, Request, StatusCode},
        routing::{any, post},
    };
    use tokio::net::TcpListener;
    use tower::ServiceExt;

    #[tokio::test]
    async fn workspace_coordinator_denial_suggests_contacts_in_plain_text() {
        let response = native_team_tool_result(
            None,
            "nyxid__guild_ask_coordinator",
            &serde_json::json!({"error":"workspace_read_required"}),
            true,
        );
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(envelope["result"]["isError"], true);
        assert_eq!(
            envelope["result"]["content"][0]["text"],
            "Use the workspace contacts to ask the agent that gave you this work."
        );
    }

    #[tokio::test]
    async fn mcp_post_accepts_body_above_global_default_below_proxy_limit() {
        let Some(db) = connect_test_database("mcp_body_limit").await else {
            return;
        };
        let state = test_app_state(db);
        let padding = "x".repeat(1024 * 1024);
        let body = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "ping",
            "padding": padding,
        })
        .to_string();
        assert!(body.len() > 1024 * 1024);
        assert!(body.len() < state.config.proxy_max_body_size);

        let app = Router::new()
            .route("/mcp", post(mcp_post))
            .layer(Extension(
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Mcp,
                ),
            ))
            .with_state(state)
            .layer(DefaultBodyLimit::max(1024 * 1024));
        let response = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/mcp")
                    .header("content-type", "application/json")
                    .body(Body::from(body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    fn api_key_auth(allowed_service_ids: Vec<String>) -> McpAuthContext {
        McpAuthContext {
            connection_cancellation: Default::default(),
            program_identity: None,
            program_credentials: None,
            execution_permission: None,
            oauth_lineage: None,
            machine_source: None,
            caller_token: None,
            diagnostic_credential: None,
            sender_constrained: false,
            chat: None,
            account_acknowledged: false,
            parent_session_id: None,
            scope: String::new(),
            resource_uris: None,
            user_id: "user-1".into(),
            auth_method: AuthMethod::ApiKey,
            acting_client_id: None,
            oauth_client_id: None,
            api_key_credential_id: None,
            approval_owner_user_id: None,
            is_api_key: true,
            api_key_id: Some("key-1".into()),
            api_key_name: Some("agent".into()),
            allow_all_services: false,
            allow_all_nodes: false,
            allowed_service_ids,
            allowed_platform_service_ids: Vec::new(),
            org_agent_access: None,
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            allowed_node_ids: Vec::new(),
            rate_limit_per_second: None,
            rate_limit_burst: None,
            ip_address: None,
            user_agent: None,
        }
    }

    #[tokio::test]
    async fn removed_operation_names_are_unknown_even_with_legacy_database_rows() {
        let Some(db) = connect_test_database("mcp_retired_operations").await else {
            return;
        };
        db.collection::<mongodb::bson::Document>("platform_operations")
            .insert_one(doc! { "op": "x_search", "enabled": true })
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        for auth in [
            McpAuthContext::user("user-1".into(), AuthMethod::Session),
            api_key_auth(vec![]),
        ] {
            for name in ["nyx__x_search", "nyx__speak", "nyx__call_and_say"] {
                for params in [
                    serde_json::json!({ "name": name, "arguments": {} }),
                    serde_json::json!({ "name": "nyx__call_tool", "arguments": { "tool_name": name, "arguments_json": "{}" } }),
                ] {
                    let request = JsonRpcRequest {
                        jsonrpc: JSONRPC_VERSION.into(),
                        id: Some(serde_json::json!(1)),
                        method: "tools/call".into(),
                        params: Some(params),
                    };
                    let permit = crate::services::billing::route_inventory::enforce_billing_egress_classification(
                    Some(crate::services::billing::route_inventory::BillingRoutePolicy::Metered(crate::services::billing::BillingIngress::Mcp)), crate::services::billing::BillingIngress::Mcp).unwrap();
                    let response =
                        handle_tools_call(&state, &auth, None, &request, false, permit).await;
                    let body = axum::body::to_bytes(response.into_body(), 65536)
                        .await
                        .unwrap();
                    let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(value["result"]["isError"], true);
                    assert!(
                        value["result"]["content"][0]["text"]
                            .as_str()
                            .unwrap()
                            .starts_with(&format!("Unknown tool: {name}."))
                    );
                }
            }
            let response = handle_tools_list(&state, &auth, None, &tools_list_request()).await;
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            for tool in value["result"]["tools"].as_array().unwrap() {
                assert!(
                    !["nyx__x_search", "nyx__speak", "nyx__call_and_say"]
                        .contains(&tool["name"].as_str().unwrap())
                );
            }
        }
        db.drop().await.unwrap();
    }

    fn tools_list_request() -> JsonRpcRequest {
        JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(serde_json::json!(1)),
            method: "tools/list".into(),
            params: None,
        }
    }

    fn user_managed(id: &str) -> McpToolService {
        McpToolService {
            workspace_destinations_pending: false,
            recommended_skill_refs: None,
            skills_revision: None,
            service_id: id.into(),
            service_name: id.into(),
            service_slug: id.into(),
            description: None,
            service_category: "user_service".into(),
            recommended_skills: Vec::new(),
            endpoints: Vec::new(),
            durable_endpoint_metadata: Default::default(),
            source: McpToolSource::UserManaged {
                user_service_id: id.into(),
                catalog_service_id: None,
                effective_owner_id: "user-1".into(),
                node_id: None,
                has_server_credential: true,
            },
            executable: true,
            is_generic_proxy: false,
            invalid_openapi_contract: false,
            proxy_operation_policy: None,
        }
    }

    fn platform(id: &str) -> McpToolService {
        McpToolService {
            workspace_destinations_pending: false,
            recommended_skill_refs: None,
            skills_revision: None,
            service_id: id.into(),
            service_name: id.into(),
            service_slug: id.into(),
            description: None,
            service_category: "http".into(),
            recommended_skills: Vec::new(),
            endpoints: Vec::new(),
            durable_endpoint_metadata: Default::default(),
            source: McpToolSource::Platform {
                downstream_service_id: id.into(),
            },
            executable: true,
            is_generic_proxy: false,
            invalid_openapi_contract: false,
            proxy_operation_policy: None,
        }
    }

    /// An automatic connection is listed only while its catalog service is active.
    pub(super) async fn insert_auto_connected_catalog(db: &mongodb::Database) -> String {
        let catalog = crate::test_utils::test_auto_connected_catalog_service();
        db.collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .insert_one(&catalog)
        .await
        .unwrap();
        db.collection::<crate::models::service_endpoint::ServiceEndpoint>(
            crate::models::service_endpoint::COLLECTION_NAME,
        )
        .insert_one(crate::test_utils::test_service_endpoint(
            &catalog.id,
            "status",
            "GET",
            "/status",
        ))
        .await
        .unwrap();
        catalog.id
    }

    #[tokio::test]
    async fn auto_connected_mcp_auth_scope_and_tool_listing_follow_live_grant() {
        let db = crate::test_utils::connect_transaction_test_database("auto_connected_mcp").await;
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let ep = uuid::Uuid::new_v4().to_string();
        let mut service = test_user_service(&id, &owner, "autoplatform", &ep, None, None);
        service.source = Some(crate::models::user_service::AUTO_PROVISION_SOURCE.into());
        service.catalog_service_id = Some(insert_auto_connected_catalog(&db).await);
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &ep,
                &owner,
                "Platform",
                "https://example.com",
                None,
                None,
            ))
            .await
            .unwrap();
        let key = crate::services::key_service::create_api_key(
            &db,
            &owner,
            "platform agent",
            "proxy",
            None,
            None,
            None,
            None,
            Some(false),
            Some(false),
            Some(true),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let state = test_app_state(db.clone());
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", key.full_key.parse().unwrap());
        for flag in [false, true] {
            let body = serde_json::from_value(
                serde_json::json!({ "allow_auto_connected_services": flag }),
            )
            .unwrap();
            let _ = crate::handlers::api_keys::update_key(
                State(state.clone()),
                crate::test_utils::test_auth_user(&owner),
                Path(key.id.clone()),
                axum::Json(body),
            )
            .await
            .unwrap();
            let auth = authenticate_mcp(&state, &headers, false).await.unwrap();
            assert_eq!(auth.allowed_service_ids.contains(&id), flag);
            let visible = filter_services_by_scope(vec![user_managed(&id)], &auth);
            assert_eq!(visible.len(), usize::from(flag));
            assert!(
                matches!(mcp_service_scope(&auth), mcp_service::ServiceScope::Allowed(ids) if ids.contains(&id) == flag)
            );
            let response = handle_tools_list(&state, &auth, None, &tools_list_request()).await;
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let tools = body["result"]["tools"].as_array().unwrap();
            assert_eq!(
                tools.iter().any(|tool| tool["name"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("autoplatform__")),
                flag
            );
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn downstream_http_failure_survives_mcp_success_envelope() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let auth = api_key_auth(Vec::new());
        for status in [404, 409, 429, 500] {
            let downstream = if status == 409 {
                r#"{"error":"acknowledgement_required","acknowledgement_id":"provider-text"}"#
            } else {
                "Downstream error"
            };
            let provider_response =
                mcp_service::tool_response(status, Some("application/json"), downstream.as_bytes());
            let is_policy_refusal = provider_response.is_policy_refusal();
            assert!(!is_policy_refusal);
            let (content, is_error, failure) =
                service_tool_content(&state, &auth, "catalog__operation", provider_response, None)
                    .await;
            assert!(is_error);
            assert_eq!(
                content[0]["text"],
                format!("Error ({status}): {downstream}")
            );
            for mut response in [
                content_result(None, content.clone(), is_error),
                content_result_with_notifications(None, content.clone(), is_error, Vec::new()),
            ] {
                classify_service_tool_response(
                    &mut response,
                    is_policy_refusal,
                    failure.clone(),
                    None,
                );
                assert_eq!(response.status(), StatusCode::OK);
                assert!(!tool_succeeded(&response));
                let failure = tool_failure(&response).unwrap();
                assert_eq!(failure.kind, "service_status");
                assert_eq!(failure.status, Some(status));
            }
        }
    }

    #[tokio::test]
    async fn html_refusal_is_a_service_error_without_the_upstream_page() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let auth = api_key_auth(Vec::new());
        for (mime, body) in [
            (None, " \n<!doctype html><title>403</title>403 Forbidden"),
            (Some("text/plain"), "\u{feff}<HTML lang=en>Forbidden</HTML>"),
            (Some("Text/HTML; charset=UTF-8"), "<p>private details</p>"),
        ] {
            let response = mcp_service::tool_response(403, mime, body.as_bytes());
            let (content, is_error, failure) =
                service_tool_content(&state, &auth, "catalog__operation", response, None).await;
            assert!(is_error);
            let failure = failure.unwrap();
            assert_eq!(failure.kind, "service_status");
            assert_eq!(failure.status, Some(403));
            assert_eq!(
                content[0]["text"],
                "The upstream service returned HTTP 403 Forbidden. HTML error page omitted."
            );
        }
    }

    #[tokio::test]
    async fn long_downstream_error_keeps_a_bounded_utf8_detail() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let auth = api_key_auth(Vec::new());
        let body = format!("detail {}", "界".repeat(2000));
        let response = mcp_service::tool_response(422, Some("text/plain"), body.as_bytes());
        let (content, is_error, _) =
            service_tool_content(&state, &auth, "catalog__operation", response, None).await;
        assert!(is_error);
        let text = content[0]["text"].as_str().unwrap();
        let detail = text.strip_prefix("Error (422): ").unwrap();
        assert!(detail.len() <= 2048);
        assert!(body.starts_with(detail.strip_suffix("…").unwrap()));
    }

    #[test]
    fn activity_failures_classify_rpc_capacity_downstream_and_tool_shapes() {
        assert_eq!(
            tool_failure(&rpc_error(None, -32603, "Internal error"))
                .unwrap()
                .kind,
            "internal"
        );
        assert_eq!(
            tool_failure(&rpc_error(None, -32602, "Invalid arguments"))
                .unwrap()
                .kind,
            "refused"
        );
        assert_eq!(
            tool_failure(&concurrency_limited_response(None))
                .unwrap()
                .kind,
            "refused"
        );
        assert_eq!(
            tool_failure(&tool_result(None, "error", true))
                .unwrap()
                .kind,
            "tool_error"
        );
        let mut legacy_error = tool_result(None, "error", true);
        legacy_error
            .extensions_mut()
            .remove::<crate::models::assistant_conversation::ToolFailure>();
        assert_eq!(tool_failure(&legacy_error).unwrap().kind, "tool_error");
        let mut downstream = tool_result(None, "Error (404)", true);
        downstream
            .extensions_mut()
            .insert(crate::models::assistant_conversation::ToolFailure {
                reason: None,
                kind: "service_status".into(),
                status: Some(404),
            });
        assert_eq!(tool_failure(&downstream).unwrap().status, Some(404));
        let internal = StatusCode::BAD_GATEWAY.into_response();
        assert_eq!(tool_failure(&internal).unwrap().kind, "internal");
        assert!(tool_failure(&tool_result(None, "ok", false)).is_none());
    }

    #[tokio::test]
    async fn activity_labels_do_not_persist_untrusted_names_and_stop_blocks_resolution() {
        use crate::services::assistant_nyxagent as engine;
        let db = crate::test_utils::connect_transaction_test_database("mcp_activity_label_privacy")
            .await;
        let state = test_app_state(db.clone());
        let request = engine::parse_turn(br#"{"text":"Check services"}"#).unwrap();
        let row = engine::begin_turn(&db, "owner", &request, &state.encryption_keys)
            .await
            .unwrap();
        let turn = &row.active_turn.as_ref().unwrap().turn_id;
        for params in [
            serde_json::json!({"name":"ghp_private_name"}),
            serde_json::json!({"name":"unknown__operation"}),
            serde_json::json!({"name":"nyx__call_tool","arguments":{"tool":"github_pat_private_nested"}}),
            serde_json::json!({"name":"nyx__call_tool","arguments":{"tool":"unknown__operation"}}),
        ] {
            let label = chat_activity_label(&params);
            let id = engine::activity_started_for_turn(&db, "owner", &row.id, turn, &label)
                .await
                .unwrap()
                .unwrap();
            engine::activity_label_for_turn(
                &db,
                "owner",
                &row.id,
                turn,
                &id,
                "catalog__ghp_private_nested",
            )
            .await
            .unwrap();
        }
        let last = engine::activity_started_for_turn(&db, "owner", &row.id, turn, "tool")
            .await
            .unwrap()
            .unwrap();
        db.collection::<mongodb::bson::Document>(
            crate::models::assistant_conversation::COLLECTION_NAME,
        )
        .update_one(
            mongodb::bson::doc! {"_id":&row.id},
            mongodb::bson::doc! {"$set":{"active_turn.stop_requested":true}},
        )
        .await
        .unwrap();
        engine::activity_label_for_turn(&db, "owner", &row.id, turn, &last, "catalog__published")
            .await
            .unwrap();
        let live = engine::get(&db, "owner", &row.id).await.unwrap();
        let activities = live.active_turn.unwrap().activities;
        assert!(activities.iter().all(|entry| entry.label == "tool"));
        let dtos: Vec<crate::handlers::assistant_nyxagent::ActivityResponse> =
            activities.into_iter().map(Into::into).collect();
        let serialized = serde_json::to_string(&dtos).unwrap();
        assert!(
            !serialized.contains("private")
                && !serialized.contains("unknown")
                && !serialized.contains("published")
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn universal_native_calls_use_compiled_activity_labels() {
        use crate::services::{
            assistant_acknowledgement_service as acks, assistant_nyxagent as engine,
        };
        let db =
            crate::test_utils::connect_transaction_test_database("mcp_meta_native_label").await;
        let state = test_app_state(db.clone());
        let row = engine::begin_turn(
            &db,
            "owner",
            &engine::parse_turn(br#"{"text":"Check tools"}"#).unwrap(),
            &state.encryption_keys,
        )
        .await
        .unwrap();
        let chat = acks::for_key(&db, "owner", Some(&row.credential_api_key_id))
            .await
            .unwrap()
            .unwrap();
        let mut auth = McpAuthContext::user("owner".into(), AuthMethod::ApiKey);
        auth.chat = Some(chat);
        let turn = &row.active_turn.as_ref().unwrap().turn_id;
        for name in ["nyx__attachment_read", "nyxid__draft_agent_skill"] {
            assert!(native_activity_names().contains(name));
            let activity = engine::activity_started_for_turn(&db, "owner", &row.id, turn, "tool")
                .await
                .unwrap()
                .unwrap();
            crate::services::machine_activity_service::ACTIVITY_ID
                .scope(
                    Some(activity.clone()),
                    Box::pin(handle_meta_call_tool(
                        &state,
                        &auth,
                        None,
                        &serde_json::json!({"tool_name":name,"arguments":{}}),
                        None,
                        false,
                        crate::services::billing::route_inventory::internal_node_dispatch_permit(),
                    )),
                )
                .await;
            let live = engine::get(&db, "owner", &row.id).await.unwrap();
            assert_eq!(
                live.active_turn
                    .unwrap()
                    .activities
                    .iter()
                    .find(|entry| entry.id == activity)
                    .unwrap()
                    .label,
                name
            );
        }
        db.drop().await.unwrap();
    }

    /// A client that still has the retired oracle tool names wired in gets a
    /// readable error result saying the feature is permanently gone, not an
    /// unknown-tool fault it might retry.
    #[tokio::test]
    async fn retired_oracle_tools_refuse_with_permanent_deprecation() {
        let Some(db) = crate::test_utils::connect_test_database("mcp_oracle_retired").await else {
            return;
        };
        let state = crate::test_utils::test_app_state(db.clone());
        let auth = McpAuthContext::user("user-1".to_string(), AuthMethod::AccessToken);
        for name in [
            "nyx__oracle_pools",
            "nyx__oracle_ask",
            "nyx__oracle_result",
            "nyx__oracle_attach",
            "nyx__oracle_extract",
            "nyx__oracle_session",
        ] {
            let request = JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.to_string(),
                id: Some(serde_json::json!(1)),
                method: "tools/call".to_string(),
                params: Some(serde_json::json!({
                    "name": name,
                    "arguments": { "pool": "chatgpt-pro", "prompt": "hi", "task_id": "t1" }
                })),
            };
            let permit =
                crate::services::billing::route_inventory::enforce_billing_egress_classification(
                    Some(
                        crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                            crate::services::billing::BillingIngress::Mcp,
                        ),
                    ),
                    crate::services::billing::BillingIngress::Mcp,
                )
                .expect("MCP billing route classification");
            let response = handle_tools_call(&state, &auth, None, &request, false, permit).await;
            assert_eq!(response.status(), StatusCode::OK, "{name}");
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(payload["result"]["isError"], true, "{name}: {payload}");
            let text = payload["result"]["content"][0]["text"]
                .as_str()
                .unwrap_or_default();
            assert!(text.contains("permanently deprecated"), "{name}: {text}");
            assert!(text.contains("Do not retry"), "{name}: {text}");
        }
        db.drop().await.unwrap();
    }

    #[test]
    fn activity_labels_use_only_compiled_native_registry() {
        assert!(native_activity_names().contains("nyxid__skillset_read"));
        for name in native_activity_names()
            .iter()
            .filter(|name| name.as_str() != "nyx__call_tool")
        {
            assert_eq!(
                chat_activity_label(&serde_json::json!({"name":name})),
                *name
            );
            assert_eq!(
                chat_activity_label(&serde_json::json!({
                    "name":"nyx__call_tool", "arguments":{"tool_name":name},
                })),
                *name
            );
        }
        for name in [
            "github__private_text",
            "nyx__oracle_private_text",
            "nyxid__unknown_private_text",
            "nyxid_ag_secret",
            "sk-0123456789abcdefghijklmnop",
            "nyx_0123456789abcdef",
        ] {
            assert_eq!(
                chat_activity_label(&serde_json::json!({"name":name})),
                "tool"
            );
            assert_eq!(
                chat_activity_label(
                    &serde_json::json!({"name":"nyx__call_tool","arguments":{"name":name}})
                ),
                "tool"
            );
            assert_eq!(
                chat_activity_label(
                    &serde_json::json!({"name":"nyx__call_tool","arguments":{"tool_name":name}})
                ),
                "tool"
            );
        }
    }

    #[test]
    fn filter_keeps_user_services_in_allow_list() {
        let auth = api_key_auth(vec!["svc-a".into()]);
        let services = vec![user_managed("svc-a"), user_managed("svc-b")];
        let filtered = filter_services_by_scope(services, &auth);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].service_id, "svc-a");
    }

    #[test]
    fn connected_services_listing_respects_api_key_allow_list() {
        let auth = api_key_auth(vec!["svc-a".into()]);
        let services = vec![
            user_managed("svc-a"),
            user_managed("svc-b"),
            platform("svc-c"),
        ];

        let visible = filter_services_by_scope(services, &auth);
        let result = mcp_service::list_connected_services(&visible, None);
        let services = result["services"].as_array().expect("services array");

        assert_eq!(result["count"], 1);
        assert_eq!(services[0]["service_id"], "svc-a");
    }

    #[test]
    fn connected_services_listing_respects_relay_allow_list() {
        let mut auth = McpAuthContext::user("user-1".into(), AuthMethod::Relay);
        auth.allow_all_services = false;
        auth.allowed_service_ids = vec!["svc-b".into()];
        let services = vec![user_managed("svc-a"), user_managed("svc-b")];

        let visible = filter_services_by_scope(services, &auth);
        let result = mcp_service::list_connected_services(&visible, None);
        let services = result["services"].as_array().expect("services array");

        assert_eq!(result["count"], 1);
        assert_eq!(services[0]["service_id"], "svc-b");
    }

    #[test]
    fn filter_drops_platform_services_for_scoped_keys() {
        let auth = api_key_auth(vec!["svc-a".into()]);
        let services = vec![user_managed("svc-a"), platform("svc-a")];
        let filtered = filter_services_by_scope(services, &auth);
        // The platform-sourced service with the same id is dropped -- scoped
        // keys cannot call platform services through MCP.
        assert!(
            filtered
                .iter()
                .all(|s| matches!(s.source, McpToolSource::UserManaged { .. }))
        );
    }

    #[test]
    fn filter_is_noop_for_unrestricted_auth() {
        let auth = McpAuthContext::user("user-1".into(), AuthMethod::Session);
        let services = vec![user_managed("svc-a"), platform("svc-b")];
        assert_eq!(filter_services_by_scope(services, &auth).len(), 2);
    }

    #[test]
    fn ensure_scope_rejects_disallowed_user_service() {
        let auth = api_key_auth(vec!["svc-a".into()]);
        let svc = user_managed("svc-b");
        let res = ensure_service_in_scope(&auth, &svc, None);
        assert!(res.is_err());
    }

    #[test]
    fn ensure_scope_allows_unrestricted_auth() {
        let auth = McpAuthContext::user("user-1".into(), AuthMethod::Session);
        let svc = platform("svc-x");
        assert!(ensure_service_in_scope(&auth, &svc, None).is_ok());
    }

    #[tokio::test]
    async fn approval_wait_2705_mcp_shorter_owner_deadline_returns_model_guidance() {
        let f = crate::services::assistant_authority_tests::orchestrator_fixture(
            "mcp_nyxbot_write_deadline",
        )
        .await;
        let db = &f.state.db;
        db.collection::<mongodb::bson::Document>(
            crate::models::notification_channel::COLLECTION_NAME,
        )
        .update_one(
            doc! {"user_id": &f.owner},
            doc! {"$set": {"approval_required": true, "approval_timeout_secs": 30}},
        )
        .await
        .unwrap();
        let target = crate::services::mcp_approval::McpApprovalTarget {
            connection_id: None,
            service_id: uuid::Uuid::new_v4().to_string(),
            service_owner_user_id: f.owner.clone(),
            service_name: "Drive".into(),
            service_slug: "drive".into(),
            is_auto_connected: false,
        };
        let mut auth = McpAuthContext::user(f.owner.clone(), AuthMethod::ApiKey);
        auth.is_api_key = true;
        auth.api_key_id = Some(f.chat.api_key_id.clone());
        auth.chat = Some(f.chat);
        let ingress = chrono::Utc::now() - chrono::Duration::seconds(31);
        let operation = operation_descriptor::build_mcp_descriptor("POST", "/folders", None);
        let result = approval_service::CALLBACK_INGRESS
            .scope(
                ingress,
                authorize_mcp_operation(
                    &f.state,
                    &auth,
                    target,
                    &operation,
                    Some(serde_json::json!(42)),
                    None,
                ),
            )
            .await;
        let response = result.expect_err("expired tool call");
        let body = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let rpc: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(rpc["result"]["isError"], true, "{rpc}");
        let outcome: serde_json::Value =
            serde_json::from_str(rpc["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(outcome["code"], "approval_expired");
        assert!(
            outcome["instructions"]
                .as_str()
                .unwrap()
                .contains("Nothing was sent")
        );
        let card = approval_service::get_request(db, outcome["request_id"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(card.status, "expired");
        assert_eq!(
            card.expires_at.timestamp_millis(),
            (ingress + chrono::Duration::seconds(30)).timestamp_millis()
        );
    }

    #[tokio::test]
    async fn catalog_backed_proxy_and_mcp_paths_enforce_the_same_approval_policy() {
        let Some(db) = connect_test_database("mcp_approval_target_parity").await else {
            eprintln!("skipping MCP approval parity test: no local MongoDB available");
            return;
        };
        let downstream = Router::new().route("/{*path}", any(|| async { StatusCode::OK }));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind approval parity downstream");
        let downstream_url = format!(
            "http://{}",
            listener.local_addr().expect("approval parity address")
        );
        let server = tokio::spawn(async move {
            axum::serve(listener, downstream)
                .await
                .expect("serve approval parity downstream");
        });

        let actor_id = uuid::Uuid::new_v4().to_string();
        let org_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();
        let endpoint_id = uuid::Uuid::new_v4().to_string();
        let catalog_service_id = uuid::Uuid::new_v4().to_string();
        let slug = "approval-parity";
        db.collection::<User>(USERS)
            .insert_many([
                test_user(&actor_id, UserType::Person),
                test_user(&org_id, UserType::Org),
            ])
            .await
            .unwrap();
        db.collection::<OrgMembership>(ORG_MEMBERSHIPS)
            .insert_one(test_membership(&org_id, &actor_id, OrgRole::Admin, None))
            .await
            .unwrap();
        let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
        catalog.id = catalog_service_id.clone();
        catalog.slug = slug.into();
        catalog.created_by = actor_id.clone();
        catalog.base_url = downstream_url.clone();
        catalog.auth_method = "none".into();
        catalog.credential_encrypted.clear();
        catalog.requires_user_credential = false;
        db.collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .insert_one(catalog)
        .await
        .unwrap();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(test_user_endpoint(
                &endpoint_id,
                &org_id,
                "Approval Parity",
                &downstream_url,
                None,
                Some(&catalog_service_id),
            ))
            .await
            .unwrap();
        let user_service = test_user_service(
            &user_service_id,
            &org_id,
            slug,
            &endpoint_id,
            Some(&catalog_service_id),
            None,
        );
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(user_service)
            .await
            .unwrap();

        let mut service = user_managed(&user_service_id);
        service.service_slug = slug.to_string();
        service.source = McpToolSource::UserManaged {
            user_service_id: user_service_id.clone(),
            catalog_service_id: None,
            effective_owner_id: org_id.clone(),
            node_id: None,
            has_server_credential: true,
        };
        let mcp_auth = McpAuthContext::user(actor_id.clone(), AuthMethod::AccessToken);
        let proxy_auth = AuthUser {
            execution_enrolled: false,
            execution_permission: None,
            mfa_assured: false,
            mfa_enabled: None,
            org_agent_access: None,
            assistant_group_id: None,
            assistant_agent_owner_id: None,
            assistant_operation_scopes: Default::default(),
            assistant_turn_fence: None,
            assistant_chat: None,
            user_id: uuid::Uuid::parse_str(&actor_id).unwrap(),
            session_id: None,
            scope: "proxy".to_string(),
            acting_client_id: None,
            oauth_client_id: None,
            token_jti: None,
            oauth_lineage: None,
            approval_owner_user_id: None,
            auth_method: AuthMethod::ApiKey,
            allow_all_services: true,
            allow_all_nodes: true,
            allowed_service_ids: vec![],
            resource_uris: None,
            allowed_node_ids: vec![],
            api_key_id: Some(uuid::Uuid::new_v4().to_string()),
            api_key_name: Some("approval-parity-agent".to_string()),
            api_key_credential_id: None,
            api_key_purpose: crate::models::api_key::ApiKeyPurpose::General,
            rate_limit_per_second: None,
            rate_limit_burst: None,
            ip_address: None,
            user_agent: None,
        };
        let state = test_app_state(db.clone());
        let operation = operation_descriptor::build_mcp_descriptor("POST", "/items", None);
        let proxy_request = || {
            let mut request = Request::builder()
                .method(Method::POST)
                .uri(format!("/api/v1/proxy/s/{slug}/items"))
                .body(Body::empty())
                .expect("build approval parity proxy request");
            request.extensions_mut().insert(
                crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                    crate::services::billing::BillingIngress::Proxy,
                ),
            );
            request
        };
        let proxy_call = |request| {
            crate::handlers::proxy::proxy_request_by_slug(
                State(state.clone()),
                proxy_auth.clone(),
                TelemetryContext::default(),
                Path((slug.to_string(), "items".to_string())),
                request,
            )
        };

        let now = chrono::Utc::now();
        let config = ServiceApprovalConfig {
            disabled: false,
            grant_expiry_days: None,
            approvers: Default::default(),
            id: uuid::Uuid::new_v4().to_string(),
            user_id: org_id.clone(),
            service_id: catalog_service_id.clone(),
            service_name: "Approval Parity".to_string(),
            approval_required: false,
            approval_mode: ApprovalMode::Grant,
            rules: vec![],
            default_effect: None,
            created_at: now,
            updated_at: now,
        };
        db.collection::<ServiceApprovalConfig>(SERVICE_APPROVAL_CONFIGS)
            .insert_one(config)
            .await
            .unwrap();

        let proxy_auto_allowed = proxy_call(proxy_request()).await.unwrap();
        assert_eq!(proxy_auto_allowed.status(), StatusCode::OK);
        assert!(
            authorize_mcp_tool_operation(&state, &mcp_auth, &service, &operation, None, None)
                .await
                .is_ok()
        );

        db.collection::<ServiceApprovalConfig>(SERVICE_APPROVAL_CONFIGS)
            .update_one(
                doc! { "user_id": &org_id, "service_id": &catalog_service_id },
                doc! { "$set": { "approval_required": true, "approval_mode": "grant" } },
            )
            .await
            .unwrap();

        db.collection::<ApprovalGrant>(APPROVAL_GRANTS)
            .insert_one(ApprovalGrant {
                org_policy: None,
                execution_review: None,
                execution_last_used_at: None,
                execution_use: None,
                execution: None,
                id: uuid::Uuid::new_v4().to_string(),
                user_id: org_id.clone(),
                service_id: catalog_service_id.clone(),
                service_name: "Approval Parity".to_string(),
                requester_type: "access_token".to_string(),
                requester_id: actor_id.clone(),
                requester_label: None,
                approval_request_id: uuid::Uuid::new_v4().to_string(),
                scope: None,
                granted_at: now,
                expires_at: now + chrono::Duration::days(30),
                revoked: false,
                org_scoped: true,
            })
            .await
            .unwrap();

        let proxy_grant_covered = proxy_call(proxy_request()).await.unwrap();
        assert_eq!(proxy_grant_covered.status(), StatusCode::OK);
        assert!(
            authorize_mcp_tool_operation(&state, &mcp_auth, &service, &operation, None, None)
                .await
                .is_ok()
        );

        db.collection::<ServiceApprovalConfig>(SERVICE_APPROVAL_CONFIGS)
            .update_one(
                doc! { "user_id": &org_id, "service_id": &catalog_service_id },
                doc! { "$set": { "approval_mode": "per_request" } },
            )
            .await
            .unwrap();
        db.collection::<NotificationChannel>(NOTIFICATION_CHANNELS)
            .insert_one(NotificationChannel {
                id: uuid::Uuid::new_v4().to_string(),
                user_id: actor_id.clone(),
                telegram_chat_id: None,
                telegram_username: None,
                telegram_enabled: false,
                telegram_link_code: None,
                telegram_link_code_expires_at: None,
                approval_timeout_secs: 0,
                grant_expiry_days: 30,
                approval_required: Some(false),
                approval_writes_only: None,
                group_mentions_enabled: true,
                push_enabled: false,
                push_devices: vec![],
                created_at: now,
                updated_at: now,
            })
            .await
            .unwrap();

        let proxy_per_request = proxy_call(proxy_request()).await.unwrap_err();
        assert!(matches!(
            proxy_per_request,
            crate::errors::AppError::ApprovalFailed { .. }
        ));
        assert!(
            authorize_mcp_tool_operation(&state, &mcp_auth, &service, &operation, None, None)
                .await
                .is_err()
        );

        for requester_type in ["api_key", "access_token"] {
            let approval = db
                .collection::<ApprovalRequest>(APPROVAL_REQUESTS)
                .find_one(doc! {
                    "user_id": &org_id,
                    "service_id": &catalog_service_id,
                    "requester_type": requester_type,
                    "requester_id": &actor_id,
                })
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{requester_type} path must create an approval request"));
            assert_eq!(approval.approval_mode, ApprovalMode::PerRequest);
            assert!(approval.from_org_policy);
        }

        server.abort();
    }

    #[tokio::test]
    async fn mcp_operation_policy_denial_precedes_approval_persistence() {
        let Some(db) = connect_test_database("mcp_operation_policy_before_approval").await else {
            panic!("MongoDB is required for MCP operation policy test");
        };
        let actor_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&actor_id, UserType::Person))
            .await
            .expect("insert MCP operation policy user");

        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.slug = "mcp-operation-policy".to_string();
        service.name = "MCP operation policy".to_string();
        service.service_category = "internal".to_string();
        service.proxy_operation_policy = Some(
            crate::services::proxy_authorization::normalize_policy(
                crate::models::downstream_service::ProxyOperationPolicy {
                    rules: vec![crate::models::downstream_service::ProxyOperationRule {
                        method: "POST".to_string(),
                        path_template: "/air/order_cancellations".to_string(),
                        ..Default::default()
                    }],
                },
            )
            .expect("valid MCP operation policy"),
        );
        db.collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .insert_one(&service)
        .await
        .expect("insert MCP operation policy service");

        let now = chrono::Utc::now();
        db.collection::<ServiceEndpoint>(SERVICE_ENDPOINTS)
            .insert_one(ServiceEndpoint {
                data_scope: None,
                cost_class: None,
                execution: Default::default(),
                publication: Default::default(),
                async_operation: None,
                target_id: None,
                id: uuid::Uuid::new_v4().to_string(),
                service_id: service.id.clone(),
                name: "read_order".to_string(),
                description: Some("Read an order".to_string()),
                method: "GET".to_string(),
                path: "/air/orders/{id}".to_string(),
                parameters: Some(serde_json::json!([{
                    "name": "id",
                    "in": "path",
                    "required": true,
                    "schema": { "type": "string" }
                }])),
                request_body_schema: None,
                request_content_type: None,
                request_body_required: false,
                response_description: None,
                response: Default::default(),
                risk: None,
                supports_idempotency_key: false,
                is_active: true,
                operation_generation: 1,
                created_at: now,
                updated_at: now,
            })
            .await
            .expect("insert blocked MCP endpoint");
        db.collection::<ServiceEndpoint>(SERVICE_ENDPOINTS)
            .insert_one(ServiceEndpoint {
                data_scope: None,
                cost_class: None,
                execution: Default::default(),
                publication: Default::default(),
                async_operation: None,
                target_id: None,
                id: uuid::Uuid::new_v4().to_string(),
                service_id: service.id.clone(),
                name: "create_cancellation".to_string(),
                description: Some("Create an order cancellation".to_string()),
                method: "POST".to_string(),
                path: "/air/order_cancellations".to_string(),
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: false,
                response_description: None,
                response: Default::default(),
                risk: None,
                supports_idempotency_key: false,
                is_active: true,
                operation_generation: 1,
                created_at: now,
                updated_at: now,
            })
            .await
            .expect("insert allowlisted cancellation endpoint");
        db.collection::<ServiceApprovalConfig>(SERVICE_APPROVAL_CONFIGS)
            .insert_one(ServiceApprovalConfig {
                disabled: false,
                grant_expiry_days: None,
                approvers: Default::default(),
                id: uuid::Uuid::new_v4().to_string(),
                user_id: actor_id.clone(),
                service_id: service.id.clone(),
                service_name: service.name.clone(),
                approval_required: true,
                approval_mode: ApprovalMode::PerRequest,
                rules: vec![],
                default_effect: None,
                created_at: now,
                updated_at: now,
            })
            .await
            .expect("insert MCP approval policy");

        let state = test_app_state(db.clone());
        let auth = McpAuthContext::user(actor_id.clone(), AuthMethod::AccessToken);
        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(serde_json::json!(1)),
            method: "tools/call".to_string(),
            params: Some(serde_json::json!({
                "name": format!("{}__read_order", service.slug),
                "arguments": { "id": "ord_123" }
            })),
        };
        let permit =
            crate::services::billing::route_inventory::enforce_billing_egress_classification(
                Some(
                    crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                        crate::services::billing::BillingIngress::Mcp,
                    ),
                ),
                crate::services::billing::BillingIngress::Mcp,
            )
            .expect("MCP billing route classification");

        let response = handle_tools_call(&state, &auth, None, &request, false, permit).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            db.collection::<ApprovalRequest>(APPROVAL_REQUESTS)
                .count_documents(doc! { "service_id": &service.id })
                .await
                .expect("count approval requests"),
            0,
            "a denied MCP operation must not persist an approval request"
        );

        let cancellation_request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(serde_json::json!(2)),
            method: "tools/call".to_string(),
            params: Some(serde_json::json!({
                "name": format!("{}__create_cancellation", service.slug),
                "arguments": {}
            })),
        };
        let permit =
            crate::services::billing::route_inventory::enforce_billing_egress_classification(
                Some(
                    crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                        crate::services::billing::BillingIngress::Mcp,
                    ),
                ),
                crate::services::billing::BillingIngress::Mcp,
            )
            .expect("MCP billing route classification");
        let cancellation = Box::pin(handle_tools_call(
            &state,
            &auth,
            None,
            &cancellation_request,
            false,
            permit,
        ));
        // The allowlisted operation must persist its required approval. Resolve
        // it through the web handler so this ordering control does not wait for
        // the production 300-second expiry or disable the explicit policy.
        let web_rejection = async {
            let pending = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    if let Some(pending) = state
                        .db
                        .collection::<ApprovalRequest>(APPROVAL_REQUESTS)
                        .find_one(doc! {
                            "user_id": &actor_id,
                            "service_id": &service.id,
                            "status": "pending",
                        })
                        .await
                        .unwrap()
                    {
                        break pending;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("allowlisted MCP cancellation must reach required approval");
            assert_eq!((pending.expires_at - pending.created_at).num_seconds(), 300);
            assert_eq!(pending.approval_mode, ApprovalMode::PerRequest);
            let axum::Json(decision) = crate::handlers::approvals::decide_request(
                State(state.clone()),
                crate::test_utils::test_auth_user(&actor_id),
                Path(pending.id.clone()),
                Default::default(),
                axum::http::HeaderMap::new(),
                axum::Json(crate::handlers::approvals::DecideRequest {
                    approved: false,
                    duration_sec: None,
                }),
            )
            .await
            .expect("reject allowlisted MCP request through the web handler");
            assert_eq!(decision.status, "rejected");
            let persisted = state
                .db
                .collection::<ApprovalRequest>(APPROVAL_REQUESTS)
                .find_one(doc! { "_id": &pending.id })
                .await
                .unwrap()
                .unwrap();
            assert_eq!(persisted.decision_channel.as_deref(), Some("web"));
        };
        let (response, ()) = tokio::time::timeout(std::time::Duration::from_secs(15), async {
            tokio::join!(cancellation, web_rejection)
        })
        .await
        .expect("web rejection must release the allowlisted MCP request");
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        let result: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(result["result"]["isError"], true);
        // The MCP text is the structured wait outcome (#2072): a truthful,
        // stable code plus the reviewed state, never a pending-card claim.
        let outcome: serde_json::Value =
            serde_json::from_str(result["result"]["content"][0]["text"].as_str().unwrap())
                .expect("structured approval outcome");
        assert_eq!(
            outcome["code"], "approval_denied",
            "the MCP result must honor the web rejection"
        );
        assert_eq!(outcome["status"], "rejected");
        assert_eq!(
            db.collection::<ApprovalRequest>(APPROVAL_REQUESTS)
                .count_documents(doc! { "service_id": &service.id })
                .await
                .expect("count cancellation approval requests"),
            1,
            "an allowlisted cancellation must reach per-request approval persistence"
        );
    }

    #[tokio::test]
    async fn platform_mcp_target_falls_back_to_effective_approval_owner() {
        let Some(db) = connect_test_database("mcp_platform_approval_target").await else {
            eprintln!("skipping MCP approval target test: no local MongoDB available");
            return;
        };
        let mut auth = McpAuthContext::user("sa-1".into(), AuthMethod::ServiceAccount);
        auth.approval_owner_user_id = Some("owner-1".into());
        let svc = platform("svc-a");

        let target = crate::services::mcp_approval::approval_target_for_tool(
            &db,
            &auth.effective_approval_owner_user_id(),
            &svc,
            None,
        )
        .await
        .unwrap();

        assert_eq!(target.service_id, "svc-a");
        assert_eq!(target.service_owner_user_id, "owner-1");
        assert_eq!(auth.billing_principal_user_id(), "owner-1");
    }

    #[test]
    fn scoped_api_key_detection() {
        // No restrictions -> not scoped.
        let mut auth = api_key_auth(Vec::new());
        auth.allow_all_services = true;
        auth.allow_all_nodes = true;
        assert!(!is_scoped_api_key(&auth));

        // Service allow-list -> scoped.
        auth.allow_all_services = false;
        assert!(is_scoped_api_key(&auth));

        // Node allow-list -> scoped.
        auth.allow_all_services = true;
        auth.allow_all_nodes = false;
        assert!(is_scoped_api_key(&auth));

        // OAuth/session auth is never "scoped" in this sense.
        let oauth = McpAuthContext::user("user-1".into(), AuthMethod::Session);
        assert!(!is_scoped_api_key(&oauth));
    }

    #[tokio::test]
    async fn resolve_ssh_service_id_scopes_slug_lookup_to_user() {
        let Some(db) = connect_test_database("mcp_ssh_resolve").await else {
            eprintln!("skipping mcp_transport integration test: no local MongoDB available");
            return;
        };

        let downstream_service_id = uuid::Uuid::new_v4().to_string();
        let mut ssh_service = test_user_service(
            &uuid::Uuid::new_v4().to_string(),
            "user-a",
            "shared-label",
            "ep-1",
            Some(&downstream_service_id),
            None,
        );
        ssh_service.service_type = "ssh".to_string();

        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&ssh_service)
            .await
            .unwrap();

        let resolved = resolve_ssh_service_id(&db, "user-a", "shared-label")
            .await
            .expect("owner should resolve SSH slug");
        assert_eq!(resolved, downstream_service_id);

        let err = resolve_ssh_service_id(&db, "user-b", "shared-label")
            .await
            .expect_err("other users should not resolve someone else's SSH slug");
        assert_eq!(err, "SSH service not found: shared-label");
    }

    #[test]
    fn accepts_sse_returns_true_for_event_stream() {
        let mut headers = HeaderMap::new();
        headers.insert("accept", "text/event-stream".parse().unwrap());
        assert!(accepts_sse(&headers));
    }

    #[test]
    fn accepts_sse_returns_false_for_json() {
        let mut headers = HeaderMap::new();
        headers.insert("accept", "application/json".parse().unwrap());
        assert!(!accepts_sse(&headers));
    }

    #[test]
    fn accepts_sse_returns_false_for_missing() {
        let headers = HeaderMap::new();
        assert!(!accepts_sse(&headers));
    }

    #[test]
    fn rpc_success_returns_valid_json_rpc_response() {
        let response = rpc_success(Some(serde_json::json!(1)), serde_json::json!({"ok": true}));
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[test]
    fn rpc_error_returns_valid_json_rpc_error() {
        let response = rpc_error(Some(serde_json::json!(1)), -32600, "Invalid Request");
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn session_not_found_is_http_404_with_the_existing_rpc_body() {
        let response = session_not_found(Some(serde_json::json!(7)));
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["id"], 7);
        assert_eq!(body["error"]["code"], -32002);
        assert_eq!(body["error"]["message"], "Invalid or expired session");
    }

    #[tokio::test]
    async fn unknown_or_foreign_session_is_reported_as_http_404() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let missing = validate_session(&state, "no-such-session", "user-1", None)
            .await
            .expect_err("unknown session");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);

        let sid = state
            .mcp_sessions
            .create_with_proxy_access("user-2", true, false)
            .await
            .unwrap()
            .expect("session created");
        let foreign = validate_session(&state, &sid, "user-1", None)
            .await
            .expect_err("another user's session");
        assert_eq!(foreign.status(), StatusCode::NOT_FOUND);
        assert!(validate_session(&state, &sid, "user-2", None).await.is_ok());
    }

    #[test]
    fn mcp_auth_context_user_has_unrestricted_access() {
        let ctx = McpAuthContext::user("user-1".to_string(), AuthMethod::Session);
        assert!(!ctx.is_api_key);
        assert!(ctx.allow_all_services);
        assert!(ctx.allow_all_nodes);
        assert!(ctx.api_key_id.is_none());
    }

    #[test]
    fn relay_auth_is_stateless_like_api_key() {
        // Relay tokens must be stateless in MCP: no session is minted on
        // initialize, so they cannot later be replayed as AuthMethod::Session.
        let relay = McpAuthContext::user("user-1".to_string(), AuthMethod::Relay);
        assert!(relay.is_stateless());

        // Session/OAuth/plain-access auth is NOT stateless (uses MCP sessions).
        let session = McpAuthContext::user("user-1".to_string(), AuthMethod::Session);
        assert!(!session.is_stateless());
        let access = McpAuthContext::user("user-1".to_string(), AuthMethod::AccessToken);
        assert!(!access.is_stateless());

        // API keys are stateless (existing behavior).
        let mut api_key = McpAuthContext::user("user-1".to_string(), AuthMethod::ApiKey);
        api_key.is_api_key = true;
        assert!(api_key.is_stateless());
    }

    #[test]
    fn delegated_auth_is_stateless_and_cannot_mint_a_session() {
        // A delegated token is short-lived (300s on the assistant bridge),
        // actor-bound, service/node-restricted and online-revocable. A persisted
        // MCP session records none of that, so minting one would let an expired
        // delegated token be replayed as unrestricted `AuthMethod::Session` --
        // which bypasses approval entirely -- for up to 30 idle days.
        let delegated = McpAuthContext::user("user-1".to_string(), AuthMethod::Delegated);
        assert!(delegated.is_stateless());

        // Statelessness is what `initialize` consults to decide whether to mint
        // a session at all, so the guarantee is "no session exists to fall back
        // to", not merely "the fallback is refused".
        assert!(!McpAuthContext::user("user-1".to_string(), AuthMethod::Session).is_stateless());
    }

    #[test]
    fn every_short_lived_or_revocable_auth_method_is_stateless() {
        // Guard against a new AuthMethod being added to the MCP transport
        // without deciding its session posture. Session and AccessToken are the
        // only long-lived, unrestricted, human-owned credentials that may back a
        // persisted MCP session.
        for (method, is_api_key, expected_stateless) in [
            (AuthMethod::ApiKey, true, true),
            (AuthMethod::Relay, false, true),
            (AuthMethod::Delegated, false, true),
            (AuthMethod::ServiceAccount, false, false),
            (AuthMethod::AccessToken, false, false),
            (AuthMethod::Session, false, false),
        ] {
            let label = format!("{method:?}");
            let mut ctx = McpAuthContext::user("user-1".to_string(), method);
            ctx.is_api_key = is_api_key;
            assert_eq!(
                ctx.is_stateless(),
                expected_stateless,
                "unexpected MCP session posture for {label}"
            );
        }
    }

    #[test]
    fn only_unrestricted_first_party_access_tokens_allow_session_fallback() {
        // A session records none of the token's restrictions, and session auth
        // is allow-all and skips approval. Restricted and client-issued tokens
        // keep a session for notifications but must not be able to drop their
        // bearer and continue as `AuthMethod::Session`.
        let first_party = McpAuthContext::user("user-1".to_string(), AuthMethod::AccessToken);
        assert!(first_party.allows_session_fallback());

        let mut client_issued = first_party.clone();
        client_issued.oauth_client_id = Some("codex-dcr-client".to_string());
        assert!(!client_issued.allows_session_fallback());

        let mut zero_services = first_party.clone();
        zero_services.allow_all_services = false;
        assert!(!zero_services.allows_session_fallback());

        let mut node_restricted = first_party.clone();
        node_restricted.allow_all_nodes = false;
        assert!(!node_restricted.allows_session_fallback());

        for method in [
            AuthMethod::ApiKey,
            AuthMethod::Relay,
            AuthMethod::Delegated,
            AuthMethod::ServiceAccount,
            AuthMethod::Session,
        ] {
            let label = format!("{method:?}");
            assert!(
                !McpAuthContext::user("user-1".to_string(), method).allows_session_fallback(),
                "{label} must not mint a fallback-capable session"
            );
        }
    }

    #[tokio::test]
    async fn restricted_token_session_cannot_stand_in_for_the_bearer() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let sid = state
            .mcp_sessions
            .create_with_proxy_access("user-1", true, false)
            .await
            .unwrap()
            .expect("session created");

        // No bearer at all: the session alone must not authenticate.
        let mut headers = HeaderMap::new();
        headers.insert("mcp-session-id", sid.parse().unwrap());
        let refused = authenticate_mcp(&state, &headers, true)
            .await
            .expect_err("session fallback must be refused");
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);

        // An expired or invalid bearer falls through to the same refusal.
        headers.insert("authorization", "Bearer not-a-valid-jwt".parse().unwrap());
        let refused = authenticate_mcp(&state, &headers, true)
            .await
            .expect_err("invalid bearer must not fall back to the session");
        assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn restricted_connect_refusal_points_oauth_users_at_their_consents() {
        let mut api_key = McpAuthContext::user("user-1".to_string(), AuthMethod::ApiKey);
        api_key.is_api_key = true;
        assert_eq!(
            restricted_connect_refusal(&api_key, "https://nyx.example/"),
            "API key does not have access to this service"
        );

        for method in [
            AuthMethod::Relay,
            AuthMethod::Delegated,
            AuthMethod::ServiceAccount,
        ] {
            let label = format!("{method:?}");
            let ctx = McpAuthContext::user("user-1".to_string(), method);
            assert_eq!(
                restricted_connect_refusal(&ctx, "https://nyx.example/"),
                "API key does not have access to this service",
                "{label} must not be sent to OAuth consents"
            );
        }

        let oauth = McpAuthContext::user("user-1".to_string(), AuthMethod::AccessToken);
        let refusal: serde_json::Value =
            serde_json::from_str(&restricted_connect_refusal(&oauth, "https://nyx.example/"))
                .expect("structured refusal");
        assert_eq!(refusal["error"], "service_not_granted");
        assert_eq!(
            refusal["manage_access_url"],
            "https://nyx.example/settings/consents"
        );
        assert!(!refusal.to_string().contains("API key"));
    }

    #[test]
    fn legacy_session_rows_without_the_flag_do_not_allow_fallback() {
        let now = bson::DateTime::now();
        let legacy = bson::doc! {
            "_id": "sess-legacy",
            "user_id": "user-1",
            "client_info": bson::Bson::Null,
            "activated_service_ids": [],
            "proxy_authorized": true,
            "notification_sequence": 0_i64,
            "created_at": now,
            "last_active_at": now,
            "expires_at": now,
        };
        let record: crate::models::mcp_session::McpSessionRecord =
            bson::from_document(legacy).expect("legacy row deserializes");
        assert!(!record.session_fallback_allowed);
    }

    #[tokio::test]
    async fn resolve_ssh_service_id_scopes_uuid_lookup_to_user() {
        let Some(db) = connect_test_database("mcp_ssh_resolve").await else {
            eprintln!("skipping mcp_transport integration test: no local MongoDB available");
            return;
        };

        let downstream_service_id = uuid::Uuid::new_v4().to_string();
        let mut ssh_service = test_user_service(
            &uuid::Uuid::new_v4().to_string(),
            "user-a",
            "shared-label",
            "ep-1",
            Some(&downstream_service_id),
            None,
        );
        ssh_service.service_type = "ssh".to_string();

        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&ssh_service)
            .await
            .unwrap();

        let resolved = resolve_ssh_service_id(&db, "user-a", &downstream_service_id)
            .await
            .expect("owner should resolve SSH service UUID");
        assert_eq!(resolved, downstream_service_id);

        let err = resolve_ssh_service_id(&db, "user-b", &downstream_service_id)
            .await
            .expect_err("other users should not resolve someone else's SSH UUID");
        assert_eq!(
            err,
            format!("SSH service not found: {downstream_service_id}")
        );
    }

    // -----------------------------------------------------------------------
    // tool_result tests
    // -----------------------------------------------------------------------

    #[test]
    fn tool_result_success_returns_ok_status() {
        let resp = tool_result(Some(serde_json::json!(42)), "all good", false);
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn tool_result_error_returns_ok_status_with_is_error() {
        // MCP conveys errors through isError, not HTTP status
        let resp = tool_result(Some(serde_json::json!(42)), "boom", true);
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn tool_result_with_null_id() {
        let resp = tool_result(None, "test", false);
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // -----------------------------------------------------------------------
    // mcp_401 tests
    // -----------------------------------------------------------------------

    #[test]
    fn mcp_401_returns_unauthorized_status() {
        let resp = mcp_401("https://auth.example.com");
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn mcp_401_includes_www_authenticate_header() {
        let resp = mcp_401("https://auth.example.com/");
        let header = resp
            .headers()
            .get("www-authenticate")
            .expect("missing www-authenticate");
        let value = header.to_str().unwrap();
        assert!(value.contains("Bearer"));
        assert!(value.contains("/.well-known/oauth-protected-resource"));
    }

    #[test]
    fn mcp_401_strips_trailing_slash_from_base_url() {
        let resp = mcp_401("https://auth.example.com/");
        let header = resp
            .headers()
            .get("www-authenticate")
            .unwrap()
            .to_str()
            .unwrap();
        // Should not produce double slash before .well-known
        assert!(!header.contains("//."));
        assert!(header.contains("https://auth.example.com/.well-known/oauth-protected-resource"));
    }

    #[test]
    fn mcp_401_includes_json_content_type() {
        let resp = mcp_401("https://example.com");
        let ct = resp
            .headers()
            .get("content-type")
            .expect("missing content-type");
        assert_eq!(ct.to_str().unwrap(), "application/json");
    }

    // -----------------------------------------------------------------------
    // mcp_403 variants tests
    // -----------------------------------------------------------------------

    #[test]
    fn mcp_403_insufficient_scope_returns_forbidden() {
        let resp = mcp_403_insufficient_scope();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn mcp_403_api_key_insufficient_scope_returns_forbidden() {
        let resp = mcp_403_api_key_insufficient_scope();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }

    // -----------------------------------------------------------------------
    // rpc_scope_forbidden tests
    // -----------------------------------------------------------------------

    #[test]
    fn rpc_scope_forbidden_returns_ok_status() {
        // JSON-RPC errors use 200 OK for the HTTP layer
        let resp = rpc_scope_forbidden(Some(serde_json::json!(5)), "not allowed");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn rpc_scope_forbidden_with_none_id() {
        let resp = rpc_scope_forbidden(None, "scope missing");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // -----------------------------------------------------------------------
    // mcp_extract_user_agent tests
    // -----------------------------------------------------------------------

    #[test]
    fn mcp_extract_user_agent_returns_ua() {
        let mut headers = HeaderMap::new();
        headers.insert(axum::http::header::USER_AGENT, "MyCLI/1.0".parse().unwrap());
        assert_eq!(
            mcp_extract_user_agent(&headers).as_deref(),
            Some("MyCLI/1.0")
        );
    }

    #[test]
    fn mcp_extract_user_agent_returns_none_when_absent() {
        let headers = HeaderMap::new();
        assert!(mcp_extract_user_agent(&headers).is_none());
    }

    // -----------------------------------------------------------------------
    // require_session tests
    // -----------------------------------------------------------------------

    #[test]
    fn require_session_returns_session_id_when_present() {
        let mut headers = HeaderMap::new();
        headers.insert("mcp-session-id", "sess-abc-123".parse().unwrap());
        let sid = require_session(&headers).expect("should succeed");
        assert_eq!(sid, "sess-abc-123");
    }

    #[test]
    fn require_session_returns_error_when_missing() {
        let headers = HeaderMap::new();
        let err = require_session(&headers);
        assert!(err.is_err());
    }

    // -----------------------------------------------------------------------
    // app_error_to_rpc tests
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn service_concurrency_native_ssh_cannot_bypass_catalog_limit() {
        use crate::models::downstream_service::{DownstreamService, SshServiceConfig};
        use crate::models::service_concurrency::ServiceConcurrencyPolicy;
        use crate::services::service_concurrency_service as concurrency;
        let db = crate::test_utils::connect_transaction_test_database("concurrency_mcp_ssh").await;
        concurrency::ensure_indexes(&db).await.unwrap();
        let actor = uuid::Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(test_user(&actor, UserType::Person))
            .await
            .unwrap();
        let mut service = crate::test_utils::test_auto_connected_catalog_service();
        service.service_type = "ssh".into();
        service.ssh_config = Some(SshServiceConfig {
            ca_context_version: None,
            host: "127.0.0.1".into(),
            port: 22,
            ssh_auth_mode: crate::models::ssh_auth_mode::SshAuthMode::Cert,
            certificate_auth_enabled: true,
            certificate_ttl_minutes: 15,
            allowed_principals: vec!["test".into()],
            ca_private_key_encrypted: None,
            ca_public_key: None,
        });
        service.concurrency_policy = Some(ServiceConcurrencyPolicy {
            service_id: service.id.clone(),
            default_limit: Some(1),
            users: vec![],
            orgs: vec![],
        });
        db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
            .insert_one(&service)
            .await
            .unwrap();
        let mut connection = test_user_service(
            &uuid::Uuid::new_v4().to_string(),
            &actor,
            "limited-ssh",
            &uuid::Uuid::new_v4().to_string(),
            Some(&service.id),
            None,
        );
        connection.service_type = "ssh".into();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(connection)
            .await
            .unwrap();
        let held = concurrency::acquire(&db, &service, &actor).await.unwrap();
        let state = test_app_state(db);
        let auth = McpAuthContext::user(actor, AuthMethod::Session);
        let permit =
            crate::services::billing::route_inventory::enforce_billing_egress_classification(
                Some(
                    crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                        crate::services::billing::BillingIngress::Mcp,
                    ),
                ),
                crate::services::billing::BillingIngress::Mcp,
            )
            .unwrap();
        let response = Box::pin(handle_mcp_ssh_exec(
            &state,
            &auth,
            &serde_json::json!({"service":service.id,"command":"pwd"}),
            Some(serde_json::json!(1)),
            permit,
        ))
        .await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()["retry-after"], "1");
        drop(held);
    }

    #[tokio::test]
    async fn service_concurrency_refusal_has_http_and_typed_rpc_contract() {
        let response = super::concurrency_limited_response(Some(serde_json::json!(7)));
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()["retry-after"], "1");
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["id"], 7);
        assert!(
            body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("service_concurrency_limited (12600)")
        );
    }

    #[test]
    fn app_error_to_rpc_handles_rate_limited() {
        let resp = app_error_to_rpc(
            Some(serde_json::json!(1)),
            &crate::errors::AppError::RateLimited,
        );
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn app_error_to_rpc_handles_scope_forbidden() {
        let resp = app_error_to_rpc(
            Some(serde_json::json!(2)),
            &crate::errors::AppError::ApiKeyScopeForbidden("nope".into()),
        );
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn app_error_to_rpc_handles_generic_error() {
        let resp = app_error_to_rpc(None, &crate::errors::AppError::Internal("unknown".into()));
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn app_error_to_rpc_maps_assistant_turn_required() {
        let resp = app_error_to_rpc(
            Some(serde_json::json!(3)),
            &crate::errors::AppError::AssistantTurnRequired,
        );
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(value["error"]["code"], -32003);
        assert_eq!(
            value["error"]["message"],
            "This assistant key is only valid while its conversation has a live turn; start or resume the conversation"
        );
    }

    #[tokio::test]
    async fn tool_execution_body_limit_error_preserves_mcp_result_contract() {
        let resp = request_body_too_large_tool_result(
            Some(serde_json::json!(3)),
            &crate::errors::AppError::RequestBodyTooLarge {
                max_bytes: 4096,
                context: "Node proxy".to_string(),
            },
        );
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["id"], 3);
        assert_eq!(payload["result"]["isError"], true);
        let message = payload["result"]["content"][0]["text"]
            .as_str()
            .expect("tool error text");
        assert!(message.contains("request_body_too_large"));
        assert!(message.contains("11700"));
        assert!(message.contains("4096 bytes"));
    }

    // -----------------------------------------------------------------------
    // mcp_exec_context tests
    // -----------------------------------------------------------------------

    #[test]
    fn mcp_exec_context_from_api_key_auth() {
        let mut auth = api_key_auth(vec!["svc-1".into()]);
        auth.api_key_credential_id = Some("login-credential".into());
        let ctx = mcp_exec_context(&auth);
        assert_eq!(ctx.api_key_id, Some("key-1"));
        assert!(!ctx.allow_all_nodes);
        assert!(ctx.allowed_node_ids.is_empty());
        let attribution = ctx.attribution.unwrap();
        assert_eq!(attribution.actor.api_key_id.as_deref(), Some("key-1"));
        assert_eq!(attribution.actor.api_key_name.as_deref(), Some("agent"));
        assert_eq!(
            attribution.api_key_credential_id.as_deref(),
            Some("login-credential")
        );
    }

    #[test]
    fn mcp_exec_context_from_user_auth() {
        let auth = McpAuthContext::user("user-1".into(), AuthMethod::Session);
        let ctx = mcp_exec_context(&auth);
        assert!(ctx.api_key_id.is_none());
        assert!(ctx.allow_all_nodes);
        assert_eq!(ctx.attribution.unwrap().auth_kind, "session");
    }

    #[test]
    fn mcp_exec_context_preserves_the_source_of_the_sign_in() {
        use crate::services::identity_service::PrincipalClaims;
        use crate::test_utils::{
            cached_test_jwt_keys, init_test_audit_chain_hmac_key, test_app_config,
        };
        init_test_audit_chain_hmac_key();
        let user = uuid::Uuid::new_v4();
        let mut auth = McpAuthContext::user(user.to_string(), AuthMethod::Session);
        auth.parent_session_id = Some(uuid::Uuid::new_v4().to_string());
        assert!(matches!(
            *mcp_exec_context(&auth).principal,
            PrincipalClaims::Person {
                client_id: None,
                owner_session: Some(_)
            }
        ));
        auth.auth_method = AuthMethod::AccessToken;
        auth.oauth_client_id = Some("registered-client".into());
        assert!(matches!(
            *mcp_exec_context(&auth).principal,
            PrincipalClaims::Person {
                client_id: Some(_),
                owner_session: None
            }
        ));
        let keys = cached_test_jwt_keys();
        let config = test_app_config();
        let token = jwt::generate_access_token(
            &keys, &config, &user, "proxy", None, None, None, None, None,
        )
        .unwrap();
        let mut claims = jwt::verify_token(&keys, &config, &token).unwrap();
        claims.jti = format!("caller.{}.{}", "a".repeat(64), uuid::Uuid::new_v4());
        auth.program_identity = Some(programs::Identity::Access(std::sync::Arc::new(claims)));
        assert!(matches!(
            *mcp_exec_context(&auth).principal,
            PrincipalClaims::Agent {
                owner_turn: None,
                ..
            }
        ));
    }

    #[test]
    fn mcp_exec_context_preserves_verified_application_identity() {
        let mut auth = McpAuthContext::user("user-1".into(), AuthMethod::AccessToken);
        auth.oauth_client_id = Some("registered-client".into());
        let ctx = mcp_exec_context(&auth);
        let attribution = ctx.attribution.unwrap();
        assert_eq!(
            attribution.oauth_client_id.as_deref(),
            Some("registered-client")
        );
        assert_eq!(attribution.auth_kind, "access_token");
        assert!(attribution.actor.api_key_id.is_none());
    }

    // -----------------------------------------------------------------------
    // mcp_node_scope tests
    // -----------------------------------------------------------------------

    #[test]
    fn mcp_node_scope_unrestricted_for_user_auth() {
        let auth = McpAuthContext::user("user-1".into(), AuthMethod::Session);
        assert!(matches!(
            mcp_node_scope(&auth),
            crate::services::mcp_service::NodeScope::Unrestricted
        ));
    }

    #[test]
    fn mcp_node_scope_unrestricted_when_allow_all_nodes() {
        let mut auth = api_key_auth(Vec::new());
        auth.allow_all_nodes = true;
        assert!(matches!(
            mcp_node_scope(&auth),
            crate::services::mcp_service::NodeScope::Unrestricted
        ));
    }

    #[test]
    fn mcp_node_scope_allowed_when_scoped_nodes() {
        let mut auth = api_key_auth(Vec::new());
        auth.allow_all_nodes = false;
        auth.allowed_node_ids = vec!["node-a".into(), "node-b".into()];
        match mcp_node_scope(&auth) {
            crate::services::mcp_service::NodeScope::Allowed(ids) => {
                assert_eq!(ids.len(), 2);
                assert_eq!(ids[0], "node-a");
                assert_eq!(ids[1], "node-b");
            }
            _ => panic!("expected NodeScope::Allowed"),
        }
    }

    // -----------------------------------------------------------------------
    // accepts_sse extended tests
    // -----------------------------------------------------------------------

    #[test]
    fn accepts_sse_returns_true_for_mixed_accept_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "accept",
            "application/json, text/event-stream".parse().unwrap(),
        );
        assert!(accepts_sse(&headers));
    }

    // -----------------------------------------------------------------------
    // rpc_success / rpc_error with various id types
    // -----------------------------------------------------------------------

    #[test]
    fn rpc_success_with_string_id() {
        let resp = rpc_success(Some(serde_json::json!("abc")), serde_json::json!(null));
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn rpc_success_with_null_id() {
        let resp = rpc_success(None, serde_json::json!({"data": [1,2,3]}));
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn rpc_error_with_null_id() {
        let resp = rpc_error(None, -32700, "Parse error");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // -----------------------------------------------------------------------
    // McpAuthContext::user field defaults
    // -----------------------------------------------------------------------

    #[test]
    fn mcp_auth_context_user_defaults() {
        let ctx = McpAuthContext::user("u-xyz".to_string(), AuthMethod::Session);
        assert_eq!(ctx.user_id, "u-xyz");
        assert_eq!(ctx.auth_method, AuthMethod::Session);
        assert!(ctx.acting_client_id.is_none());
        assert!(ctx.approval_owner_user_id.is_none());
        assert!(!ctx.is_api_key);
        assert!(ctx.api_key_id.is_none());
        assert!(ctx.api_key_name.is_none());
        assert!(ctx.allow_all_services);
        assert!(ctx.allow_all_nodes);
        assert!(ctx.allowed_service_ids.is_empty());
        assert!(ctx.allowed_node_ids.is_empty());
        assert!(ctx.rate_limit_per_second.is_none());
        assert!(ctx.rate_limit_burst.is_none());
        assert!(ctx.ip_address.is_none());
        assert!(ctx.user_agent.is_none());
    }

    #[test]
    fn mcp_auth_context_requester_identity_matches_auth_method() {
        let mut delegated = McpAuthContext::user("user-1".into(), AuthMethod::Delegated);
        delegated.acting_client_id = Some("client-1".into());
        assert_eq!(delegated.approval_requester_type(), Some("delegated"));
        assert_eq!(delegated.approval_requester_id(), "client-1");

        let session = McpAuthContext::user("user-1".into(), AuthMethod::Session);
        assert_eq!(session.approval_requester_type(), None);
        assert_eq!(session.approval_requester_id(), "user-1");
    }

    // -----------------------------------------------------------------------
    // is_scoped_api_key extended edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn is_scoped_api_key_false_for_non_api_key_even_with_restrictions() {
        // User auth (not API key) is never "scoped" even with mismatched fields
        let mut auth = McpAuthContext::user("u-1".into(), AuthMethod::Session);
        auth.allow_all_services = false;
        auth.allow_all_nodes = false;
        assert!(!is_scoped_api_key(&auth));
    }

    #[test]
    fn is_scoped_api_key_both_restricted() {
        let mut auth = api_key_auth(vec!["svc-1".into()]);
        auth.allow_all_services = false;
        auth.allow_all_nodes = false;
        assert!(is_scoped_api_key(&auth));
    }

    // -----------------------------------------------------------------------
    // filter_services_by_scope extended tests
    // -----------------------------------------------------------------------

    #[test]
    fn filter_services_by_scope_empty_allow_list_drops_everything() {
        let auth = api_key_auth(Vec::new());
        let services = vec![
            user_managed("svc-a"),
            user_managed("svc-b"),
            platform("svc-c"),
        ];
        let filtered = filter_services_by_scope(services, &auth);
        assert!(filtered.is_empty());
    }

    #[test]
    fn filter_services_by_scope_preserves_order() {
        let auth = api_key_auth(vec!["svc-b".into(), "svc-a".into()]);
        let services = vec![
            user_managed("svc-a"),
            user_managed("svc-b"),
            user_managed("svc-c"),
        ];
        let filtered = filter_services_by_scope(services, &auth);
        assert_eq!(filtered.len(), 2);
        assert_eq!(filtered[0].service_id, "svc-a");
        assert_eq!(filtered[1].service_id, "svc-b");
    }

    // -----------------------------------------------------------------------
    // ensure_service_in_scope extended tests
    // -----------------------------------------------------------------------

    #[test]
    fn ensure_scope_allows_user_managed_in_list() {
        let auth = api_key_auth(vec!["svc-a".into()]);
        let svc = user_managed("svc-a");
        assert!(ensure_service_in_scope(&auth, &svc, Some(serde_json::json!(1))).is_ok());
    }

    #[test]
    fn ensure_scope_rejects_platform_service_for_scoped_key() {
        let auth = api_key_auth(vec!["svc-a".into()]);
        let svc = platform("svc-a");
        assert!(ensure_service_in_scope(&auth, &svc, None).is_err());
    }

    // -----------------------------------------------------------------------
    // tool_result_with_notifications tests
    // -----------------------------------------------------------------------

    #[test]
    fn tool_result_with_notifications_returns_ok() {
        let notifications = vec![serde_json::json!({
            "jsonrpc": "2.0",
            "method": "notifications/tools/list_changed",
        })];
        let resp = tool_result_with_notifications(
            Some(serde_json::json!(1)),
            "connected",
            false,
            notifications,
        );
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn tool_result_with_empty_notifications() {
        let resp =
            tool_result_with_notifications(Some(serde_json::json!(1)), "data", false, Vec::new());
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // -----------------------------------------------------------------------
    // SSH_META_TOOL_NAMES constant tests
    // -----------------------------------------------------------------------

    #[test]
    fn ssh_meta_tool_names_contains_expected_tools() {
        assert!(SSH_META_TOOL_NAMES.contains(&"nyx__ssh_exec"));
        assert!(SSH_META_TOOL_NAMES.contains(&"nyx__ssh_list_services"));
        assert!(!SSH_META_TOOL_NAMES.contains(&"nyx__call_tool"));
        assert!(!SSH_META_TOOL_NAMES.contains(&"nyx__list_connected_services"));
    }

    // -----------------------------------------------------------------------
    // JSONRPC_VERSION / MCP_PROTOCOL_VERSION constants
    // -----------------------------------------------------------------------

    #[test]
    fn jsonrpc_version_is_2_0() {
        assert_eq!(JSONRPC_VERSION, "2.0");
    }

    #[tokio::test]
    async fn initialize_returns_retryable_capacity_error_when_owner_fence_is_held() {
        use crate::models::mcp_session::{
            MCP_SESSION_COLLECTION, MCP_SESSION_SLOT_COLLECTION, McpSessionStore,
        };
        let db = crate::test_utils::connect_transaction_test_database("mcp_busy_owner").await;
        let mut state = test_app_state(db.clone());
        state.mcp_sessions = std::sync::Arc::new(McpSessionStore::with_db(db.clone()));
        let owner = uuid::Uuid::new_v4().to_string();
        state.mcp_sessions.create(&owner).await.unwrap().unwrap();
        let mut held = crate::services::erasure_admission::begin_write(&db, &owner)
            .await
            .unwrap();
        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(serde_json::json!(7)),
            method: "initialize".into(),
            params: None,
        };
        let response = handle_initialize(
            &state,
            &owner,
            &request,
            false,
            false,
            None,
            None,
            None,
            None,
            None,
            &TelemetryContext::default(),
        )
        .await;
        held.abort_transaction().await.unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()["retry-after"], "1");
        assert!(!response.headers().contains_key("mcp-session-id"));
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["id"], 7);
        assert_eq!(body["error"]["code"], -32000);
        for name in [MCP_SESSION_COLLECTION, MCP_SESSION_SLOT_COLLECTION] {
            assert_eq!(
                db.collection::<bson::Document>(name)
                    .count_documents(doc! {"user_id": &owner})
                    .await
                    .unwrap(),
                1
            );
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn mcp_session_lifecycle_audits_store_only_the_hash() {
        let db = crate::test_utils::connect_transaction_test_database("mcp_lifecycle_audit").await;
        let mut state = test_app_state(db.clone());
        state.mcp_sessions = std::sync::Arc::new(
            crate::models::mcp_session::McpSessionStore::with_db(db.clone()),
        );
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&owner, crate::models::user::UserType::Person))
            .await
            .unwrap();
        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(serde_json::json!(1)),
            method: "initialize".into(),
            params: None,
        };
        let response = handle_initialize(
            &state,
            &owner,
            &request,
            false,
            true,
            None,
            None,
            None,
            None,
            None,
            &TelemetryContext::default(),
        )
        .await;
        let wire = response.headers()["mcp-session-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let app = Router::new()
            .route("/mcp", axum::routing::delete(mcp_delete))
            .with_state(state);
        let response = app
            .oneshot(
                Request::delete("/mcp")
                    .header("mcp-session-id", &wire)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let audits = db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
        for event in ["mcp_session_created", "mcp_session_deleted"] {
            let row = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    if let Some(row) = audits
                        .find_one(doc! {"user_id":&owner,"event_type":event})
                        .await
                        .unwrap()
                    {
                        break row;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                row.get_document("event_data")
                    .unwrap()
                    .get_str("session_id")
                    .unwrap(),
                crate::services::mcp_session_storage::hash(&wire)
            );
            assert!(!row.to_string().contains(&wire));
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn initialize_negotiates_supported_protocol_versions() {
        let state = crate::test_utils::test_app_state_no_db().await;
        for (requested, expected) in [
            ("2025-06-18", "2025-06-18"),
            ("2025-11-25", "2025-11-25"),
            ("2099-01-01", MCP_PROTOCOL_VERSION),
            ("2024-11-05", MCP_PROTOCOL_VERSION),
        ] {
            let request = JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.into(),
                id: Some(serde_json::json!(1)),
                method: "initialize".into(),
                params: Some(serde_json::json!({"protocolVersion": requested})),
            };
            let response = handle_initialize(
                &state,
                "user-1",
                &request,
                true,
                false,
                None,
                None,
                None,
                None,
                None,
                &TelemetryContext::default(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["result"]["protocolVersion"], expected);
        }
    }
}

#[cfg(test)]
#[path = "workspace_mcp_tests.rs"]
mod workspace_mcp_tests;

#[cfg(test)]
mod curation_auth_regressions {
    use super::*;
    use crate::handlers::curation_tests::{fixture, grant_input, token};
    use crate::services::{curation_grant_service, service_account_service};

    #[tokio::test]
    async fn curation_conversion_denies_mcp_bearer_and_preexisting_session() {
        let f = fixture("curation_mcp_conversion", false).await;
        let bearer = token(&f, None).await;
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
        assert!(authenticate_mcp(&f.state, &headers, false).await.is_ok());
        let sid = f
            .state
            .mcp_sessions
            .create_with_proxy_access(&f.sa.id, true, true)
            .await
            .unwrap()
            .unwrap();
        curation_grant_service::issue(
            &f.state.db,
            &f.sa.id,
            &f.owner,
            grant_input(&f.service.id),
            None,
        )
        .await
        .unwrap();
        assert!(authenticate_mcp(&f.state, &headers, false).await.is_err());
        let fresh = token(&f, None).await;
        headers.insert("authorization", format!("Bearer {fresh}").parse().unwrap());
        assert!(authenticate_mcp(&f.state, &headers, false).await.is_err());
        headers.remove("authorization");
        headers.insert("mcp-session-id", sid.parse().unwrap());
        assert!(authenticate_mcp(&f.state, &headers, true).await.is_err());
    }

    #[tokio::test]
    async fn credential_policy_mcp_service_account_uses_ordinary_bearer() {
        let f = fixture("mcp_service_account_scheme", false).await;
        let token = token(&f, None).await;
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
        assert!(authenticate_mcp(&f.state, &headers, false).await.is_ok());
        headers.insert("authorization", format!("DPoP {token}").parse().unwrap());
        assert!(matches!(
            authenticate_mcp(&f.state, &headers, false).await,
            Err(response) if response.status() == StatusCode::UNAUTHORIZED
        ));
        f.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn general_sa_mcp_checks_missing_token_and_generation() {
        let f = fixture("curation_mcp_generation", false).await;
        let bearer = token(&f, None).await;
        let mut headers = HeaderMap::new();
        headers.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
        assert!(authenticate_mcp(&f.state, &headers, false).await.is_ok());
        let claims = jwt::verify_token(&f.state.jwt_keys, &f.state.config, &bearer).unwrap();
        f.state
            .db
            .collection::<mongodb::bson::Document>(
                crate::models::service_account_token::COLLECTION_NAME,
            )
            .delete_one(doc! {"jti":claims.jti})
            .await
            .unwrap();
        assert!(authenticate_mcp(&f.state, &headers, false).await.is_err());
        let fresh = token(&f, None).await;
        headers.insert("authorization", format!("Bearer {fresh}").parse().unwrap());
        service_account_service::rotate_secret(&f.state.db, &f.sa.id, true, None)
            .await
            .unwrap();
        assert!(authenticate_mcp(&f.state, &headers, false).await.is_err());
    }
}

#[cfg(test)]
#[path = "mcp_chat_authority_tests.rs"]
mod chat_authority_tests;

#[cfg(test)]
#[path = "mcp_config_routes_tests.rs"]
mod config_routes_tests;

#[cfg(test)]
#[path = "machine_mcp_tests.rs"]
mod machine_mcp_tests;

#[cfg(test)]
mod org_agent_mcp_tests {
    use super::*;
    use crate::handlers::mcp as mcp_config;

    async fn decode_meta_result(response: Response) -> serde_json::Value {
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let envelope: serde_json::Value = serde_json::from_slice(&body).unwrap();
        serde_json::from_str(
            envelope["result"]["content"][0]["text"]
                .as_str()
                .expect("meta-tool response text"),
        )
        .unwrap()
    }

    async fn response_body(response: Response) -> String {
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        String::from_utf8_lossy(&body).into_owned()
    }

    #[tokio::test]
    async fn org_agent_mcp_auth_discovery_and_revocation() {
        use std::sync::atomic::Ordering;
        let (f, memberships, _) =
            crate::services::org_agent_tests::Fixture::observed("org_agent_mcp").await;
        let (_, row) = f.create().await;
        let credential =
            crate::services::assistant_agent_credential_service::load_for_conversation(
                &f.state.db,
                &f.state.encryption_keys,
                &f.admin,
                &row.id,
            )
            .await
            .unwrap()
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", credential.raw_key.parse().unwrap());
        // The live org-agent service/node intersection must survive delegation.
        let (_, key, credential_id) =
            crate::services::key_service::validate_api_key(&f.state.db, &credential.raw_key)
                .await
                .unwrap();
        let rest = auth::api_key_auth_user(&f.state.db, &key, credential_id, None, None)
            .await
            .unwrap();
        let expected = jwt::TokenRestrictionClaims::from_auth_user(&rest);
        memberships.store(0, Ordering::SeqCst);
        let ctx = authenticate_mcp(&f.state, &headers, false)
            .await
            .ok()
            .unwrap();
        assert_eq!(
            memberships.load(Ordering::SeqCst),
            1,
            "MCP authentication and chat lookup resolve org access once"
        );
        assert_eq!(ctx.user_id, f.admin);
        assert!(ctx.chat.is_some());
        let actual = mcp_exec_context(&ctx).delegation_restrictions;
        assert_eq!(actual.resources, expected.resources);
        assert_eq!(actual.allowed_service_ids, expected.allowed_service_ids);
        assert_eq!(actual.allow_all_services, expected.allow_all_services);
        assert_eq!(actual.allowed_node_ids, expected.allowed_node_ids);
        assert_eq!(actual.allow_all_nodes, expected.allow_all_nodes);
        // Organization specialists discover the live organization catalog;
        // grants remain enforced by chat_service_gate during execution.
        assert!(matches!(
            mcp_service_scope(&ctx),
            mcp_service::ServiceScope::Organization { .. }
        ));
        f.revoke(&f.admin).await;
        assert!(authenticate_mcp(&f.state, &headers, false).await.is_err());
        assert_eq!(memberships.load(Ordering::SeqCst), 2);
        assert!(authenticate_mcp(&f.state, &headers, true).await.is_err());
        assert_eq!(memberships.load(Ordering::SeqCst), 3);
        f.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn org_agent_catalog_authority_precedes_personal_slug_collisions() {
        let f = crate::services::org_agent_tests::Fixture::new("org_agent_slug_collision").await;
        let (agent, row) = f.create().await;
        let nyxbot = crate::services::assistant_authority_tests::new_orchestrator(
            &f.state,
            &f.admin,
            "Coordinate",
        )
        .await;
        crate::services::assistant_authority_tests::pin_assignment(
            &f.state.db,
            &f.admin,
            &row.id,
            Some(&nyxbot.id),
        )
        .await;
        let personal = f.service(&f.admin, "api-github-pat").await;
        let organization = f.service(&f.org, "api-github-pat").await;
        let ungranted_organization = f.service(&f.org, "org-only").await;
        let unrelated_personal = f.service(&f.admin, "api-github-pat-2").await;
        let mut auto_platform = crate::test_utils::test_auto_connected_catalog_service();
        auto_platform.slug = "auto-platform".into();
        auto_platform.name = "Auto platform".into();
        let auto_platform_id = auto_platform.id.clone();
        f.state
            .db
            .collection::<crate::models::downstream_service::DownstreamService>(
                crate::models::downstream_service::COLLECTION_NAME,
            )
            .insert_one(auto_platform)
            .await
            .unwrap();
        f.state
            .db
            .collection::<crate::models::service_endpoint::ServiceEndpoint>(
                crate::models::service_endpoint::COLLECTION_NAME,
            )
            .insert_one(crate::test_utils::test_service_endpoint(
                &auto_platform_id,
                "status",
                "GET",
                "/status",
            ))
            .await
            .unwrap();
        let other_org = uuid::Uuid::new_v4().to_string();
        f.state
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &other_org,
                crate::models::user::UserType::Org,
            ))
            .await
            .unwrap();
        let mut other_membership = crate::test_utils::test_membership(
            &other_org,
            &f.admin,
            crate::models::org_membership::OrgRole::Member,
            None,
        );
        other_membership.created_at = chrono::Utc::now() - chrono::Duration::days(1);
        f.state
            .db
            .collection::<crate::models::org_membership::OrgMembership>(
                crate::models::org_membership::COLLECTION_NAME,
            )
            .insert_one(other_membership)
            .await
            .unwrap();
        f.state
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &f.admin },
                doc! { "$set": { "primary_org_id": &other_org } },
            )
            .await
            .unwrap();
        let other_organization = f.service(&other_org, "api-github-pat").await;
        crate::services::assistant_team_service::set_grants(
            &f.state.db,
            &f.admin,
            &agent.id,
            crate::services::assistant_team_service::GrantChange::Add(
                crate::models::assistant_agent::AgentGrants {
                    service_ids: vec![organization.clone()],
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();

        let key = f.key(&row).await;
        let mut headers = HeaderMap::new();
        let credential =
            crate::services::assistant_agent_credential_service::load_for_conversation(
                &f.state.db,
                &f.state.encryption_keys,
                &f.admin,
                &row.id,
            )
            .await
            .unwrap()
            .unwrap();
        headers.insert("x-api-key", credential.raw_key.parse().unwrap());
        let auth = authenticate_mcp(&f.state, &headers, false).await.unwrap();
        let scope = mcp_service_scope(&auth);
        let catalog = crate::services::mcp_service::load_operation_catalog(
            &f.state.db,
            &f.state.node_ws_manager,
            &auth.user_id,
            mcp_node_scope(&auth),
            scope,
        )
        .await
        .unwrap();
        assert!(
            catalog
                .services
                .iter()
                .any(|service| { service.service_id == organization && service.executable })
        );
        assert!(!catalog.services.iter().any(|service| {
            service.service_id == personal
                || service.service_id == unrelated_personal
                || service.service_id == other_organization
                || service.service_id == auto_platform_id
        }));

        let routed = crate::services::service_pool_routing::select_slug_metadata(
            &f.state.db,
            &f.state.encryption_keys,
            None,
            None,
            &auth.user_id,
            "api-github-pat",
            auth.org_agent_access.as_deref(),
        )
        .await
        .unwrap();
        assert!(matches!(
            routed,
            crate::services::service_pool_routing::SlugMetadataRoute::Service(id)
                if id == organization
        ));

        let listed = crate::services::mcp_service::list_connected_services_ranked(
            &catalog.services,
            Some(&organization),
            &std::collections::HashMap::new(),
            &auth.user_id,
        );
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["services"][0]["service_id"], organization);
        assert_eq!(listed["services"][0]["owner_kind"], "organization");
        let listed = decode_meta_result(
            handle_meta_list_connected(
                &f.state,
                &auth,
                &serde_json::json!({"query": organization}),
                Some(serde_json::json!(2)),
            )
            .await,
        )
        .await;
        assert_eq!(listed["count"], 1);
        assert_eq!(listed["services"][0]["service_id"], organization);

        let all_listed = decode_meta_result(
            handle_meta_list_connected(
                &f.state,
                &auth,
                &serde_json::json!({}),
                Some(serde_json::json!(4)),
            )
            .await,
        )
        .await;
        let ungranted = all_listed["services"]
            .as_array()
            .unwrap()
            .iter()
            .find(|service| service["service_id"] == ungranted_organization)
            .expect("ungranted organization connection remains discoverable");
        assert_eq!(ungranted["chat_access"], "acknowledgement_required");
        assert!(
            !all_listed["services"]
                .as_array()
                .unwrap()
                .iter()
                .any(|service| service["service_id"] == auto_platform_id)
        );

        let platform_search = decode_meta_result(
            handle_meta_search(
                &f.state,
                &auth,
                None,
                &serde_json::json!({"query": "auto-platform"}),
                Some(serde_json::json!(12)),
                false,
            )
            .await,
        )
        .await;
        assert!(
            !platform_search["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["service_id"] == auto_platform_id)
        );

        crate::services::assistant_settings_service::update(
            &f.state.db,
            &f.admin,
            crate::services::assistant_settings_service::Update {
                specialist_access_requests: Some(
                    crate::models::assistant_settings::SpecialistAccessRequests::Denied,
                ),
                ..Default::default()
            },
        )
        .await
        .unwrap();

        let gated = response_body(
            handle_meta_call_tool(
                &f.state,
                &auth,
                None,
                &serde_json::json!({
                    "tool_name": "org-only__request",
                    "arguments": {}
                }),
                Some(serde_json::json!(5)),
                false,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            )
            .await,
        )
        .await;
        assert!(gated.contains("access_request_denied"), "{gated}");
        assert!(!gated.contains("Unknown tool"));
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {
                    "event_type": "mcp_tool_call",
                    "event_data.service_id": &ungranted_organization,
                })
                .await
                .unwrap(),
            0,
            "the denied gate must not execute upstream or write an MCP call audit"
        );

        let unknown_personal = response_body(
            handle_meta_call_tool(
                &f.state,
                &auth,
                None,
                &serde_json::json!({
                    "tool_name": "api-github-pat-2__request",
                    "arguments": {}
                }),
                Some(serde_json::json!(6)),
                false,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            )
            .await,
        )
        .await;
        assert!(unknown_personal.contains("Unknown tool"));
        let search =
            crate::services::mcp_service::search_all_tools(&catalog.services, &organization);
        assert!(
            !search.matches.is_empty(),
            "exact connection IDs must search"
        );
        let search = decode_meta_result(
            handle_meta_search(
                &f.state,
                &auth,
                None,
                &serde_json::json!({"query": organization}),
                Some(serde_json::json!(3)),
                false,
            )
            .await,
        )
        .await;
        assert!(search["matches"].as_array().is_some_and(|matches| {
            matches.iter().any(|tool| {
                tool["service_id"] == organization && tool["name"] == "api-github-pat__request"
            })
        }));
        let (targets, refused) = crate::services::assistant_team_service::resolve_each_target(
            &f.state.db,
            &f.state.node_ws_manager,
            &f.admin,
            &f.admin,
            std::slice::from_ref(&organization),
        )
        .await
        .unwrap();
        assert!(refused.is_empty());
        assert_eq!(targets.service_ids, vec![organization.clone()]);

        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(serde_json::json!(1)),
            method: "tools/list".into(),
            params: None,
        };
        let response = handle_tools_list(&f.state, &auth, None, &request).await;
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let tools: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(
            tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| { tool["name"] == "api-github-pat__request" })
        );
        assert!(
            !tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| { tool["name"] == "api-github-pat-2__request" })
        );
        assert!(
            !tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "auto-platform__status")
        );

        let rest = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
            .await
            .unwrap();
        let axum::Json(config) =
            mcp_config::get_mcp_config(axum::extract::State(f.state.clone()), rest)
                .await
                .unwrap();
        assert!(
            config
                .services
                .iter()
                .any(|service| service.service_id == organization)
        );
        assert!(!config.services.iter().any(|service| {
            service.service_id == personal
                || service.service_id == unrelated_personal
                || service.service_id == other_organization
                || service.service_id == auto_platform_id
        }));
        assert_eq!(config.diagnostics.shadowed_connections, 0);

        let platform_call = response_body(
            handle_meta_call_tool(
                &f.state,
                &auth,
                None,
                &serde_json::json!({
                    "tool_name": "auto-platform__status",
                    "arguments": {}
                }),
                Some(serde_json::json!(13)),
                false,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            )
            .await,
        )
        .await;
        assert!(platform_call.contains("Unknown tool"), "{platform_call}");

        // Unrestricted human and NyxBot catalogs retain the credential-free
        // platform service; only restricted organization discovery excludes it.
        let unrestricted = crate::services::mcp_service::load_operation_catalog(
            &f.state.db,
            &f.state.node_ws_manager,
            &f.admin,
            mcp_service::NodeScope::Unrestricted,
            mcp_service::ServiceScope::Unrestricted,
        )
        .await
        .unwrap();
        assert!(
            unrestricted
                .services
                .iter()
                .any(|service| service.service_id == auto_platform_id)
        );

        // A restricted non-chat key still selects the exact granted O1 before
        // slug collisions; the personal and other-organization rows cannot
        // shadow it. Reuse the real authenticated key context while removing
        // its chat authority, which exercises the restricted branch directly.
        let mut restricted_auth = auth.clone();
        restricted_auth.chat = None;
        restricted_auth.allowed_service_ids = vec![organization.clone()];
        restricted_auth.allow_all_services = false;
        let restricted_catalog = crate::services::mcp_service::load_operation_catalog(
            &f.state.db,
            &f.state.node_ws_manager,
            &restricted_auth.user_id,
            mcp_node_scope(&restricted_auth),
            mcp_service_scope(&restricted_auth),
        )
        .await
        .unwrap();
        assert_eq!(
            restricted_catalog
                .services
                .iter()
                .map(|service| service.service_id.as_str())
                .collect::<Vec<_>>(),
            [organization.as_str()]
        );
        let ordinary_allowed = vec![organization.clone()];
        let ordinary_key = crate::services::key_service::create_api_key_with_scope_authorization(
            &f.state.db,
            &f.admin,
            Some(&f.admin),
            "ordinary-restricted",
            "proxy",
            None,
            None,
            Some(&ordinary_allowed),
            Some(&[]),
            Some(false),
            Some(false),
            Some(false),
            None,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let mut ordinary_headers = HeaderMap::new();
        ordinary_headers.insert("x-api-key", ordinary_key.full_key.parse().unwrap());
        let ordinary_auth = authenticate_mcp(&f.state, &ordinary_headers, false)
            .await
            .unwrap();
        assert!(ordinary_auth.chat.is_none());
        let tools = handle_tools_list(
            &f.state,
            &ordinary_auth,
            None,
            &JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.into(),
                id: Some(serde_json::json!(8)),
                method: "tools/list".into(),
                params: None,
            },
        )
        .await;
        let tools_body = axum::body::to_bytes(tools.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let tools: serde_json::Value = serde_json::from_slice(&tools_body).unwrap();
        assert!(
            tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| { tool["name"] == "api-github-pat__request" })
        );
        let ordinary_model =
            crate::services::key_service::get_api_key(&f.state.db, &f.admin, &ordinary_key.id)
                .await
                .unwrap();
        let ordinary_rest =
            crate::mw::auth::api_key_auth_user(&f.state.db, &ordinary_model, None, None, None)
                .await
                .unwrap();
        let axum::Json(ordinary_config) =
            mcp_config::get_mcp_config(axum::extract::State(f.state.clone()), ordinary_rest)
                .await
                .unwrap();
        assert!(
            ordinary_config
                .services
                .iter()
                .any(|service| service.service_id == organization)
        );
        let machine_services =
            crate::services::machine_gateway_service::services(&f.state.db, &f.admin, &key.id)
                .await
                .unwrap();
        assert_eq!(
            machine_services
                .iter()
                .find(|service| service.slug == "api-github-pat")
                .map(|service| service.id.as_str()),
            Some(organization.as_str()),
            "machine declarations must keep the granted organization connection after slug resolution"
        );
        // Keep the primary organization newer than the existing organization
        // membership so each precedence rule has a distinct winner.
        let ordering_org = uuid::Uuid::new_v4().to_string();
        f.state
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &ordering_org,
                crate::models::user::UserType::Org,
            ))
            .await
            .unwrap();
        let ordering_membership = crate::test_utils::test_membership(
            &ordering_org,
            &f.member,
            crate::models::org_membership::OrgRole::Member,
            None,
        );
        f.state
            .db
            .collection::<crate::models::org_membership::OrgMembership>(
                crate::models::org_membership::COLLECTION_NAME,
            )
            .insert_one(ordering_membership)
            .await
            .unwrap();
        f.state
            .db
            .collection::<crate::models::org_membership::OrgMembership>(
                crate::models::org_membership::COLLECTION_NAME,
            )
            .update_one(
                doc! { "org_user_id": &f.org, "member_user_id": &f.member },
                doc! { "$set": { "created_at": bson::DateTime::from_chrono(
                    chrono::Utc::now() - chrono::Duration::days(2)
                ) } },
            )
            .await
            .unwrap();
        let ordering_bound = f.service(&f.org, "ordering-collision").await;
        let ordering_primary = f.service(&ordering_org, "ordering-collision").await;
        f.state
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &f.member },
                doc! { "$set": { "primary_org_id": &ordering_org } },
            )
            .await
            .unwrap();
        let primary_catalog = crate::services::mcp_service::load_operation_catalog(
            &f.state.db,
            &f.state.node_ws_manager,
            &f.member,
            mcp_service::NodeScope::Unrestricted,
            mcp_service::ServiceScope::Unrestricted,
        )
        .await
        .unwrap();
        assert!(
            primary_catalog
                .services
                .iter()
                .any(|service| service.service_id == ordering_primary)
        );
        assert!(
            !primary_catalog
                .services
                .iter()
                .any(|service| service.service_id == ordering_bound)
        );
        f.state
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .update_one(
                doc! { "_id": &f.member },
                doc! { "$unset": { "primary_org_id": "" } },
            )
            .await
            .unwrap();
        let created_at_catalog = crate::services::mcp_service::load_operation_catalog(
            &f.state.db,
            &f.state.node_ws_manager,
            &f.member,
            mcp_service::NodeScope::Unrestricted,
            mcp_service::ServiceScope::Unrestricted,
        )
        .await
        .unwrap();
        assert!(
            created_at_catalog
                .services
                .iter()
                .any(|service| service.service_id == ordering_bound)
        );
        assert!(
            !created_at_catalog
                .services
                .iter()
                .any(|service| service.service_id == ordering_primary)
        );
        f.state
            .db
            .collection::<crate::models::org_membership::OrgMembership>(
                crate::models::org_membership::COLLECTION_NAME,
            )
            .update_one(
                doc! { "org_user_id": &f.org, "member_user_id": &f.admin },
                doc! { "$set": { "allowed_service_ids": Vec::<String>::new() } },
            )
            .await
            .unwrap();
        let narrowed = authenticate_mcp(&f.state, &headers, false)
            .await
            .expect("scope narrowing keeps the key authenticated");
        let narrowed_tools = handle_tools_list(
            &f.state,
            &narrowed,
            None,
            &JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.into(),
                id: Some(serde_json::json!(9)),
                method: "tools/list".into(),
                params: None,
            },
        )
        .await;
        let narrowed_body = axum::body::to_bytes(narrowed_tools.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let narrowed_tools: serde_json::Value = serde_json::from_slice(&narrowed_body).unwrap();
        assert!(
            !narrowed_tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == "api-github-pat__request")
        );
        let narrowed_search = decode_meta_result(
            handle_meta_search(
                &f.state,
                &narrowed,
                None,
                &serde_json::json!({"query": "api-github-pat"}),
                Some(serde_json::json!(11)),
                false,
            )
            .await,
        )
        .await;
        assert!(
            !narrowed_search["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| {
                    tool["service_id"] == organization || tool["name"] == "api-github-pat__request"
                })
        );
        let narrowed_list = decode_meta_result(
            handle_meta_list_connected(
                &f.state,
                &narrowed,
                &serde_json::json!({"query": "api-github-pat"}),
                Some(serde_json::json!(12)),
            )
            .await,
        )
        .await;
        assert!(
            !narrowed_list["services"]
                .as_array()
                .unwrap()
                .iter()
                .any(|service| { service["service_id"] == organization })
        );
        let narrowed_rest = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
            .await
            .unwrap();
        let axum::Json(narrowed_config) =
            mcp_config::get_mcp_config(axum::extract::State(f.state.clone()), narrowed_rest)
                .await
                .unwrap();
        assert!(
            !narrowed_config
                .services
                .iter()
                .any(|service| service.service_id == organization)
        );

        // A Member loses an admin-only organization connection at
        // authentication and therefore on every discovery surface.
        f.state
            .db
            .collection::<crate::models::user_service::UserService>(
                crate::models::user_service::COLLECTION_NAME,
            )
            .update_one(
                doc! {"_id": &organization},
                doc! {"$set": {"admin_only": true}},
            )
            .await
            .unwrap();
        let member_agent_thread = crate::services::assistant_team_service::home_thread_for(
            &f.state.db,
            &f.state.encryption_keys,
            &f.member,
            &agent,
        )
        .await
        .unwrap();
        let member_credential =
            crate::services::assistant_agent_credential_service::load_for_conversation(
                &f.state.db,
                &f.state.encryption_keys,
                &f.member,
                &member_agent_thread.id,
            )
            .await
            .unwrap()
            .unwrap();
        let mut member_headers = HeaderMap::new();
        member_headers.insert("x-api-key", member_credential.raw_key.parse().unwrap());
        let member_auth = authenticate_mcp(&f.state, &member_headers, false)
            .await
            .unwrap();
        let member_tools = handle_tools_list(
            &f.state,
            &member_auth,
            None,
            &JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.into(),
                id: Some(serde_json::json!(13)),
                method: "tools/list".into(),
                params: None,
            },
        )
        .await;
        let member_tools: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(member_tools.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            !member_tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| { tool["name"] == "api-github-pat__request" })
        );
        let member_search = decode_meta_result(
            handle_meta_search(
                &f.state,
                &member_auth,
                None,
                &serde_json::json!({"query": "api-github-pat"}),
                Some(serde_json::json!(14)),
                false,
            )
            .await,
        )
        .await;
        assert!(
            !member_search["matches"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| {
                    tool["service_id"] == organization || tool["name"] == "api-github-pat__request"
                })
        );
        let member_list = decode_meta_result(
            handle_meta_list_connected(
                &f.state,
                &member_auth,
                &serde_json::json!({"query": "api-github-pat"}),
                Some(serde_json::json!(15)),
            )
            .await,
        )
        .await;
        assert!(
            !member_list["services"]
                .as_array()
                .unwrap()
                .iter()
                .any(|service| { service["service_id"] == organization })
        );
        let member_model = crate::services::key_service::get_api_key(
            &f.state.db,
            &f.member,
            &member_auth.api_key_id.clone().unwrap(),
        )
        .await
        .unwrap();
        let member_rest =
            crate::mw::auth::api_key_auth_user(&f.state.db, &member_model, None, None, None)
                .await
                .unwrap();
        let axum::Json(member_config) =
            mcp_config::get_mcp_config(axum::extract::State(f.state.clone()), member_rest)
                .await
                .unwrap();
        assert!(
            !member_config
                .services
                .iter()
                .any(|service| service.service_id == organization)
        );

        f.state
            .db
            .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &organization},
                doc! {"$set": {"admin_only": false}},
            )
            .await
            .unwrap();
        let stale = response_body(
            handle_meta_call_tool(
                &f.state,
                &narrowed,
                None,
                &serde_json::json!({
                    "tool_name": "api-github-pat__request",
                    "arguments": {"path": "/repository"}
                }),
                Some(serde_json::json!(10)),
                false,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            )
            .await,
        )
        .await;
        assert!(stale.contains("Unknown tool"), "stale tool must be refused");
        f.revoke(&f.admin).await;
        assert!(authenticate_mcp(&f.state, &headers, false).await.is_err());
        f.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn org_specialist_executes_granted_connection_by_id_through_both_mcp_paths() {
        use axum::routing::any;
        use futures::TryStreamExt;
        use std::sync::Arc;
        use tokio::sync::Mutex;

        let f = crate::services::org_agent_tests::Fixture::new("org_agent_mcp_execution").await;
        let (agent, row) = f.create().await;
        let nyxbot = crate::services::assistant_authority_tests::new_orchestrator(
            &f.state,
            &f.admin,
            "Coordinate",
        )
        .await;
        crate::services::assistant_authority_tests::pin_assignment(
            &f.state.db,
            &f.admin,
            &row.id,
            Some(&nyxbot.id),
        )
        .await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let observed = Arc::new(Mutex::new(Vec::<String>::new()));
        let captured = observed.clone();
        let server = tokio::spawn(async move {
            let app = axum::Router::new().route(
                "/{*path}",
                any(move |headers: HeaderMap| {
                    let captured = captured.clone();
                    async move {
                        let value = headers
                            .get(axum::http::header::AUTHORIZATION)
                            .and_then(|value| value.to_str().ok())
                            .unwrap_or_default()
                            .to_owned();
                        captured.lock().await.push(value);
                        (StatusCode::OK, "repository-read")
                    }
                }),
            );
            axum::serve(listener, app).await.unwrap();
        });

        let personal_endpoint = uuid::Uuid::new_v4().to_string();
        let personal = uuid::Uuid::new_v4().to_string();
        let organization_endpoint = uuid::Uuid::new_v4().to_string();
        let organization = uuid::Uuid::new_v4().to_string();
        f.state
            .db
            .collection::<crate::models::user_endpoint::UserEndpoint>(
                crate::models::user_endpoint::COLLECTION_NAME,
            )
            .insert_many([
                crate::test_utils::test_user_endpoint(
                    &personal_endpoint,
                    &f.admin,
                    "GitHub personal",
                    &address,
                    None,
                    None,
                ),
                crate::test_utils::test_user_endpoint(
                    &organization_endpoint,
                    &f.org,
                    "GitHub organization",
                    &address,
                    None,
                    None,
                ),
            ])
            .await
            .unwrap();
        f.state
            .db
            .collection::<crate::models::user_service::UserService>(
                crate::models::user_service::COLLECTION_NAME,
            )
            .insert_many([
                crate::test_utils::test_user_service(
                    &personal,
                    &f.admin,
                    "api-github-pat",
                    &personal_endpoint,
                    None,
                    None,
                ),
                crate::test_utils::test_user_service(
                    &organization,
                    &f.org,
                    "api-github-pat",
                    &organization_endpoint,
                    None,
                    None,
                ),
            ])
            .await
            .unwrap();
        let personal_key = crate::services::user_api_key_service::create_api_key(
            &f.state.db,
            &f.state.encryption_keys,
            &f.admin,
            crate::services::user_api_key_service::CreateApiKeyParams {
                label: "personal github",
                credential_type: "bearer",
                credential: "personal-credential",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();
        let organization_key = crate::services::user_api_key_service::create_api_key(
            &f.state.db,
            &f.state.encryption_keys,
            &f.org,
            crate::services::user_api_key_service::CreateApiKeyParams {
                label: "organization github",
                credential_type: "bearer",
                credential: "organization-credential",
                access_token: None,
                refresh_token: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_client_id: None,
                oauth_client_secret: None,
                status: "active",
                source: None,
                source_id: None,
            },
        )
        .await
        .unwrap();
        f.state
            .db
            .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &personal},
                doc! {"$set": {"auth_method": "bearer", "api_key_id": &personal_key.id}},
            )
            .await
            .unwrap();
        f.state
            .db
            .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &organization},
                doc! {"$set": {"auth_method": "bearer", "api_key_id": &organization_key.id}},
            )
            .await
            .unwrap();
        crate::services::assistant_team_service::set_grants(
            &f.state.db,
            &f.admin,
            &agent.id,
            crate::services::assistant_team_service::GrantChange::Add(
                crate::models::assistant_agent::AgentGrants {
                    service_ids: vec![organization.clone()],
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();

        let credential =
            crate::services::assistant_agent_credential_service::load_for_conversation(
                &f.state.db,
                &f.state.encryption_keys,
                &f.admin,
                &row.id,
            )
            .await
            .unwrap()
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", credential.raw_key.parse().unwrap());
        let auth = authenticate_mcp(&f.state, &headers, false).await.unwrap();
        let permit = crate::services::billing::route_inventory::internal_node_dispatch_permit();

        let generic = response_body(
            handle_meta_call_tool(
                &f.state,
                &auth,
                None,
                &serde_json::json!({
                    "tool_name": "api-github-pat__request",
                    "arguments": {"path": "/repository"}
                }),
                Some(serde_json::json!(1)),
                false,
                permit,
            )
            .await,
        )
        .await;
        assert!(generic.contains("repository-read"), "{generic}");

        let direct = response_body(
            handle_tools_call(
                &f.state,
                &auth,
                None,
                &JsonRpcRequest {
                    jsonrpc: JSONRPC_VERSION.into(),
                    id: Some(serde_json::json!(2)),
                    method: "tools/call".into(),
                    params: Some(serde_json::json!({
                        "name": "api-github-pat__request",
                        "arguments": {"path": "/repository"}
                    })),
                },
                false,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            )
            .await,
        )
        .await;
        assert!(direct.contains("repository-read"), "{direct}");

        let observed = observed.lock().await.clone();
        assert_eq!(
            observed,
            [
                "Bearer organization-credential",
                "Bearer organization-credential",
            ]
        );
        let audits = f.state.db.collection::<crate::models::audit_log::AuditLog>(
            crate::models::audit_log::COLLECTION_NAME,
        );
        let events = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let rows: Vec<_> = audits
                    .find(doc! {
                        "event_type": "mcp_tool_call",
                        "event_data.tool": "api-github-pat__request",
                    })
                    .await
                    .unwrap()
                    .try_collect()
                    .await
                    .unwrap();
                if rows.len() >= 2 {
                    break rows;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(events.len(), 2);
        assert!(events.iter().all(|event| {
            event
                .event_data
                .as_ref()
                .is_some_and(|data| data["service_id"] == organization)
        }));
        server.abort();
        f.state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn personal_specialist_preference_does_not_change_unrestricted_slug_owner() {
        let f = crate::services::assistant_authority_tests::direct_fixture(
            "personal_specialist_slug_collision",
        )
        .await;
        let org_id = uuid::Uuid::new_v4().to_string();
        f.state
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &org_id,
                crate::models::user::UserType::Org,
            ))
            .await
            .unwrap();
        f.state
            .db
            .collection::<crate::models::org_membership::OrgMembership>(
                crate::models::org_membership::COLLECTION_NAME,
            )
            .insert_one(crate::test_utils::test_membership(
                &org_id,
                &f.owner,
                crate::models::org_membership::OrgRole::Member,
                None,
            ))
            .await
            .unwrap();
        let personal = crate::services::assistant_authority_tests::connected(
            &f.state.db,
            &f.owner,
            "api-github-pat",
            "https://example.invalid/personal",
        )
        .await;
        let organization = crate::services::assistant_authority_tests::connected(
            &f.state.db,
            &org_id,
            "api-github-pat",
            "https://example.invalid/organization",
        )
        .await;
        crate::services::assistant_team_service::set_grants(
            &f.state.db,
            &f.owner,
            &f.chat.agent_id,
            crate::services::assistant_team_service::GrantChange::Add(
                crate::models::assistant_agent::AgentGrants {
                    service_ids: vec![organization.clone()],
                    ..Default::default()
                },
            ),
        )
        .await
        .unwrap();

        let credential =
            crate::services::assistant_agent_credential_service::load_for_conversation(
                &f.state.db,
                &f.state.encryption_keys,
                &f.owner,
                &f.row.id,
            )
            .await
            .unwrap()
            .unwrap();
        let mut specialist_headers = HeaderMap::new();
        specialist_headers.insert("x-api-key", credential.raw_key.parse().unwrap());
        let specialist = authenticate_mcp(&f.state, &specialist_headers, false)
            .await
            .unwrap();
        let specialist_catalog = crate::services::mcp_service::load_operation_catalog(
            &f.state.db,
            &f.state.node_ws_manager,
            &f.owner,
            mcp_node_scope(&specialist),
            mcp_service_scope(&specialist),
        )
        .await
        .unwrap();
        assert!(
            specialist_catalog
                .services
                .iter()
                .any(|service| service.service_id == organization)
        );
        assert!(
            !specialist_catalog
                .services
                .iter()
                .any(|service| service.service_id == personal)
        );

        let human_catalog = crate::services::mcp_service::load_operation_catalog(
            &f.state.db,
            &f.state.node_ws_manager,
            &f.owner,
            mcp_service::NodeScope::Unrestricted,
            mcp_service::ServiceScope::Unrestricted,
        )
        .await
        .unwrap();
        assert!(
            human_catalog
                .services
                .iter()
                .any(|service| service.service_id == personal)
        );
        assert!(
            !human_catalog
                .services
                .iter()
                .any(|service| service.service_id == organization)
        );
        assert_eq!(human_catalog.diagnostics.shadowed_connections, 1);

        let nyxbot_row = crate::services::assistant_authority_tests::new_orchestrator(
            &f.state,
            &f.owner,
            "Use my connected services",
        )
        .await;
        let nyxbot_credential =
            crate::services::assistant_agent_credential_service::load_for_conversation(
                &f.state.db,
                &f.state.encryption_keys,
                &f.owner,
                &nyxbot_row.id,
            )
            .await
            .unwrap()
            .unwrap();
        let mut nyxbot_headers = HeaderMap::new();
        nyxbot_headers.insert("x-api-key", nyxbot_credential.raw_key.parse().unwrap());
        let nyxbot = authenticate_mcp(&f.state, &nyxbot_headers, false)
            .await
            .unwrap();
        let nyxbot_catalog = crate::services::mcp_service::load_operation_catalog(
            &f.state.db,
            &f.state.node_ws_manager,
            &f.owner,
            mcp_node_scope(&nyxbot),
            mcp_service_scope(&nyxbot),
        )
        .await
        .unwrap();
        assert!(
            nyxbot_catalog
                .services
                .iter()
                .any(|service| service.service_id == personal)
        );
        assert!(
            !nyxbot_catalog
                .services
                .iter()
                .any(|service| service.service_id == organization)
        );
        assert_eq!(nyxbot_catalog.diagnostics.shadowed_connections, 1);

        let (_, nyxbot_key, credential_id) =
            crate::services::key_service::validate_api_key(&f.state.db, &nyxbot_credential.raw_key)
                .await
                .unwrap();
        let rest =
            crate::mw::auth::api_key_auth_user(&f.state.db, &nyxbot_key, credential_id, None, None)
                .await
                .unwrap();
        let axum::Json(config) =
            crate::handlers::mcp::get_mcp_config(axum::extract::State(f.state.clone()), rest)
                .await
                .unwrap();
        assert!(
            config
                .services
                .iter()
                .any(|service| service.service_id == personal)
        );
        assert!(
            !config
                .services
                .iter()
                .any(|service| service.service_id == organization)
        );
        assert_eq!(config.diagnostics.shadowed_connections, 1);
        f.state.db.drop().await.unwrap();
    }
}

#[cfg(test)]
mod typed_outcome_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn trusted_policy_refusal_preserves_error_result_without_activity_failure() {
        let refusal = json!({
            "error": "acknowledgement_required",
            "acknowledgement_id": "fixture",
        })
        .to_string();
        let content = vec![json!({"type":"text","text":refusal})];
        let result = json!({"content":content,"isError":true});
        let digest = result_digest(&result).0;

        for is_policy_refusal in [false, true] {
            for (is_sse, mut response) in [
                (false, content_result(Some(json!(1)), content.clone(), true)),
                (
                    true,
                    content_result_with_notifications(
                        Some(json!(1)),
                        content.clone(),
                        true,
                        vec![json!({"method":"notifications/tools/list_changed"})],
                    ),
                ),
            ] {
                classify_service_tool_response(&mut response, is_policy_refusal, None, None);
                assert!(!tool_succeeded(&response));
                assert_eq!(tool_failure(&response).is_none(), is_policy_refusal);
                if is_policy_refusal {
                    assert!(
                        response
                            .extensions()
                            .get::<crate::models::assistant_conversation::ToolFailure>()
                            .is_none()
                    );
                } else {
                    assert_eq!(tool_failure(&response).unwrap().kind, "tool_error");
                }
                assert_eq!(
                    response.extensions().get::<ToolResultDigest>().unwrap().0,
                    digest
                );

                let body = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let wire = std::str::from_utf8(&body).unwrap();
                let payload = if is_sse {
                    wire.lines()
                        .find_map(|line| line.strip_prefix("data: "))
                        .unwrap()
                } else {
                    wire
                };
                let rpc: serde_json::Value = serde_json::from_str(payload).unwrap();
                assert_eq!(rpc["result"], result);
            }
        }
    }

    #[test]
    fn missing_live_activity_only_exempts_discovery_operations() {
        for name in [
            "nyx__search_tools",
            "nyx__discover_services",
            "nyx__list_connected_services",
        ] {
            assert!(untracked_discovery_allowed(Some(name)));
        }
        for name in [
            "drive__upload",
            "nyx__machine_browser",
            "nyx__request_approval",
            "",
            "nyx__search_tools_evil",
        ] {
            assert!(!untracked_discovery_allowed(Some(name)));
        }
        assert!(!untracked_discovery_allowed(None));
    }

    #[test]
    fn every_mcp_response_family_uses_typed_outcome_not_http_status() {
        for error in [false, true] {
            for response in [
                tool_result(Some(json!(1)), "fixture", error),
                content_result(
                    Some(json!(1)),
                    vec![json!({"type":"text","text":"fixture"})],
                    error,
                ),
                tool_result_with_notifications(
                    Some(json!(1)),
                    "fixture",
                    error,
                    vec![json!({"method":"notifications/tools/list_changed"})],
                ),
                rpc_success(Some(json!(1)), json!({"content":[],"isError":error})),
            ] {
                assert_eq!(response.status(), StatusCode::OK);
                assert_eq!(tool_succeeded(&response), !error);
            }
        }
        let error = rpc_error(Some(json!(1)), -32601, "Unknown tool");
        assert_eq!(error.status(), StatusCode::OK);
        assert!(!tool_succeeded(&error));
        assert!(!tool_succeeded(
            &StatusCode::INTERNAL_SERVER_ERROR.into_response()
        ));
        // Missing typed provenance must not invent a successful tool outcome.
        assert!(!tool_succeeded(&StatusCode::OK.into_response()));
    }

    #[tokio::test]
    async fn non_machine_tool_error_is_recorded_as_error_on_live_turn() {
        let f =
            crate::services::assistant_authority_tests::orchestrator_fixture("typed_mcp_activity")
                .await;
        let auth = super::machine_mcp_tests::authenticated_machine_chat(&f).await;
        let response = Box::pin(handle_tools_call(
            &f.state,
            &auth,
            None,
            &JsonRpcRequest {
                jsonrpc: JSONRPC_VERSION.into(),
                id: Some(json!(1)),
                method: "tools/call".into(),
                params: Some(json!({"name":"nyx__call_tool","arguments":{}})),
            },
            false,
            crate::services::billing::route_inventory::internal_node_dispatch_permit(),
        ))
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!tool_succeeded(&response));
        let row = crate::services::assistant_nyxagent::get(&f.state.db, &f.owner, &f.row.id)
            .await
            .unwrap();
        assert_eq!(
            row.active_turn.unwrap().activities.last().unwrap().status,
            "error"
        );
        f.state.db.drop().await.unwrap();
    }
}

#[cfg(test)]
mod skill_authoring_discovery_tests {
    use super::*;
    use crate::{
        models::{assistant_conversation::AgentRole, feature_flag_override},
        services::{
            assistant_acknowledgement_service::ChatAuthority,
            assistant_agent_learning,
            feature_flag_service::{self, FlagTarget},
        },
        test_utils::{connect_test_database_with_command_handler, test_app_state},
    };
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    fn chat_auth(role: AgentRole, guest: bool) -> McpAuthContext {
        let mut auth = McpAuthContext::user("owner".into(), AuthMethod::ApiKey);
        auth.is_api_key = true;
        auth.api_key_id = Some("chat-key".into());
        auth.chat = Some(ChatAuthority {
            guild: None,
            key_version: 0,
            turn_usage: None,
            voice_parent_conversation_id: None,
            channel_guest: None,
            platform_model_context: None,
            automation_work: None,
            execution_group_id: None,
            execution_unsupported: false,
            execution_voice_task: false,
            execution_task: None,
            execution_permission: None,
            business_system_success: false,
            collaboration_thread: false,
            channel_adapter_origin: None,
            invocation_controlled: false,
            invocation_id: None,
            platform_thread: false,
            platform_origin: None,
            report_to: None,
            with_nyxbot: false,
            org_agent_access: None,
            turn_id: Some("turn".into()),
            turn_stopped: false,
            turn_live: true,
            machine_node_ids: Vec::new(),
            saved_login_ids: Vec::new(),
            conversation_id: "conversation".into(),
            user_id: auth.user_id.clone(),
            api_key_id: "chat-key".into(),
            role,
            agent_id: "agent".into(),
            agent_name: "agent".into(),
            guest,
            confirmation_policy: None,
        });
        auth
    }

    async fn observed_state(name: &str) -> (AppState, Arc<AtomicUsize>) {
        let reads = Arc::new(AtomicUsize::new(0));
        let observed = reads.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && event.command.get_str("find").ok()
                    == Some(feature_flag_override::COLLECTION_NAME)
                && event
                    .command
                    .get_document("filter")
                    .ok()
                    .and_then(|filter| filter.get_str("flag_key").ok())
                    == Some(assistant_agent_learning::FLAG_KEY)
            {
                observed.fetch_add(1, Ordering::SeqCst);
            }
        });
        let db = connect_test_database_with_command_handler(name, handler)
            .await
            .expect("MongoDB required");
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                "owner",
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        (test_app_state(db), reads)
    }

    async fn tool_names(state: &AppState, auth: &McpAuthContext) -> Vec<String> {
        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(serde_json::json!(1)),
            method: "tools/list".into(),
            params: None,
        };
        let response = Box::pin(handle_tools_list(state, auth, None, &request)).await;
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(value.get("error").is_none(), "{value}");
        value["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_owned())
            .collect()
    }

    #[tokio::test]
    async fn generated_artifacts_ineligible_discovery_adds_no_flag_reads_and_off_call_stays_unknown()
     {
        let reads = Arc::new(AtomicUsize::new(0));
        let observed = reads.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && event.command.get_str("find").ok()
                    == Some(feature_flag_override::COLLECTION_NAME)
            {
                observed.fetch_add(1, Ordering::SeqCst);
            }
        });
        let db = connect_test_database_with_command_handler("artifactparity2037", handler)
            .await
            .unwrap();
        let state = test_app_state(db);
        let mut group = chat_auth(AgentRole::Orchestrator, false);
        group.chat.as_mut().unwrap().execution_group_id = Some("group".into());
        let mut platform = chat_auth(AgentRole::Orchestrator, false);
        platform.chat.as_mut().unwrap().platform_thread = true;
        for auth in [
            chat_auth(AgentRole::Orchestrator, true),
            group,
            platform,
            McpAuthContext::user("owner".into(), AuthMethod::ApiKey),
        ] {
            reads.store(0, Ordering::SeqCst);
            if let Some(chat) = auth.chat.as_ref() {
                assert!(!artifacts_enabled(&state, chat).await);
            }
            assert_eq!(reads.load(Ordering::SeqCst), 0);
            let names = tool_names(&state, &auth).await;
            assert!(!names.iter().any(|n| n == "nyx__artifact_delivery"));
        }
        reads.store(0, Ordering::SeqCst);
        let auth = McpAuthContext::user("owner".into(), AuthMethod::ApiKey);
        let request = JsonRpcRequest {
            jsonrpc: JSONRPC_VERSION.into(),
            id: Some(serde_json::json!(1)),
            method: "tools/call".into(),
            params: Some(serde_json::json!({"name":"nyx__artifact_delivery","arguments":{}})),
        };
        let response = dispatch_tools_call(
            &state,
            &auth,
            None,
            &request,
            false,
            crate::services::billing::route_inventory::internal_node_dispatch_permit(),
        )
        .await;
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value["result"]["content"][0]["text"],
            "Unknown tool: nyx__artifact_delivery. Use nyx__search_tools to find and activate tools."
        );
        assert_eq!(
            state
                .db
                .collection::<mongodb::bson::Document>(
                    crate::models::assistant_acknowledgement::COLLECTION_NAME
                )
                .count_documents(mongodb::bson::doc! {})
                .await
                .unwrap(),
            0
        );
        state.db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn generated_recovery_disabled_direct_and_wrapped_calls_keep_main_unknown_responses() {
        let f =
            crate::services::assistant_authority_tests::orchestrator_fixture("artifact_off_calls")
                .await;
        let auth = super::machine_mcp_tests::authenticated_machine_chat(&f).await;
        for (name, arguments, expected) in [
            (
                "nyx__artifact_delivery",
                serde_json::json!({}),
                "Unknown tool: nyx__artifact_delivery. Use nyx__search_tools to find and activate tools.",
            ),
            (
                "nyx__call_tool",
                serde_json::json!({"tool_name":"nyx__artifact_delivery","arguments_json":"{}"}),
                "Unknown tool: nyx__artifact_delivery. Use nyx__search_tools to find available tools.",
            ),
        ] {
            let response = dispatch_tools_call(
                &f.state,
                &auth,
                None,
                &JsonRpcRequest {
                    jsonrpc: JSONRPC_VERSION.into(),
                    id: Some(serde_json::json!(1)),
                    method: "tools/call".into(),
                    params: Some(serde_json::json!({"name":name,"arguments":arguments})),
                },
                false,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            )
            .await;
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["result"]["content"][0]["text"], expected);
        }
        assert_eq!(
            f.state
                .db
                .collection::<mongodb::bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(
                    mongodb::bson::doc! {"event_data.tool_name":"nyx__artifact_delivery"}
                )
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            f.state
                .db
                .collection::<mongodb::bson::Document>(
                    crate::models::assistant_acknowledgement::COLLECTION_NAME
                )
                .count_documents(mongodb::bson::doc! {})
                .await
                .unwrap(),
            0
        );
        f.state.db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn generated_recovery_preflight_missing_frozen_target_never_audits_or_prompts_or_falls_back()
     {
        let f =
            crate::services::assistant_authority_tests::orchestrator_fixture("artifact_preflight")
                .await;
        let auth = super::machine_mcp_tests::authenticated_machine_chat(&f).await;
        let messages = f.state.db.collection::<mongodb::bson::Document>(
            crate::models::assistant_message::COLLECTION_NAME,
        );
        assert_eq!(messages.update_one(mongodb::bson::doc!{"conversation_id":&f.row.id,"role":"user","turn_id":f.chat.turn_id.as_deref()},mongodb::bson::doc!{"$set":{"turn_metadata.artifact_recovery_target":"purged-newest"}}).await.unwrap().matched_count,1);
        f.state.db.collection::<mongodb::bson::Document>(crate::models::generated_artifact::DELIVERIES)
            .insert_one(mongodb::bson::doc!{"_id":"older","user_id":&f.owner,"conversation_id":&f.row.id,"seq":0}).await.unwrap();
        assert!(matches!(
            crate::services::generated_artifacts::preflight_for_chat(
                &f.state.db,
                auth.chat.as_ref().unwrap(),
                &serde_json::json!({}),
            )
            .await,
            Err(crate::errors::AppError::NotFound(_))
        ));
        for arguments in [
            serde_json::json!({"message_id":"older"}),
            serde_json::json!({}),
        ] {
            let response =
                handle_artifact_delivery(&f.state, &auth, &arguments, Some(serde_json::json!(1)))
                    .await;
            let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap();
            let value: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert!(
                value.get("error").is_some() || value["result"]["isError"] == true,
                "{value}"
            );
        }
        // A later head cannot change the target frozen by the owner request.
        use mongodb::bson::{Document, doc};
        let now = chrono::Utc::now();
        messages.update_one(doc!{"conversation_id":&f.row.id,"role":"user","turn_id":f.chat.turn_id.as_deref()},doc!{"$set":{"seq":10_i64,"turn_metadata.artifact_recovery_target":"expired-newest"}}).await.unwrap();
        f.state.db.collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(doc!{"_id":&f.row.id},doc!{"$set":{"active_turn.initiating_message_seq":10_i64,"artifact_head":{"message_id":"arrived-later","seq":12_i64}}}).await.unwrap();
        let delivery = crate::models::generated_artifact::Delivery {
            message_id: "expired-newest".into(),
            user_id: f.owner.clone(),
            conversation_id: f.row.id.clone(),
            originating_turn_id: "source-turn".into(),
            event_turn_id: "event-turn".into(),
            watch_id: "expired-watch".into(),
            operation_id: "expired-operation".into(),
            source_result_identity: "expired-result".into(),
            expires_at: now - chrono::Duration::seconds(1),
            purge_after: now + chrono::Duration::days(30),
            seq: 8,
            attachment_ids: Vec::new(),
        };
        let deliveries = f
            .state
            .db
            .collection::<Document>(crate::models::generated_artifact::DELIVERIES);
        deliveries
            .insert_one(mongodb::bson::to_document(&delivery).unwrap())
            .await
            .unwrap();
        deliveries.insert_many((0..128).map(|n|doc!{"_id":format!("unrelated-{n}"),"user_id":&f.owner,"conversation_id":"other-conversation","seq":n,"watch_id":format!("unrelated-watch-{n}"),"event_turn_id":format!("unrelated-event-{n}")})).await.unwrap();
        messages.insert_one(doc!{"_id":"expired-newest","user_id":&f.owner,"conversation_id":&f.row.id,"turn_id":"event-turn","role":"assistant","origin":"event","seq":8_i64,"text":"saved result","status":"completed","created_at":mongodb::bson::DateTime::now(),"attachments":[]}).await.unwrap();
        assert!(matches!(
            crate::services::generated_artifacts::preflight_for_chat(
                &f.state.db,
                auth.chat.as_ref().unwrap(),
                &serde_json::json!({}),
            )
            .await,
            Err(crate::errors::AppError::AssistantAttachmentExpired)
        ));
        let explain=f.state.db.run_command(doc!{"explain":{"find":crate::models::generated_artifact::DELIVERIES,"filter":{"_id":"expired-newest","user_id":&f.owner,"conversation_id":&f.row.id,"seq":{"$lt":10_i64}}},"verbosity":"executionStats"}).await.unwrap();
        let stats = explain.get_document("executionStats").unwrap();
        assert_eq!(
            stats
                .get_i64("totalDocsExamined")
                .or_else(|_| stats.get_i32("totalDocsExamined").map(i64::from))
                .unwrap(),
            1
        );
        assert!(
            stats
                .get_i64("totalKeysExamined")
                .or_else(|_| stats.get_i32("totalKeysExamined").map(i64::from))
                .unwrap()
                <= 1
        );
        assert_eq!(
            f.state
                .db
                .collection::<mongodb::bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(
                    mongodb::bson::doc! {"event_data.tool_name":"nyx__artifact_delivery"}
                )
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            f.state
                .db
                .collection::<mongodb::bson::Document>(
                    crate::models::assistant_acknowledgement::COLLECTION_NAME
                )
                .count_documents(mongodb::bson::doc! {})
                .await
                .unwrap(),
            0
        );
        f.state.db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn only_owner_agent_tools_list_reads_authoring_flag() {
        let (state, reads) = observed_state("authoring_discovery_reads").await;
        feature_flag_service::set_platform_override(
            &state.db,
            assistant_agent_learning::FLAG_KEY,
            &FlagTarget::User("owner".into()),
            true,
            "owner",
        )
        .await
        .unwrap();
        // Guests and non-chat callers never read the flag or see the tool.
        for auth in [
            chat_auth(AgentRole::Orchestrator, true),
            chat_auth(AgentRole::Subagent, true),
            McpAuthContext::user("owner".into(), AuthMethod::ApiKey),
        ] {
            reads.store(0, Ordering::SeqCst);
            let names = Box::pin(tool_names(&state, &auth)).await;
            assert_eq!(reads.load(Ordering::SeqCst), 0);
            assert!(!names.iter().any(|name| name == "nyxid__draft_agent_skill"));
        }
        // Owner NyxBot and specialist chats (specialists draft for themselves).
        for role in [AgentRole::Orchestrator, AgentRole::Subagent] {
            reads.store(0, Ordering::SeqCst);
            let auth = chat_auth(role, false);
            let names = Box::pin(tool_names(&state, &auth)).await;
            assert_eq!(reads.load(Ordering::SeqCst), 1);
            assert!(names.iter().any(|name| name == "nyxid__draft_agent_skill"));
        }
        state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn failed_authoring_flag_read_preserves_other_tools() {
        let (state, reads) = observed_state("authoring_discovery_failure").await;
        // A matching malformed record makes flag deserialization fail without
        // disturbing catalog reads, demonstrating the isolated failure boundary.
        state
            .db
            .collection::<mongodb::bson::Document>(feature_flag_override::COLLECTION_NAME)
            .insert_one(mongodb::bson::doc! {
                "_id": "malformed-flag", "flag_key": assistant_agent_learning::FLAG_KEY,
                "enabled": true, "target_kind": "unknown"
            })
            .await
            .unwrap();
        assert!(
            crate::services::assistant_skill_authoring::enabled(&state.db, "owner")
                .await
                .is_err()
        );
        reads.store(0, Ordering::SeqCst);
        let auth = chat_auth(AgentRole::Orchestrator, false);
        let names = Box::pin(tool_names(&state, &auth)).await;
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert!(!names.iter().any(|name| name == "nyxid__draft_agent_skill"));
        for preserved in [
            "nyxid__list_subagents",
            "nyxid__remember",
            "nyxid__settings_link",
        ] {
            assert!(names.iter().any(|name| name == preserved), "{preserved}");
        }
        // The same fallback applies to catalog loading for tool calls.
        let services = Box::pin(load_all_services_for_meta_tools(&state, &auth))
            .await
            .unwrap();
        let native = services
            .iter()
            .find(|service| service.service_slug == "nyxid")
            .unwrap();
        assert!(
            native
                .endpoints
                .iter()
                .any(|endpoint| endpoint.name == "list_subagents")
        );
        assert!(
            !native
                .endpoints
                .iter()
                .any(|endpoint| endpoint.name == "draft_agent_skill")
        );
        state.db.drop().await.unwrap();
    }
}

#[cfg(test)]
#[path = "mcp_delegation_tests.rs"]
mod delegation_tests;

#[cfg(test)]
mod image_note_tests {
    use super::*;
    #[test]
    fn image_notes_cover_destinations_audiences_capabilities_and_names() {
        for destination in [
            ImageNoteDestination::App,
            ImageNoteDestination::Group {
                group_id: "group".into(),
            },
            ImageNoteDestination::AppViaTrigger,
            ImageNoteDestination::Trigger {
                run_id: "run".into(),
            },
            ImageNoteDestination::Chat {
                platform: "telegram-new".into(),
                threads: 2,
            },
            ImageNoteDestination::Chat {
                platform: "feishu".into(),
                threads: 1,
            },
            ImageNoteDestination::TriggerChat {
                platform: "lark".into(),
            },
        ] {
            for guest in [false, true] {
                for supported in [false, true] {
                    let note = image_note(&destination, guest, supported, 2);
                    assert!(!note.contains("Delivered"));
                    assert!(!note.contains("shown below"));
                    assert_eq!(
                        note.contains("include_images"),
                        !guest
                            && matches!(
                                &destination,
                                ImageNoteDestination::App
                                    | ImageNoteDestination::Group { .. }
                                    | ImageNoteDestination::AppViaTrigger
                            )
                    );
                    assert!(note.contains("do not describe its contents before you have seen it"));
                    match &destination {
                        ImageNoteDestination::Chat { platform, .. } => {
                            assert!(note.contains(
                                &crate::services::channel_platform::platform_name(platform)
                            ));
                            assert_eq!(note.contains("never to anyone else"), guest);
                            if supported {
                                assert!(note.contains("before your reply text"));
                                assert!(note.contains("do not promise delivery yourself"));
                                assert!(note.contains("2 other chat(s)"));
                            } else if guest {
                                assert!(
                                    !note.contains("available under this reply in the NyxID app")
                                );
                            }
                        }
                        ImageNoteDestination::TriggerChat { .. } => {
                            assert!(note.contains("automation's thread"));
                            assert!(!note.contains("never to anyone else"));
                        }
                        _ => assert!(note.contains("under your reply in the NyxID app")),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod image_handler_tests {
    use super::*;
    use crate::services::assistant_nyxagent as engine;
    use bson::doc;
    use serde_json::json;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::path};

    #[tokio::test]
    async fn mcp_tool_image_handler_uses_live_channel_group_trigger_and_stop_notes() {
        for destination in ["channel", "guest", "group", "trigger", "stopped"] {
            let f = if destination == "guest" {
                crate::services::assistant_authority_tests::fixture("mcp_image_note_guest").await
            } else {
                crate::services::assistant_authority_tests::orchestrator_fixture(
                    "mcp_image_note_handler",
                )
                .await
            };
            let server = MockServer::start().await;
            let dispatched = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let observed = dispatched.clone();
            Mock::given(path("/image"))
                .respond_with(move |_request: &wiremock::Request| {
                    observed.store(true, std::sync::atomic::Ordering::SeqCst);
                    ResponseTemplate::new(200)
                        .set_delay(std::time::Duration::from_millis(250))
                        .insert_header("content-type", "image/png")
                        .set_body_bytes(b"\x89PNG\r\n\x1a\npixels".to_vec())
                })
                .expect(1)
                .mount(&server)
                .await;
            let mut service = crate::models::downstream_service::test_helpers::dummy_service();
            service.id = uuid::Uuid::new_v4().to_string();
            service.slug = "image-fixture".into();
            service.base_url = server.uri();
            service.service_category = "internal".into();
            service.requires_user_credential = false;
            service.auth_method = "none".into();
            service.credential_encrypted.clear();
            service.forward_access_token = false;
            service.inject_delegation_token = false;
            f.state
                .db
                .collection::<crate::models::downstream_service::DownstreamService>(
                    crate::models::downstream_service::COLLECTION_NAME,
                )
                .insert_one(&service)
                .await
                .unwrap();
            let date = bson::DateTime::now();
            f.state.db.collection::<bson::Document>(crate::models::service_endpoint::COLLECTION_NAME).insert_one(doc! {
                "_id":uuid::Uuid::new_v4().to_string(),"service_id":&service.id,"name":"snapshot","method":"GET","path":"/image",
                "is_active":true,"request_body_required":false,"supports_idempotency_key":false,"operation_generation":1,"created_at":date,"updated_at":date,
            }).await.unwrap();
            let mut fields = doc! {};
            match destination {
                "channel" | "guest" => {
                    fields.insert("active_turn.origin", "channel");
                    fields.insert(
                        "active_turn.asked_from",
                        doc! {"nyxbot_channel_id":"channel","partition":"chat","platform":"feishu"},
                    );
                    fields.insert(
                        "channel",
                        doc! {"nyxbot_channel_id":"channel","partition":"chat","platform":"feishu"},
                    );
                }
                "group" => {
                    fields.insert("group_id", "group");
                }
                "trigger" => {
                    fields.insert("active_turn.origin", "trigger");
                    fields.insert("active_turn.trigger_run_id", "run");
                    f.state.db.collection::<bson::Document>(crate::models::nyxbot_channel::COLLECTION_NAME).insert_one(doc! {
                        "_id":"channel","user_id":&f.owner,"channel_bot_id":"bot","platform":"telegram-new","bot_label":"bot","transport":"direct",
                        "status":"active","route_api_key_id":"route","created_at":date,"updated_at":date,
                    }).await.unwrap();
                    f.state.db.collection::<bson::Document>(crate::models::nyxbot_channel::THREADS_COLLECTION_NAME).insert_one(doc! {
                        "_id":"chat","channel_id":"channel","user_id":&f.owner,"partition":"chat","platform_chat_id":"123","created_at":date,"updated_at":date,
                    }).await.unwrap();
                    f.state.db.collection::<bson::Document>(crate::models::trigger_run::COLLECTION_NAME).insert_one(doc! {
                        "_id":"run","trigger_id":"trigger","user_id":&f.owner,"scheduled_at":date,"deadline":date,"outcome":"started","fence":"test",
                        "lease_until":date,"expires_at":date,"deliver_to":{"type":"chat","chat_id":"chat"},
                    }).await.unwrap();
                }
                "stopped" => {}
                _ => unreachable!(),
            }
            if destination == "guest" {
                crate::services::assistant_team_service::set_grants(
                    &f.state.db,
                    &f.owner,
                    &f.chat.agent_id,
                    crate::services::assistant_team_service::GrantChange::Add(
                        crate::models::assistant_agent::AgentGrants {
                            platform_service_ids: vec![service.id.clone()],
                            ..Default::default()
                        },
                    ),
                )
                .await
                .unwrap();
                f.state
                    .db
                    .collection::<bson::Document>(
                        crate::models::assistant_conversation::COLLECTION_NAME,
                    )
                    .update_one(doc! {"_id":&f.row.id}, doc! {"$set":{"guest_turn":true}})
                    .await
                    .unwrap();
            }
            // Authenticate before changing the destination to keep the same
            // conversation key and dispatch authority throughout the call.
            let mut auth = super::machine_mcp_tests::authenticated_machine_chat(&f).await;
            auth.allow_all_services = true;
            f.state
                .db
                .collection::<bson::Document>(
                    crate::models::assistant_conversation::COLLECTION_NAME,
                )
                .update_one(doc! {"_id":&f.row.id}, doc! {"$set":fields})
                .await
                .unwrap();
            let stopper = if destination == "stopped" {
                let db = f.state.db.clone();
                let conversation = f.row.id.clone();
                // Stop races an already dispatched tool, so the handler reaches
                // attach_image with its originally authenticated live authority.
                Some(tokio::spawn(async move {
                    tokio::time::timeout(std::time::Duration::from_secs(2), async {
                        while !dispatched.load(std::sync::atomic::Ordering::SeqCst) {
                            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                        }
                    })
                    .await
                    .expect("tool request dispatched before Stop");
                    db.collection::<bson::Document>(
                        crate::models::assistant_conversation::COLLECTION_NAME,
                    )
                    .update_one(
                        doc! {"_id":&conversation},
                        doc! {"$set":{"active_turn.stop_requested":true}},
                    )
                    .await
                    .unwrap();
                }))
            } else {
                None
            };
            let response = Box::pin(handle_tools_call(
                &f.state,
                &auth,
                None,
                &JsonRpcRequest {
                    jsonrpc: JSONRPC_VERSION.into(),
                    id: Some(json!(1)),
                    method: "tools/call".into(),
                    params: Some(json!({"name":"image-fixture__snapshot","arguments":{}})),
                },
                false,
                crate::services::billing::route_inventory::internal_node_dispatch_permit(),
            ))
            .await;
            if let Some(stopper) = stopper {
                stopper.await.unwrap();
            }
            let bytes = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["result"]["isError"], false, "{destination}: {body}");
            let content = body["result"]["content"].as_array().unwrap();
            assert_eq!(content.len(), 1);
            let note = content[0]["text"].as_str().unwrap();
            assert!(!note.contains("Delivered"));
            assert!(!note.contains("shown below"));
            match destination {
                "channel" => {
                    assert!(note.contains("Feishu"));
                    assert!(note.contains("before your reply text"));
                }
                "guest" => {
                    assert!(note.contains("Feishu"));
                    assert!(note.contains("before your reply text"));
                    assert!(note.contains("only to that chat and never to anyone else"));
                }
                "group" => assert!(note.contains("under your reply in the NyxID app")),
                "trigger" => {
                    assert!(note.contains("automation's result"));
                    assert!(note.contains("Telegram"));
                }
                "stopped" => assert!(note.contains("turn was stopped")),
                _ => unreachable!(),
            }
            let row = engine::get(&f.state.db, &f.owner, &f.row.id).await.unwrap();
            assert_eq!(
                row.active_turn.unwrap().attachments.len(),
                usize::from(destination != "stopped")
            );
            server.verify().await;
            f.state.db.drop().await.unwrap();
        }
    }
}

#[cfg(test)]
#[path = "mcp_resource_tests.rs"]
mod resource_tests;

#[cfg(test)]
#[path = "approval_default_tests.rs"]
mod approval_default_tests;

#[cfg(test)]
#[path = "mcp_attachment_upload_tests.rs"]
mod attachment_upload_tests;

#[cfg(test)]
#[path = "mcp_lark_base_tests.rs"]
mod lark_base_tests;

#[cfg(test)]
#[path = "mcp_lark_im_tests.rs"]
mod lark_im_tests;

#[cfg(test)]
mod schedule_retry_identity_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn schedule_retry_identity_ignores_approval_handle_and_wrapper_only() {
        let args = json!({"label":"QA", "instruction":"Say hello", "schedule":{"kind":"at","at":"2099-12-31T15:00:00Z"}});
        let direct = json!({"name":"nyxid__create_schedule","arguments":args});
        let mut approved = direct.clone();
        approved["arguments"]["acknowledgement_id"] = json!("one-use-card");
        let wrapped = json!({"name":"nyx__call_tool", "arguments":{
            "tool_name":"nyxid__create_schedule", "arguments_json":approved["arguments"].to_string()}});
        assert_eq!(chat_retry_digest(&direct), chat_retry_digest(&approved));
        assert_eq!(chat_retry_digest(&direct), chat_retry_digest(&wrapped));
        assert_ne!(
            chat_activity_digest(&direct),
            chat_activity_digest(&approved)
        );
        approved["arguments"]["label"] = json!("Different automation");
        assert_ne!(chat_retry_digest(&direct), chat_retry_digest(&approved));
        let other =
            json!({"name":"service__write", "arguments":{"acknowledgement_id":"provider-field"}});
        let changed = json!({"name":"service__write", "arguments":{"acknowledgement_id":"different-provider-field"}});
        assert_ne!(chat_retry_digest(&other), chat_retry_digest(&changed));
    }
}

#[cfg(test)]
#[path = "mcp_offline_grant_tests.rs"]
mod mcp_offline_grant_tests;

#[cfg(test)]
mod broad_enrollment_tests {
    use super::*;
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn two_issuers_mcp_authentication() {
        let db = crate::test_utils::connect_transaction_test_database("mcp_issuers").await;
        let mut state = crate::test_utils::test_app_state(db.clone());
        state.config.base_url = "https://new.example".into();
        state.config.jwt_issuer = "https://old.example".into();
        state.config.domain_aliases.base_urls = vec![state.config.jwt_issuer.clone()];
        state.config.domain_aliases.jwt_audience = Some(state.config.jwt_issuer.clone());
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        for name in [
            "https://old.example",
            "https://new.example",
            "https://unknown.example",
        ] {
            let mut config = state.config.clone();
            config.jwt_issuer = name.into();
            config.domain_aliases.jwt_audience = Some(name.into());
            let session = crate::services::token_service::create_session_and_issue_tokens(
                &db,
                &config,
                &state.jwt_keys,
                &owner,
                None,
                None,
            )
            .await
            .unwrap();
            let mut headers = HeaderMap::new();
            headers.insert(
                "authorization",
                format!("Bearer {}", session.access_token).parse().unwrap(),
            );
            assert_eq!(
                authenticate_mcp(&state, &headers, false).await.is_ok(),
                name != "https://unknown.example"
            );
        }
    }

    #[tokio::test]
    async fn global_mcp_auth_uses_loaded_person_and_adds_no_reads() {
        let reads = Arc::new(Mutex::new(Vec::new()));
        let observed = reads.clone();
        let handler = EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && let Ok(collection) = event.command.get_str("find")
            {
                observed.lock().unwrap().push(collection.to_owned());
            }
        });
        let db = crate::test_utils::connect_test_database_with_command_handler(
            "broad_mcp_auth",
            handler,
        )
        .await
        .unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let key = crate::services::key_service::create_api_key(
            &db,
            &owner,
            "mcp",
            "proxy",
            None,
            None,
            None,
            None,
            Some(true),
            Some(false),
            Some(true),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        let state = crate::test_utils::test_app_state(db);
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", key.full_key.parse().unwrap());
        reads.lock().unwrap().clear();
        let legacy = authenticate_mcp(&state, &headers, false).await.unwrap();
        assert!(legacy.execution_permission.is_none());
        let baseline = reads.lock().unwrap().clone();
        crate::services::execution_permission_dispatch::phase_b_tests::enroll_global(
            &state.db, &owner,
        )
        .await;
        reads.lock().unwrap().clear();
        let broad = authenticate_mcp(&state, &headers, false).await.unwrap();
        assert!(broad.execution_permission.is_some());
        assert_eq!(*reads.lock().unwrap(), baseline);
        state.db.drop().await.unwrap();
    }
}

#[cfg(test)]
#[path = "mcp_invocation_diagnostic_tests.rs"]
mod invocation_diagnostic_tests;

#[cfg(test)]
#[path = "mcp_sheets_tests.rs"]
mod sheets_tests;

#[cfg(test)]
#[path = "memory_write_tests.rs"]
mod memory_write_tests;

#[cfg(test)]
mod turn_trace_parity_tests {
    use super::*;
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::{
        collections::BTreeMap,
        sync::{Arc, Mutex},
    };

    #[tokio::test]
    async fn mcp_activity_and_error_command_count_parity() {
        let mut measured = Vec::new();
        for enabled in [false, true] {
            let mut f =
                crate::services::assistant_authority_tests::orchestrator_fixture("turn_trace_mcp")
                    .await;
            let auth = super::machine_mcp_tests::authenticated_machine_chat(&f).await;
            let commands = Arc::new(Mutex::new(BTreeMap::<String, usize>::new()));
            let recorded = commands.clone();
            let handler = EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event {
                    let collection = event.command.get_str(&event.command_name).unwrap_or("");
                    *recorded
                        .lock()
                        .unwrap()
                        .entry(format!("{}:{collection}", event.command_name))
                        .or_default() += 1;
                }
            });
            let monitored =
                crate::test_utils::connect_transaction_test_database_with_command_handler(
                    "turn_trace_monitor",
                    handler,
                )
                .await;
            f.state.db = monitored.client().database(f.state.db.name());
            commands.lock().unwrap().clear();
            let trace = enabled.then(|| {
                crate::turn_trace::TurnContext::for_turn(f.chat.turn_id.as_deref().unwrap())
                    .unwrap()
            });
            let response = crate::turn_trace::scope(
                trace,
                Box::pin(handle_tools_call(
                    &f.state,
                    &auth,
                    None,
                    &JsonRpcRequest {
                        jsonrpc: JSONRPC_VERSION.into(),
                        id: Some(serde_json::json!(1)),
                        method: "tools/call".into(),
                        params: Some(serde_json::json!({"name":"nyx__call_tool","arguments":{}})),
                    },
                    false,
                    crate::services::billing::route_inventory::internal_node_dispatch_permit(),
                )),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!tool_succeeded(&response));
            measured.push(commands.lock().unwrap().clone());
            f.state.db.drop().await.unwrap();
            monitored.drop().await.unwrap();
        }
        assert_eq!(measured[0], measured[1]);
        assert!(
            measured[0]
                .keys()
                .any(|key| key.starts_with("update:") || key.starts_with("findAndModify:"))
        );
        eprintln!("turn trace MCP command parity: {:?}", measured[0]);
    }
}

#[cfg(test)]
#[path = "mcp_lark_wiki_tests.rs"]
mod lark_wiki_tests;

#[cfg(test)]
mod decision_result_contract_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn trusted_decision_outcome_leaves_result_bytes_and_loop_guard_digest_unchanged() {
        let result =
            json!({"isError":true,"content":[{"type":"text","text":"acknowledgement_required"}]});
        let original = rpc_success(None, result.clone());
        let mut gated = rpc_success(None, result);
        let digest = gated
            .extensions()
            .get::<ToolResultDigest>()
            .unwrap()
            .0
            .clone();
        gated.extensions_mut().insert(ToolOutcome::DecisionRequired);
        assert!(!tool_succeeded(&gated));
        assert!(tool_failure(&gated).is_none());
        assert_eq!(
            original.extensions().get::<ToolResultDigest>().unwrap().0,
            digest
        );
        assert_eq!(
            gated.extensions().get::<ToolResultDigest>().unwrap().0,
            digest
        );
        assert_eq!(
            axum::body::to_bytes(original.into_body(), 4096)
                .await
                .unwrap(),
            axum::body::to_bytes(gated.into_body(), 4096).await.unwrap()
        );
    }
}

#[cfg(test)]
mod future_size_tests {
    use super::*;

    fn tools_call_future_size<F: std::future::Future>(
        _: impl FnOnce(
            &'static AppState,
            &'static McpAuthContext,
            Option<&'static str>,
            &'static JsonRpcRequest,
            bool,
            crate::services::billing::route_inventory::BillingEgressPermit,
        ) -> F,
    ) -> usize {
        std::mem::size_of::<F>()
    }

    #[test]
    fn diagnostic_boundary_keeps_tools_call_future_small() {
        // Measure the actual shared entry point without constructing a fixture
        // or polling it. Unrelated native tools must not embed Lark's child state.
        let size = tools_call_future_size(handle_tools_call);
        eprintln!("shared tools/call future: {size} bytes");
        assert!(
            size < 64 * 1024,
            "shared tools/call future grew to {size} bytes"
        );
    }
}

#[cfg(test)]
#[path = "mcp_image_publication_tests.rs"]
mod image_publication_tests;

#[cfg(test)]
#[path = "mcp_service_tool_outcome_tests.rs"]
pub(crate) mod service_tool_outcome_tests;

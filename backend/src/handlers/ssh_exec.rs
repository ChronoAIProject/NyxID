use axum::response::{IntoResponse, Response};
use axum::{
    Json,
    body::Body,
    extract::{ConnectInfo, Extension, Path, State},
    http::{HeaderMap, Request, header},
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::ssh_auth_mode::SshAuthMode;
use crate::models::{
    service_billing::{BillingMetric, PlatformUsage},
    usage_meter::CredentialClass,
};
use crate::mw::auth::AuthUser;
use crate::services::{
    audit_service, node_metrics_service, node_routing_service, node_service, operation_descriptor,
    ssh_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};

use super::ssh_tunnel::authorize_ssh_access_for_connection;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Maximum allowed timeout for SSH command execution (5 minutes).
const MAX_TIMEOUT_SECS: u32 = 300;

/// Maximum bytes captured per output stream (stdout / stderr).
const MAX_OUTPUT_BYTES: usize = 1_048_576; // 1 MB

/// SSH exec accepts an 8 KiB command plus its small JSON envelope.
const MAX_SSH_EXEC_REQUEST_BYTES: usize = 64 * 1024;

/// Commands (or fragments) that are unconditionally blocked.
const DANGEROUS_COMMANDS: &[&str] = &[
    "rm -rf /",
    "mkfs",
    "dd if=",
    "shutdown",
    "reboot",
    "halt",
    "init 0",
    ":(){ :|:& };:",
];

fn require_json_content_type(headers: &HeaderMap) -> AppResult<()> {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .and_then(|media_type| media_type.trim().split_once('/'))
        .is_some_and(|(type_, subtype)| {
            let subtype = subtype.trim();
            type_.trim().eq_ignore_ascii_case("application")
                && (subtype.eq_ignore_ascii_case("json")
                    || subtype.rsplit_once('+').is_some_and(|(name, suffix)| {
                        !name.is_empty() && suffix.eq_ignore_ascii_case("json")
                    }))
        });

    if is_json {
        Ok(())
    } else {
        Err(AppError::BadRequest(
            "SSH exec requires Content-Type: application/json".to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Request / Response
// ---------------------------------------------------------------------------

fn default_timeout() -> u32 {
    30
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SshExecRequest {
    /// Shell command to execute on the remote machine.
    pub command: String,
    /// SSH principal (Unix username) to run the command as.
    pub principal: String,
    /// Maximum execution time in seconds (default 30, max 300).
    #[serde(default = "default_timeout")]
    pub timeout_secs: u32,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SshExecResponse {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
    pub timed_out: bool,
}

// ---------------------------------------------------------------------------
// Handler
// ---------------------------------------------------------------------------

#[utoipa::path(
    post,
    path = "/api/v1/ssh/{service_id}/exec",
    params(
        ("service_id" = String, Path, description = "Downstream SSH service ID")
    ),
    request_body = SshExecRequest,
    responses(
        (status = 200, description = "Command execution result", body = SshExecResponse),
        (status = 400, description = "Validation error", body = crate::errors::ErrorResponse),
        (status = 413, description = "Request body too large", body = crate::errors::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::errors::ErrorResponse),
        (status = 404, description = "SSH service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "SSH"
)]
#[allow(clippy::too_many_arguments)]
pub async fn ssh_exec(
    State(state): State<AppState>,
    Extension(billing_route_policy): Extension<
        crate::services::billing::route_inventory::BillingRoutePolicy,
    >,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(service_id): Path<String>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    request: Request<Body>,
) -> AppResult<Response> {
    require_json_content_type(request.headers())?;
    let headers = request.headers().clone();
    let body_bytes =
        super::body_limit::read_request_body(request, MAX_SSH_EXEC_REQUEST_BYTES, "SSH exec")
            .await?;
    let body: SshExecRequest = serde_json::from_slice(&body_bytes)
        .map_err(|error| AppError::BadRequest(format!("Invalid SSH exec request: {error}")))?;

    let connection = if auth_user.assistant_chat.is_some() {
        Some(
            crate::services::assistant_native_execution::ssh_connection(
                &state,
                &auth_user.proxy_resolution_user_id(),
                &service_id,
            )
            .await?,
        )
    } else {
        None
    };
    let service_id = connection
        .as_ref()
        .and_then(|row| row.catalog_service_id.clone())
        .unwrap_or(service_id);
    let billing_egress_permit =
        crate::services::billing::route_inventory::enforce_billing_egress_classification(
            Some(billing_route_policy),
            crate::services::billing::BillingIngress::SshExec,
        )?;

    // -- Auth --
    let operation = operation_descriptor::build_ssh_descriptor(
        operation_descriptor::SshOperationKind::Exec,
        Some(&body.command),
    );
    auth_user
        .ensure_live_assistant_turn(&state.db, "ssh.exec")
        .await?;
    let auth_context = authorize_ssh_access_for_connection(
        &state,
        &auth_user,
        &service_id,
        &operation,
        connection.as_ref(),
    )
    .await?;

    let concurrency = crate::services::service_concurrency_service::acquire_policy(
        &state.db,
        auth_context.concurrency_policy.as_ref(),
        &auth_user.user_id.to_string(),
    )
    .await?;
    let work = Box::pin(async {
        let ssh_svc = ssh_service::get_ssh_service(&state.db, &service_id).await?;
        let service_slug = auth_context.service_slug.clone();
        let user_id = auth_user.user_id.to_string();
        if auth_context.mode == SshAuthMode::ProxyOnly {
            return Err(AppError::SshAuthModeUnsupportedForOperation(
                "ssh exec is not supported for proxy-only SSH services".to_string(),
            ));
        }
        if auth_context.mode == SshAuthMode::Cert && !ssh_svc.certificate_auth_enabled {
            return Err(AppError::SshAuthModeUnsupportedForOperation(
                "ssh exec requires certificate auth for cert-mode SSH services".to_string(),
            ));
        }

        // -- Validate principal --
        let principal = body.principal.trim().to_string();
        ssh_service::validate_principal(&principal)?;
        if !ssh_svc.allowed_principals.iter().any(|p| p == &principal) {
            return Err(AppError::Forbidden(
                "Requested SSH principal is not allowed for this service".to_string(),
            ));
        }

        // -- Validate timeout --
        let timeout_secs = body.timeout_secs.clamp(1, MAX_TIMEOUT_SECS);

        // -- Validate command --
        let command = body.command.trim().to_string();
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
        check_dangerous_command(&command)?;

        let decision = if let Some(connection) = connection.as_ref() {
            crate::services::assistant_native_execution::ssh_gate(&state, auth_user.assistant_chat.as_deref(), connection,
                &ssh_svc,
                &serde_json::json!({"command":command,"principal":principal,"timeout_secs":timeout_secs,
                    "acknowledgement_id":headers.get(crate::services::assistant_service_execution::ACK_HEADER).and_then(|v| v.to_str().ok())})).await?
        } else {
            crate::services::assistant_service_execution::Decision {
                admission: None,
                automatic: None,
                refusal: None,
            }
        };
        if let Some(refusal) = decision.refusal.as_ref() {
            return Ok((axum::http::StatusCode::CONFLICT, Json(refusal)).into_response());
        }

        // -- Session limiting --
        let session_guard = state.ssh_session_manager.try_acquire(&user_id).await?;

        let ip_address = Some(addr.ip().to_string());
        let user_agent = headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        // -- Require a node agent --
        // SSH commands are executed on the node agent, not the NyxID server.
        let node_route = if let Some(connection) = connection.as_ref() {
            crate::services::assistant_native_execution::ssh_route(&state, connection).await?
        } else {
            let node_route = node_routing_service::resolve_node_route(
                &state.db,
                &user_id,
                &service_id,
                &state.node_ws_manager,
            )
            .await
            .ok()
            .flatten();

            node_route.ok_or_else(|| {
                AppError::BadRequest(
                    "No node agent is bound to this SSH service. \
             Deploy a NyxID node agent and bind it to this service to execute commands."
                        .to_string(),
                )
            })?
        };
        let billing_resolution_user_id = auth_user.proxy_resolution_user_id();
        let credential_class = CredentialClass::NodeManaged;
        let billing_owner = state
            .billing
            .owner_resolver()
            .resolve_for_ordinary_execution(
                &billing_resolution_user_id,
                &auth_context.owner_user_id,
                credential_class,
            )
            .await?;
        let node_intent = if node_route.fallback_node_ids.is_empty() {
            crate::services::billing::NodeIntent::Node
        } else {
            crate::services::billing::NodeIntent::NodeWithFallback
        };
        let billing_ctx = crate::services::billing::BillingRouteContext::new(
            crate::services::billing::BillingIngress::SshExec,
            uuid::Uuid::new_v4().to_string(),
            billing_owner.owner_id,
            user_id.clone(),
            auth_user.api_key_id.clone(),
            None,
            Some(service_id.clone()),
            Some(service_slug.clone()),
            node_intent,
            "ssh".to_string(),
            credential_class,
            BillingMetric::Bytes,
            None,
            false,
        );
        let metered = state
            .billing
            .open(&billing_ctx)
            .await?
            .with_hold_lease(&state.db);
        let request_len = command.len() as i64;

        // -- Generate ephemeral SSH credentials for cert mode only (key + cert as strings, no files) --
        let ephemeral = if auth_context.mode == SshAuthMode::Cert {
            Some(
                super::ssh_web_terminal::generate_ephemeral_credentials(
                    &state,
                    &ssh_svc,
                    &service_id,
                    &user_id,
                    &principal,
                    false,
                )
                .await?,
            )
        } else {
            None
        };

        // -- Execute via node agent with failover --
        let all_node_ids: Vec<&str> = std::iter::once(node_route.node_id.as_str())
            .chain(node_route.fallback_node_ids.iter().map(|id| id.as_str()))
            .collect();

        let request_id = uuid::Uuid::new_v4().to_string();
        let mut last_error = None;
        let mut last_error_message = None;

        let mut nodes = all_node_ids.iter().peekable();
        let mut retry = None;
        let mut waited = false;
        while let Some(node_id) = retry.take().or_else(|| nodes.next()) {
            if let Some(chat) = auth_user.assistant_chat.as_deref() {
                if !node_routing_service::is_node_id_dispatchable(
                    &state.db,
                    node_id,
                    &state.node_ws_manager,
                )
                .await?
                {
                    continue;
                }
                match crate::services::assistant_native_execution::verify_ssh_node(
                    &state,
                    chat,
                    &connection
                        .as_ref()
                        .ok_or(AppError::AssistantTurnRequired)?
                        .id,
                    node_id,
                )
                .await
                {
                    Ok(()) => {}
                    Err(AppError::ApiKeyScopeForbidden(_)) => continue,
                    Err(error) => {
                        state
                            .billing
                            .reject_before_send(&metered, "assistant_authority_changed", false)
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
                            "SSH exec node signing secret resolution failed"
                        );
                        last_error_message = Some(format!("Signing secret error: {error}"));
                        continue;
                    }
                }
            } else {
                None
            };

            state.billing.mark_forwarded(&metered).await?;
            if let (Some(admission), Some(connection)) =
                (decision.admission.as_ref(), connection.as_ref())
            {
                let validation = async {
                    admission
                        .revalidate(&state.db, &connection.id, None)
                        .await?;
                    crate::services::assistant_native_execution::verify_ssh_node(
                        &state,
                        auth_user
                            .assistant_chat
                            .as_deref()
                            .ok_or(AppError::AssistantTurnRequired)?,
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
            let exec_result = session_guard
                .run_until_lost(async {
                    match auth_context.mode {
                        SshAuthMode::Cert => {
                            let ephemeral = ephemeral.as_ref().ok_or_else(|| {
                                AppError::Internal("Missing generated SSH certificate".to_string())
                            })?;
                            state
                                .node_dispatch
                                .exec_ssh_command(
                                    node_id,
                                    crate::services::node_ws_manager::NodeSshExecRequest {
                                        request_id: request_id.clone(),
                                        host: ssh_svc.host.clone(),
                                        port: ssh_svc.port,
                                        principal: principal.clone(),
                                        private_key_pem: ephemeral.private_key_pem.clone(),
                                        certificate_openssh: ephemeral.certificate_openssh.clone(),
                                        command: command.clone(),
                                        timeout_secs,
                                    },
                                    signing_secret.as_ref().map(|s| s.as_slice()),
                                    billing_egress_permit,
                                )
                                .await
                        }
                        SshAuthMode::NodeKey => {
                            state
                                .node_dispatch
                                .exec_ssh_node_key_command(
                                    node_id,
                                    crate::services::node_ws_manager::NodeSshNodeKeyExecRequest {
                                        request_id: request_id.clone(),
                                        service_slug: auth_context.service_slug.clone(),
                                        principal: principal.clone(),
                                        command: command.clone(),
                                        timeout_secs,
                                        target_host: Some(ssh_svc.host.clone()),
                                        target_port: Some(ssh_svc.port),
                                        host_key_sha256: None,
                                    },
                                    signing_secret.as_ref().map(|s| s.as_slice()),
                                    billing_egress_permit,
                                )
                                .await
                        }
                        SshAuthMode::ProxyOnly => {
                            unreachable!("proxy-only returned before node dispatch")
                        }
                    }
                })
                .await;

            match exec_result {
                Ok(result) => {
                    state
                        .billing
                        .settle(
                            &metered,
                            PlatformUsage::single_request(
                                request_len
                                    + result.stdout.len() as i64
                                    + result.stderr.len() as i64,
                            ),
                            None,
                            None,
                        )
                        .await?;
                    if auth_context.mode == SshAuthMode::NodeKey {
                        record_node_ssh_metric_success(
                            state.db.clone(),
                            (*node_id).to_string(),
                            result.duration_ms,
                        );
                    }

                    // Keep session guard alive until command completes.
                    let _ = &session_guard;
                    drop(session_guard);

                    let response = SshExecResponse {
                        exit_code: result.exit_code,
                        stdout: truncate_output(result.stdout.as_bytes()),
                        stderr: truncate_output(result.stderr.as_bytes()),
                        duration_ms: result.duration_ms,
                        timed_out: result.timed_out,
                    };

                    // -- Audit log --
                    audit_service::log_async(
                        state.db.clone(),
                        Some(user_id.clone()),
                        "ssh_exec_command".to_string(),
                        Some(serde_json::json!({
                            "service_id": service_id,
                            "principal": principal,
                            "command": redact_command_for_audit(&command),
                            "exit_code": response.exit_code,
                            "duration_ms": response.duration_ms,
                            "timed_out": response.timed_out,
                            "routed_via": "node",
                            "node_id": node_id,
                        })),
                        ip_address,
                        user_agent,
                        None,
                        None,
                    );

                    // Telemetry: ssh.tunnel_opened with mode="exec". Exec is a
                    // one-shot command invocation -- no corresponding
                    // `ssh.tunnel_closed` event fires for this path.
                    emit_event(
                        state.telemetry.as_deref(),
                        &user_id,
                        auth_user.api_key_id.as_deref(),
                        &tele,
                        TelemetryEvent::SshTunnelOpened {
                            service_slug: service_slug.clone(),
                            mode: "exec".to_string(),
                        },
                    )
                    .await;

                    if response.exit_code == 0 && !response.timed_out {
                        crate::services::approval_service::record_chat_approval(
                            &state.db,
                            auth_user.assistant_chat.as_deref(),
                            auth_context.approval_bypass,
                            &service_id,
                            &service_slug,
                            &operation,
                        )
                        .await;
                    }
                    if response.exit_code == 0
                        && !response.timed_out
                        && auth_context.approval_bypass.is_none()
                        && let (Some(admission), Some(chat)) = (
                            decision.admission.as_ref(),
                            auth_user.assistant_chat.as_deref(),
                        )
                    {
                        admission.receipt(&state.db, chat, decision.automatic).await;
                    }
                    return Ok(Json(response).into_response());
                }
                Err(failure) => {
                    if matches!(failure.error, AppError::RateLimited) {
                        return Err(failure.error);
                    }
                    let dispatched = failure.dispatched;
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
                    let error = failure.into_ssh_error();
                    if auth_context.mode == SshAuthMode::NodeKey {
                        let error_message = error.to_string();
                        record_node_ssh_metric_error(
                            state.db.clone(),
                            (*node_id).to_string(),
                            error_message.clone(),
                        );
                        if let AppError::SshHostKeyMismatch(message) = &error {
                            audit_service::log_async(
                                state.db.clone(),
                                Some(user_id.clone()),
                                "ssh_host_key_mismatch".to_string(),
                                Some(serde_json::json!({
                                    "service_id": service_id,
                                    "principal": principal,
                                    "error": message,
                                    "routed_via": "node",
                                    "node_id": node_id,
                                })),
                                ip_address.clone(),
                                user_agent.clone(),
                                None,
                                None,
                            );
                        }
                        last_error_message = Some(error_message);
                    } else {
                        last_error_message = Some(error.to_string());
                    }
                    if let AppError::SshHostKeyMismatch(message) = &error
                        && auth_context.mode == SshAuthMode::Cert
                    {
                        audit_service::log_async(
                            state.db.clone(),
                            Some(user_id.clone()),
                            "ssh_host_key_mismatch".to_string(),
                            Some(serde_json::json!({
                                "service_id": service_id,
                                "principal": principal,
                                "error": message,
                                "routed_via": "node",
                                "node_id": node_id,
                            })),
                            ip_address.clone(),
                            user_agent.clone(),
                            None,
                            None,
                        );
                        return Err(error);
                    }
                    if dispatched {
                        state.billing.fail(&metered, "ssh_outcome_unknown").await?;
                        return Err(error);
                    }
                    tracing::warn!(
                        service_id = %service_id,
                        node_id = %node_id,
                        error = %error,
                        "SSH exec via node failed, trying next"
                    );
                    last_error = Some(error);
                }
            }
        }

        // Keep session guard alive until we return.
        let _ = &session_guard;
        drop(session_guard);

        if let Some(error) = last_error {
            return Err(error);
        }

        Err(AppError::Internal(format!(
            "SSH exec failed on all nodes: {}",
            last_error_message.unwrap_or_else(|| "no nodes available".to_string()),
        )))
    });
    match concurrency {
        Some(lease) => {
            let response = lease.run(work).await?;
            Ok(lease.hold_response(response.into_response()))
        }
        None => work.await.map(IntoResponse::into_response),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Check if the command contains any dangerous patterns.
pub(crate) fn check_dangerous_command(command: &str) -> AppResult<()> {
    let normalized = command.to_lowercase();
    for pattern in DANGEROUS_COMMANDS {
        if *pattern == "rm -rf /" {
            // Special handling: only block "rm -rf /" when it targets root
            // (end of string or followed by whitespace), not "rm -rf /tmp/..."
            if let Some(pos) = normalized.find(pattern) {
                let after = pos + pattern.len();
                if after >= normalized.len() || normalized.as_bytes()[after].is_ascii_whitespace() {
                    return Err(AppError::Forbidden(format!(
                        "Command contains a blocked pattern: {pattern}"
                    )));
                }
            }
        } else if normalized.contains(pattern) {
            return Err(AppError::Forbidden(format!(
                "Command contains a blocked pattern: {pattern}"
            )));
        }
    }
    Ok(())
}

/// Truncate output bytes to MAX_OUTPUT_BYTES and convert to a lossy UTF-8 string.
pub(crate) fn truncate_output(bytes: &[u8]) -> String {
    let truncated = if bytes.len() > MAX_OUTPUT_BYTES {
        &bytes[..MAX_OUTPUT_BYTES]
    } else {
        bytes
    };
    String::from_utf8_lossy(truncated).into_owned()
}

fn record_node_ssh_metric_success(db: mongodb::Database, node_id: String, duration_ms: u64) {
    crate::services::shutdown::process().spawn(async move {
        if let Err(error) =
            node_metrics_service::record_success(db, node_id.clone(), duration_ms).await
        {
            tracing::warn!(
                node_id = %node_id,
                error = %error,
                "Failed to record SSH node-key success metric"
            );
        }
    });
}

fn record_node_ssh_metric_error(db: mongodb::Database, node_id: String, error_message: String) {
    crate::services::shutdown::process().spawn(async move {
        if let Err(error) =
            node_metrics_service::record_error(db, node_id.clone(), error_message).await
        {
            tracing::warn!(
                node_id = %node_id,
                error = %error,
                "Failed to record SSH node-key error metric"
            );
        }
    });
}

/// Truncate command for audit logging (avoid storing giant payloads).
/// Cuts at the last UTF-8 character boundary at or below 1024 bytes.
pub(crate) fn truncate_for_audit(command: &str) -> &str {
    const MAX_BYTES: usize = 1024;
    if command.len() <= MAX_BYTES {
        return command;
    }
    let mut end = MAX_BYTES;
    while !command.is_char_boundary(end) {
        end -= 1;
    }
    &command[..end]
}

/// Redact command secrets before audit logging, then apply the audit length cap.
pub(crate) fn redact_command_for_audit(command: &str) -> String {
    let redacted = operation_descriptor::redact_ssh_command_secrets(command);
    truncate_for_audit(&redacted).to_string()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_exec_accepts_json_media_types() {
        for content_type in [
            "application/json",
            "application/json; charset=utf-8",
            "application/problem+json",
        ] {
            let mut headers = HeaderMap::new();
            headers.insert(header::CONTENT_TYPE, content_type.parse().unwrap());
            require_json_content_type(&headers).expect("valid JSON media type");
        }
    }

    #[tokio::test]
    async fn ssh_exec_rejects_missing_and_wrong_json_content_type_before_body_parse() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let auth_user = crate::test_utils::test_auth_user("a026fd00-bd86-4284-9832-9e5e65fc8f50");

        for content_type in [None, Some("text/plain")] {
            let mut request = Request::builder()
                .method("POST")
                .uri("/api/v1/ssh/service-1/exec");
            if let Some(content_type) = content_type {
                request = request.header(axum::http::header::CONTENT_TYPE, content_type);
            }
            let request = request.body(Body::from("not-json")).unwrap();

            let error = ssh_exec(
                State(state.clone()),
                Extension(
                    crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                        crate::services::billing::BillingIngress::SshExec,
                    ),
                ),
                auth_user.clone(),
                TelemetryContext::default(),
                Path("service-1".to_string()),
                ConnectInfo("127.0.0.1:12345".parse().unwrap()),
                request,
            )
            .await
            .expect_err("non-JSON content type must fail before body parsing");

            assert!(matches!(
                error,
                AppError::BadRequest(message)
                    if message == "SSH exec requires Content-Type: application/json"
            ));
        }
    }

    #[test]
    fn check_dangerous_command_blocks_rm_rf() {
        assert!(check_dangerous_command("rm -rf /").is_err());
        assert!(check_dangerous_command("sudo rm -rf /").is_err());
        assert!(check_dangerous_command("rm -rf / --no-preserve-root").is_err());
        // Subpaths are not blocked (legitimate use cases)
        assert!(check_dangerous_command("rm -rf /tmp/build_artifacts").is_ok());
    }

    #[test]
    fn check_dangerous_command_blocks_fork_bomb() {
        assert!(check_dangerous_command(":(){ :|:& };:").is_err());
    }

    #[test]
    fn check_dangerous_command_blocks_mkfs() {
        assert!(check_dangerous_command("mkfs.ext4 /dev/sda1").is_err());
    }

    #[test]
    fn check_dangerous_command_blocks_dd() {
        assert!(check_dangerous_command("dd if=/dev/zero of=/dev/sda").is_err());
    }

    #[test]
    fn check_dangerous_command_blocks_shutdown_reboot_halt() {
        assert!(check_dangerous_command("shutdown -h now").is_err());
        assert!(check_dangerous_command("reboot").is_err());
        assert!(check_dangerous_command("halt").is_err());
        assert!(check_dangerous_command("init 0").is_err());
    }

    #[test]
    fn check_dangerous_command_allows_safe_commands() {
        assert!(check_dangerous_command("ls -la /tmp").is_ok());
        assert!(check_dangerous_command("cat /etc/hostname").is_ok());
        assert!(check_dangerous_command("uname -a").is_ok());
        assert!(check_dangerous_command("rm -rf /tmp/build_artifacts").is_ok());
    }

    #[test]
    fn truncate_output_respects_limit() {
        let small = b"hello";
        assert_eq!(truncate_output(small), "hello");

        let big = vec![b'x'; MAX_OUTPUT_BYTES + 100];
        let result = truncate_output(&big);
        assert_eq!(result.len(), MAX_OUTPUT_BYTES);
    }

    #[test]
    fn truncate_for_audit_respects_limit() {
        let small = "ls -la";
        assert_eq!(truncate_for_audit(small), small);

        let big: String = "x".repeat(2000);
        assert_eq!(truncate_for_audit(&big).len(), 1024);
    }

    #[test]
    fn truncate_for_audit_keeps_multibyte_characters_whole() {
        // A three-byte character spans bytes 1023..1026, across the cap.
        let command = format!("{}\u{2081}{}", "x".repeat(1023), "y".repeat(100));
        assert_eq!(truncate_for_audit(&command), "x".repeat(1023));

        let wide: String = "\u{4e2d}".repeat(500);
        let truncated = truncate_for_audit(&wide);
        assert_eq!(truncated.len(), 1023);
        assert!(wide.starts_with(truncated));

        let redacted = redact_command_for_audit(&command);
        assert_eq!(redacted, "x".repeat(1023));
    }

    #[test]
    fn redact_command_for_audit_redacts_secrets_before_truncating() {
        let command = concat!(
            "ssh -p 22 host ",
            "mysql -pSECRET ",
            "curl -H \"Authorization: Bearer TOKEN\" ",
            "--password=swordfish token=abc api_key=xyz"
        );

        let redacted = redact_command_for_audit(command);

        assert!(redacted.contains("ssh -p 22 host"));
        assert!(redacted.contains("mysql -p***"));
        assert!(redacted.contains("Authorization: Bearer ***"));
        assert!(redacted.contains("--password=***"));
        assert!(redacted.contains("token=***"));
        assert!(redacted.contains("api_key=***"));
        assert!(!redacted.contains("SECRET"));
        assert!(!redacted.contains("TOKEN"));
        assert!(!redacted.contains("swordfish"));
        assert!(!redacted.contains("token=abc"));
        assert!(!redacted.contains("api_key=xyz"));
        assert!(redacted.len() <= 1024);
    }

    #[test]
    fn default_timeout_is_30() {
        assert_eq!(default_timeout(), 30);
    }

    #[test]
    fn dangerous_commands_list_is_populated() {
        assert!(DANGEROUS_COMMANDS.len() >= 7);
        assert!(DANGEROUS_COMMANDS.contains(&"rm -rf /"));
        assert!(DANGEROUS_COMMANDS.contains(&":(){ :|:& };:"));
    }

    #[test]
    fn max_constants_are_sensible() {
        assert_eq!(MAX_TIMEOUT_SECS, 300);
        assert_eq!(MAX_OUTPUT_BYTES, 1_048_576);
    }

    #[test]
    fn check_dangerous_command_case_insensitive() {
        assert!(check_dangerous_command("SHUTDOWN -h now").is_err());
        assert!(check_dangerous_command("REBOOT").is_err());
    }
}

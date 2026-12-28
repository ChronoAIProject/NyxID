use std::time::{Duration, Instant};

use axum::{
    extract::{
        ConnectInfo, Extension, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use mongodb::bson::doc;
use serde::Deserialize;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::ssh_auth_mode::SshAuthMode;
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::models::{
    service_billing::{BillingMetric, PlatformUsage},
    usage_meter::CredentialClass,
};
use crate::mw::auth::AuthUser;
use crate::services::node_ws_manager::NodeWebTerminalAuthMode;
use crate::services::{audit_service, node_routing_service, node_service, ssh_service};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};

use super::ssh_tunnel::{authorize_ssh_access_for_connection, session_connection};

#[derive(Debug, Deserialize)]
pub struct WebTerminalQuery {
    pub principal: String,
    #[serde(default = "default_cols")]
    pub cols: u32,
    #[serde(default = "default_rows")]
    pub rows: u32,
}

fn default_cols() -> u32 {
    80
}
fn default_rows() -> u32 {
    24
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type")]
enum ClientControl {
    #[serde(rename = "resize")]
    Resize { cols: u32, rows: u32 },
}

fn server_connected_msg(cols: u32, rows: u32) -> String {
    serde_json::json!({ "type": "connected", "cols": cols, "rows": rows }).to_string()
}

fn server_error_msg(message: &str) -> String {
    serde_json::json!({ "type": "error", "message": message }).to_string()
}

const DEFAULT_WEB_TERMINAL_IDLE_TIMEOUT_SECS: u64 = 1800;

#[allow(clippy::too_many_arguments)]
pub async fn ssh_web_terminal(
    State(state): State<AppState>,
    Extension(billing_route_policy): Extension<
        crate::services::billing::route_inventory::BillingRoutePolicy,
    >,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
    Query(query): Query<WebTerminalQuery>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> AppResult<Response> {
    crate::mw::csrf::check_websocket_origin(&state.config, &auth_user.auth_method, &headers)?;
    let billing_egress_permit =
        crate::services::billing::route_inventory::enforce_billing_egress_classification(
            Some(billing_route_policy),
            crate::services::billing::BillingIngress::SshWebTerminal,
        )?;
    let connection = session_connection(&state, &auth_user, &service_id).await?;
    let service_id = connection
        .as_ref()
        .and_then(|row| row.catalog_service_id.clone())
        .unwrap_or(service_id);
    let operation = crate::services::operation_descriptor::build_ssh_descriptor(
        crate::services::operation_descriptor::SshOperationKind::Tunnel,
        None,
    );
    let auth_context = authorize_ssh_access_for_connection(
        &state,
        &auth_user,
        &service_id,
        &operation,
        connection.as_ref(),
    )
    .await?;
    let ssh_svc = ssh_service::get_ssh_service(&state.db, &service_id).await?;
    if auth_context.mode == SshAuthMode::ProxyOnly {
        return Err(AppError::SshAuthModeUnsupportedForOperation(
            "web terminal is not supported for proxy-only SSH services".to_string(),
        ));
    }
    if auth_context.mode == SshAuthMode::Cert && !ssh_svc.certificate_auth_enabled {
        return Err(AppError::SshAuthModeUnsupportedForOperation(
            "web terminal requires certificate auth for cert-mode SSH services".to_string(),
        ));
    }
    if ssh_svc.allowed_principals.is_empty() {
        return Err(AppError::BadRequest(
            "Web terminal requires at least one allowed principal".to_string(),
        ));
    }

    let principal = query.principal.trim().to_string();
    ssh_service::validate_principal(&principal)?;
    if !ssh_svc.allowed_principals.iter().any(|p| p == &principal) {
        return Err(AppError::Forbidden(
            "Requested SSH principal is not allowed for this service".to_string(),
        ));
    }

    let cols = query.cols.clamp(10, 500);
    let rows = query.rows.clamp(2, 200);
    let session_admission = match crate::services::assistant_ssh_session::admit(
        &state,
        auth_user.assistant_chat.as_deref(),
        connection.as_ref(),
        &ssh_svc,
        &service_id,
        "SSH terminal session",
        serde_json::json!({"principal":principal,"cols":cols,"rows":rows}),
        headers
            .get(crate::services::assistant_service_execution::ACK_HEADER)
            .and_then(|v| v.to_str().ok()),
        state.config.ssh_max_tunnel_duration_secs,
    )
    .await?
    {
        Ok(admission) => admission,
        Err(refusal) => {
            return Ok((axum::http::StatusCode::CONFLICT, axum::Json(refusal)).into_response());
        }
    };
    let session_guard = state
        .ssh_session_manager
        .try_acquire(&auth_user.user_id.to_string())
        .await?;

    let client_meta = (
        Some(addr.ip().to_string()),
        headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
    );

    // Snapshot telemetry context BEFORE the WS upgrade so the spawned
    // socket task keeps the original `X-NyxID-Client` surface on
    // SshTunnelOpened / SshTunnelClosed. Without this every web-terminal
    // session is recorded as `surface="backend"`.
    let tele = TelemetryContext::from_request_headers(&headers);

    let concurrency = crate::services::service_concurrency_service::acquire_policy(
        &state.db,
        auth_context.concurrency_policy.as_ref(),
        &auth_user.user_id.to_string(),
    )
    .await?;

    // Keep session state off the upgrade and lease polling frames.
    Ok(ws
        .on_upgrade(state.shutdown.clone().upgrade_callback(move |socket| {
            Box::pin(async move {
                let work = Box::pin(async {
                    handle_web_terminal(
                        state,
                        auth_user,
                        service_id,
                        auth_context.service_slug,
                        ssh_svc,
                        principal,
                        auth_context.mode,
                        cols,
                        rows,
                        socket,
                        session_guard,
                        client_meta,
                        tele,
                        auth_context.owner_user_id,
                        billing_egress_permit,
                        session_admission,
                    )
                    .await;
                    Ok(())
                });
                if let Some(lease) = concurrency {
                    let _ = lease.run(work).await;
                } else {
                    let _ = work.await;
                }
            })
        }))
        .into_response())
}

#[allow(clippy::too_many_arguments)]
async fn handle_web_terminal(
    state: AppState,
    auth_user: AuthUser,
    service_id: String,
    service_slug: String,
    ssh_svc: crate::models::downstream_service::SshServiceConfig,
    principal: String,
    auth_mode: SshAuthMode,
    cols: u32,
    rows: u32,
    mut socket: WebSocket,
    session_guard: ssh_service::SshSessionGuard,
    client_meta: (Option<String>, Option<String>),
    tele: TelemetryContext,
    resource_owner_id: String,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    session_admission: Option<crate::services::assistant_ssh_session::SessionAdmission>,
) {
    let _ = &session_guard;
    let slot_cancel = session_guard.cancellation_token();
    let user_id = auth_user.user_id.to_string();
    let billing_resolution_user_id = auth_user.proxy_resolution_user_id();
    let session_id = uuid::Uuid::new_v4().to_string();
    let started_at = Instant::now();
    let (ip_address, user_agent) = client_meta;

    // Guard against React Strict Mode double-mount
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if socket.send(Message::Ping(vec![].into())).await.is_err() {
            return;
        }
    }

    // ----- Generate ephemeral SSH credentials for cert-mode sessions -----
    if let Some(admission) = session_admission.as_ref()
        && admission.revalidate(&state, None).await.is_err()
    {
        send_error_and_close(&mut socket, "SSH session authority changed").await;
        return;
    }
    let ephemeral = if auth_mode == SshAuthMode::Cert {
        match generate_ephemeral_credentials(
            &state,
            &ssh_svc,
            &service_id,
            &user_id,
            &principal,
            true,
        )
        .await
        {
            Ok(creds) => Some(creds),
            Err(error) => {
                tracing::warn!(service_id = %service_id, error = %error, "Web terminal: credential gen failed");
                send_error_and_close(&mut socket, "Failed to generate SSH credentials").await;
                return;
            }
        }
    } else {
        None
    };

    match Box::pin(crate::services::node_routing_service::resolve_ssh_route(
        &state.db,
        &user_id,
        &service_id,
        &state.node_ws_manager,
        session_admission
            .as_ref()
            .and_then(|admission| admission.connection()),
        (!auth_user.allow_all_nodes).then_some(auth_user.allowed_node_ids.as_slice()),
    ))
    .await
    {
        Ok(Some(node_route)) => {
            handle_node_web_terminal(
                state,
                service_id,
                service_slug,
                ssh_svc,
                principal,
                auth_mode,
                cols,
                rows,
                socket,
                user_id,
                auth_user.api_key_id.clone(),
                session_id,
                started_at,
                ip_address,
                user_agent,
                node_route,
                ephemeral,
                tele,
                resource_owner_id,
                billing_resolution_user_id,
                billing_egress_permit,
                slot_cancel,
                session_admission,
            )
            .await;
        }
        Ok(None) => {
            send_error_and_close(
                &mut socket,
                "No node agent is bound to this SSH service. \
                 Deploy a NyxID node agent on the target's network and bind it to this service.",
            )
            .await;
        }
        Err(error) => send_error_and_close(&mut socket, &error.public_message()).await,
    }
}

/// Ephemeral SSH credentials (key + certificate) for node-routed SSH sessions.
/// Sent to the node agent as strings -- no files written to the NyxID server.
pub(crate) struct EphemeralSshCredentials {
    pub(crate) private_key_pem: zeroize::Zeroizing<String>,
    pub(crate) certificate_openssh: String,
}

// ---- Node-routed web terminal ----

#[allow(clippy::too_many_arguments)]
async fn handle_node_web_terminal(
    state: AppState,
    service_id: String,
    service_slug: String,
    ssh_svc: crate::models::downstream_service::SshServiceConfig,
    principal: String,
    auth_mode: SshAuthMode,
    cols: u32,
    rows: u32,
    mut socket: WebSocket,
    user_id: String,
    api_key_id: Option<String>,
    session_id: String,
    started_at: Instant,
    ip_address: Option<String>,
    user_agent: Option<String>,
    node_route: node_routing_service::NodeRoute,
    ephemeral: Option<EphemeralSshCredentials>,
    tele: TelemetryContext,
    resource_owner_id: String,
    billing_resolution_user_id: String,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    slot_cancel: tokio_util::sync::CancellationToken,
    session_admission: Option<crate::services::assistant_ssh_session::SessionAdmission>,
) {
    let all_node_ids: Vec<&str> = std::iter::once(node_route.node_id.as_str())
        .chain(node_route.fallback_node_ids.iter().map(|id| id.as_str()))
        .collect();
    let credential_class = CredentialClass::NodeManaged;
    let billing_owner = match state
        .billing
        .owner_resolver()
        .resolve_for_ordinary_execution(
            &billing_resolution_user_id,
            &resource_owner_id,
            credential_class,
        )
        .await
    {
        Ok(owner) => owner,
        Err(error) => {
            tracing::warn!(service_id = %service_id, error = %error, "Failed to resolve web terminal billing owner");
            send_error_and_close(&mut socket, "Failed to resolve billing owner").await;
            return;
        }
    };
    let node_intent = if node_route.fallback_node_ids.is_empty() {
        crate::services::billing::NodeIntent::Node
    } else {
        crate::services::billing::NodeIntent::NodeWithFallback
    };
    let billing_ctx = crate::services::billing::BillingRouteContext::new(
        crate::services::billing::BillingIngress::SshWebTerminal,
        uuid::Uuid::new_v4().to_string(),
        billing_owner.owner_id,
        user_id.clone(),
        api_key_id.clone(),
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
    let metered = match state.billing.open(&billing_ctx).await {
        Ok(metered) => metered,
        Err(error) => {
            tracing::warn!(service_id = %service_id, error = %error, "Failed to open web terminal usage meter");
            send_error_and_close(&mut socket, "Failed to open billing meter").await;
            return;
        }
    };

    let mut terminal_rx = None;
    let mut selected_node_id = None;

    for node_id in all_node_ids {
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
                        "Web terminal node signing secret resolution failed"
                    );
                    continue;
                }
            }
        } else {
            None
        };

        let request_auth_mode = match auth_mode {
            SshAuthMode::Cert => {
                let Some(ephemeral) = ephemeral.as_ref() else {
                    tracing::warn!(
                        service_id = %service_id,
                        node_id = %node_id,
                        "Web terminal cert-mode request missing ephemeral credentials"
                    );
                    continue;
                };
                NodeWebTerminalAuthMode::Cert {
                    private_key_pem: ephemeral.private_key_pem.clone(),
                    certificate_openssh: ephemeral.certificate_openssh.clone(),
                }
            }
            SshAuthMode::NodeKey => NodeWebTerminalAuthMode::NodeKey,
            SshAuthMode::ProxyOnly => unreachable!("proxy-only returned before node dispatch"),
        };

        if let Some(admission) = session_admission.as_ref()
            && admission.revalidate(&state, Some(node_id)).await.is_err()
        {
            let _ = state
                .billing
                .fail(&metered, "assistant_authority_changed")
                .await;
            send_error_and_close(&mut socket, "SSH session authority changed").await;
            return;
        }
        match state
            .node_dispatch
            .open_web_terminal(
                node_id,
                crate::services::node_ws_manager::NodeWebTerminalRequest {
                    session_id: session_id.clone(),
                    service_id: service_id.clone(),
                    service_slug: service_slug.clone(),
                    auth_mode: request_auth_mode,
                    host: ssh_svc.host.clone(),
                    port: ssh_svc.port,
                    principal: principal.clone(),
                    cols,
                    rows,
                },
                signing_secret.as_ref().map(|s| s.as_slice()),
                billing_egress_permit,
            )
            .await
        {
            Ok(rx) => {
                if let Some(admission) = session_admission.as_ref() {
                    admission.receipt(&state).await;
                }
                terminal_rx = Some(rx);
                selected_node_id = Some(node_id.to_string());
                break;
            }
            Err(error) => {
                if let AppError::SshHostKeyMismatch(message) = &error
                    && auth_mode == SshAuthMode::Cert
                {
                    audit_service::log_async(
                        state.db.clone(),
                        Some(user_id.clone()),
                        "ssh_host_key_mismatch".to_string(),
                        Some(serde_json::json!({
                            "service_id": service_id,
                            "session_id": session_id,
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
                    tracing::warn!(
                        service_id = %service_id,
                        node_id = %node_id,
                        error = %error,
                        "Web terminal SSH host-key verification failed"
                    );
                    send_error_and_close(&mut socket, "SSH host key mismatch").await;
                    return;
                }
                tracing::warn!(
                    service_id = %service_id,
                    node_id = %node_id,
                    error = %error,
                    "Web terminal node open failed, trying next"
                );
            }
        }
    }

    let Some(mut terminal_rx) = terminal_rx else {
        tracing::warn!(
            service_id = %service_id,
            session_id = %session_id,
            "Web terminal: all node attempts failed"
        );
        send_error_and_close(
            &mut socket,
            "Failed to connect through the node agent. Ensure the node agent is running and bound to this service.",
        )
        .await;
        return;
    };

    let node_id = selected_node_id.expect("selected_node_id is set when terminal_rx is Some");
    tracing::info!(
        service_id = %service_id,
        node_id = %node_id,
        session_id = %session_id,
        "Web terminal: session opened via node"
    );

    // Send connected message to browser
    if socket
        .send(Message::Text(server_connected_msg(cols, rows).into()))
        .await
        .is_err()
    {
        close_node_web_terminal(&state, &node_id, &session_id, "browser_send_failed");
        return;
    }
    if let Err(error) = state.billing.mark_forwarded(&metered).await {
        tracing::warn!(service_id = %service_id, error = %error, "Failed to mark web terminal usage forwarded");
        close_node_web_terminal(
            &state,
            &node_id,
            &session_id,
            "billing_mark_forwarded_failed",
        );
        return;
    }

    audit_service::log_async(
        state.db.clone(),
        Some(user_id.clone()),
        "ssh_web_terminal_connected".to_string(),
        Some(serde_json::json!({
            "service_id": service_id,
            "session_id": session_id,
            "principal": principal,
            "target_host": ssh_svc.host,
            "target_port": ssh_svc.port,
            "routed_via": "node",
            "node_id": node_id,
        })),
        ip_address.clone(),
        user_agent.clone(),
        None,
        None,
    );

    // Telemetry: ssh.tunnel_opened with mode="terminal" for the web
    // terminal path (`/ssh/{id}/terminal`).
    crate::telemetry::observe_and_emit(
        &state,
        &user_id,
        api_key_id.as_deref(),
        &tele,
        TelemetryEvent::SshTunnelOpened {
            service_slug: service_slug.clone(),
            mode: "terminal".to_string(),
        },
    )
    .await;

    // ----- Bridge loop: browser WebSocket <-> node agent -----
    let idle_timeout = Duration::from_secs(DEFAULT_WEB_TERMINAL_IDLE_TIMEOUT_SECS);
    let max_duration = Duration::from_secs(state.config.ssh_max_tunnel_duration_secs);
    let mut from_client_bytes: u64 = 0;
    let mut to_client_bytes: u64 = 0;

    let max_timer = tokio::time::sleep(max_duration);
    tokio::pin!(max_timer);
    let idle_timer = tokio::time::sleep(idle_timeout);
    tokio::pin!(idle_timer);

    let authority_lost = crate::services::assistant_ssh_session::monitor(
        &state,
        session_admission.as_ref(),
        Some(node_id.as_str()),
    );
    tokio::pin!(authority_lost);
    let disconnect_reason = loop {
        tokio::select! {
            () = &mut authority_lost => { break "assistant_authority_changed"; }
            () = slot_cancel.cancelled() => {
                break "capacity_slot_lost";
            }
            _ = &mut max_timer => {
                let _ = socket.send(Message::Text(server_error_msg("Session reached maximum duration").into())).await;
                break "max_duration_exceeded";
            }
            _ = &mut idle_timer => {
                let _ = socket.send(Message::Text(server_error_msg("Session timed out due to inactivity").into())).await;
                break "idle_timeout";
            }
            ws_msg = socket.next() => {
                idle_timer.as_mut().reset(tokio::time::Instant::now() + idle_timeout);
                match ws_msg {
                    Some(Ok(Message::Binary(data))) => {
                        from_client_bytes += data.len() as u64;
                        if state.node_dispatch.send_web_terminal_data(&node_id, &session_id, &data).is_err() {
                            break "node_terminal_send_failed";
                        }
                    }
                    Some(Ok(Message::Text(text))) => {
                        if let Ok(ClientControl::Resize { cols: c, rows: r }) =
                            serde_json::from_str::<ClientControl>(&text)
                        {
                            let _ = state.node_dispatch.send_web_terminal_resize(
                                &node_id,
                                &session_id,
                                c.clamp(10, 500),
                                r.clamp(2, 200),
                            );
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break "client_write_failed";
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_))) | None => break "client_closed",
                    Some(Err(_)) => break "client_error",
                }
            }
            terminal_msg = terminal_rx.recv() => {
                idle_timer.as_mut().reset(tokio::time::Instant::now() + idle_timeout);
                match terminal_msg {
                    Some(crate::services::node_ws_manager::WebTerminalChunk::Data(bytes)) => {
                        to_client_bytes += bytes.len() as u64;
                        if socket.send(Message::Binary(bytes.into())).await.is_err() {
                            break "client_write_failed";
                        }
                    }
                    Some(crate::services::node_ws_manager::WebTerminalChunk::Closed(error)) => {
                        break if error.is_some() {
                            "node_terminal_closed_with_error"
                        } else {
                            "node_terminal_closed"
                        };
                    }
                    None => break "node_terminal_channel_closed",
                }
            }
        }
    };

    close_node_web_terminal(&state, &node_id, &session_id, "session_cleanup");
    let _ = socket.close().await;

    let duration_ms = started_at.elapsed().as_millis() as u64;
    if let Err(error) = state
        .billing
        .settle(
            &metered,
            PlatformUsage::single_request((from_client_bytes + to_client_bytes) as i64),
            None,
            None,
        )
        .await
    {
        tracing::warn!(service_id = %service_id, error = %error, "Failed to settle web terminal usage meter");
    }
    audit_service::log_async(
        state.db.clone(),
        Some(user_id.clone()),
        "ssh_web_terminal_disconnected".to_string(),
        Some(serde_json::json!({
            "service_id": service_id,
            "session_id": session_id,
            "principal": principal,
            "routed_via": "node",
            "node_id": node_id,
            "duration_ms": duration_ms,
            "bytes_from_client": from_client_bytes,
            "bytes_to_client": to_client_bytes,
            "disconnect_reason": disconnect_reason,
        })),
        ip_address,
        user_agent,
        None,
        None,
    );

    // Telemetry: ssh.tunnel_closed for the web terminal path.
    // Best-effort: normal close only, abrupt close may miss -- see
    // TELEMETRY.md §6.5.
    emit_event(
        state.telemetry.as_deref(),
        &user_id,
        api_key_id.as_deref(),
        &tele,
        TelemetryEvent::SshTunnelClosed {
            service_slug,
            duration_ms,
        },
    )
    .await;
}

fn close_node_web_terminal(state: &AppState, node_id: &str, session_id: &str, reason: &str) {
    if let Err(error) = state.node_dispatch.close_web_terminal(node_id, session_id) {
        tracing::warn!(
            node_id,
            session_id,
            reason,
            error = %error,
            "Failed to close node-routed web terminal"
        );
    }
}

// ---- Helpers ----

/// Generate an ephemeral SSH key pair and certificate for a node-routed SSH session.
/// Returns the PEM-encoded private key and OpenSSH certificate strings.
pub(crate) async fn generate_ephemeral_credentials(
    state: &AppState,
    ssh_svc: &crate::models::downstream_service::SshServiceConfig,
    service_id: &str,
    user_id: &str,
    principal: &str,
    permit_pty: bool,
) -> AppResult<EphemeralSshCredentials> {
    let mut rng = ssh_key::rand_core::OsRng;
    let ephemeral_key = ssh_key::PrivateKey::random(&mut rng, ssh_key::Algorithm::Ed25519)
        .map_err(|e| AppError::Internal(format!("Failed to generate ephemeral key: {e}")))?;

    let public_key_openssh = ephemeral_key
        .public_key()
        .to_openssh()
        .map_err(|e| AppError::Internal(format!("Failed to encode public key: {e}")))?;

    let private_key_openssh = ephemeral_key
        .to_openssh(ssh_key::LineEnding::LF)
        .map_err(|e| AppError::Internal(format!("Failed to encode private key: {e}")))?;

    let user = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": user_id })
        .await?
        .ok_or_else(|| AppError::NotFound("User not found".to_string()))?;

    let issued = ssh_service::issue_certificate(
        &state.encryption_keys,
        ssh_svc,
        service_id,
        user_id,
        &user.email,
        &public_key_openssh,
        principal,
        permit_pty,
    )
    .await?;

    Ok(EphemeralSshCredentials {
        private_key_pem: private_key_openssh.to_string().into(),
        certificate_openssh: issued.certificate,
    })
}

async fn send_error_and_close(socket: &mut WebSocket, message: &str) {
    let _ = socket
        .send(Message::Text(server_error_msg(message).into()))
        .await;
    let _ = socket.close().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_connected_msg_is_valid_json() {
        let msg = server_connected_msg(120, 40);
        let parsed: serde_json::Value = serde_json::from_str(&msg).expect("valid JSON");
        assert_eq!(parsed["type"], "connected");
    }

    #[test]
    fn server_error_msg_is_valid_json() {
        let msg = server_error_msg("broke");
        let parsed: serde_json::Value = serde_json::from_str(&msg).expect("valid JSON");
        assert_eq!(parsed["type"], "error");
    }

    #[test]
    fn client_resize_deserializes() {
        let json = r#"{"type":"resize","cols":120,"rows":40}"#;
        let msg: ClientControl = serde_json::from_str(json).expect("valid resize");
        match msg {
            ClientControl::Resize { cols, rows } => {
                assert_eq!(cols, 120);
                assert_eq!(rows, 40);
            }
        }
    }
}

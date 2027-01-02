use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::{
        ConnectInfo, Extension, Path, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use utoipa::ToSchema;

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::ssh_auth_mode::SshAuthMode;
use crate::models::user::{COLLECTION_NAME as USERS, User};
use crate::models::{
    service_billing::{BillingMetric, PlatformUsage},
    usage_meter::CredentialClass,
};
use crate::mw::auth::{AuthMethod, AuthUser};
use crate::services::{
    approval_service, audit_service, node_service, notification_service, operation_descriptor,
    ssh_service, user_service_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};

use super::services_helpers::fetch_service;

#[derive(Debug, Deserialize, ToSchema)]
pub struct IssueSshCertificateRequest {
    pub public_key: String,
    pub principal: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IssueSshCertificateResponse {
    pub service_id: String,
    pub key_id: String,
    pub principal: String,
    pub certificate: String,
    pub ca_public_key: String,
    pub valid_after: String,
    pub valid_before: String,
}

#[derive(Clone)]
struct TunnelClientMeta {
    ip_address: Option<String>,
    user_agent: Option<String>,
}

const MAX_SSH_BANNER_BYTES: usize = 4 * 1024;

#[utoipa::path(
    post,
    path = "/api/v1/ssh/{service_id}/certificate",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    request_body = IssueSshCertificateRequest,
    responses(
        (status = 200, description = "Issued short-lived SSH certificate", body = IssueSshCertificateResponse),
        (status = 400, description = "Validation error", body = crate::errors::ErrorResponse),
        (status = 403, description = "Forbidden", body = crate::errors::ErrorResponse),
        (status = 404, description = "SSH service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "SSH"
)]
pub async fn issue_ssh_certificate(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(service_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<IssueSshCertificateRequest>,
) -> AppResult<Response> {
    let connection = session_connection(&state, &auth_user, &service_id).await?;
    let service_id = connection
        .as_ref()
        .and_then(|row| row.catalog_service_id.clone())
        .unwrap_or(service_id);
    let operation = operation_descriptor::build_ssh_descriptor(
        operation_descriptor::SshOperationKind::Tunnel,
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
    let ssh_service = ssh_service::get_ssh_service(&state.db, &service_id).await?;
    let service_slug = auth_context.service_slug.clone();
    let user_id = auth_user.user_id.to_string();
    if auth_context.mode != SshAuthMode::Cert {
        return Err(AppError::SshAuthModeUnsupportedForOperation(
            "SSH certificate issuance is only supported for cert-mode SSH services".to_string(),
        ));
    }
    let user = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": &user_id })
        .await?
        .ok_or_else(|| AppError::NotFound("User not found".to_string()))?;

    ssh_service::validate_principal(body.principal.trim())?;
    if !ssh_service
        .allowed_principals
        .iter()
        .any(|p| p == body.principal.trim())
    {
        return Err(AppError::Forbidden(
            "Requested SSH principal is not allowed for this service".into(),
        ));
    }
    ssh_key::PublicKey::from_openssh(body.public_key.trim())
        .map_err(|_| AppError::ValidationError("Invalid OpenSSH public key".into()))?;
    let session_admission = match crate::services::assistant_ssh_session::admit(
        &state,
        auth_user.assistant_chat.as_deref(),
        connection.as_ref(),
        &ssh_service,
        &service_id,
        "SSH certificate",
        serde_json::json!({"public_key":body.public_key.trim(),"principal":body.principal.trim()}),
        headers
            .get(crate::services::assistant_service_execution::ACK_HEADER)
            .and_then(|v| v.to_str().ok()),
        u64::from(ssh_service.certificate_ttl_minutes) * 60,
    )
    .await?
    {
        Ok(admission) => admission,
        Err(refusal) => {
            return Ok((axum::http::StatusCode::CONFLICT, Json(refusal)).into_response());
        }
    };
    let issued = ssh_service::issue_certificate(
        &state.encryption_keys,
        &ssh_service,
        &service_id,
        &user_id,
        &user.email,
        &body.public_key,
        body.principal.trim(),
        false,
    )
    .await?;

    if let Some(admission) = session_admission.as_ref() {
        admission.revalidate(&state, None).await?;
        if auth_context.approval_bypass.is_none() {
            admission.receipt(&state).await;
        }
    }
    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "ssh_certificate_issued",
        Some(serde_json::json!({
            "service_id": service_id,
            "key_id": issued.key_id,
            "principal": issued.principal,
            "routed_via": "ssh",
            "valid_after": issued.valid_after,
            "valid_before": issued.valid_before,
        })),
    );

    // Telemetry: ssh.certificate_issued. `ttl_secs` derived from the
    // certificate validity window (not the configured TTL minutes, so it
    // reflects the actual issuance). `service_slug` comes from the
    // resolved downstream service, not the path param.
    let ttl_secs = (issued.valid_before - issued.valid_after).num_seconds();
    emit_event(
        state.telemetry.as_deref(),
        &user_id,
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::SshCertificateIssued {
            service_slug,
            ttl_secs,
        },
    )
    .await;

    approval_service::record_chat_approval(
        &state.db,
        auth_user.assistant_chat.as_deref(),
        auth_context.approval_bypass,
        &service_id,
        &auth_context.service_slug,
        &operation_descriptor::build_ssh_descriptor(
            operation_descriptor::SshOperationKind::Tunnel,
            None,
        ),
    )
    .await;
    Ok(Json(IssueSshCertificateResponse {
        service_id,
        key_id: issued.key_id,
        principal: issued.principal,
        certificate: issued.certificate,
        ca_public_key: issued.ca_public_key,
        valid_after: issued.valid_after.to_rfc3339(),
        valid_before: issued.valid_before.to_rfc3339(),
    })
    .into_response())
}

#[utoipa::path(
    get,
    path = "/api/v1/ssh/{service_id}",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    responses(
        (status = 101, description = "Switching protocols to WebSocket for SSH tunnel"),
        (status = 403, description = "Forbidden", body = crate::errors::ErrorResponse),
        (status = 404, description = "SSH service not found", body = crate::errors::ErrorResponse)
    ),
    tag = "SSH"
)]
pub async fn ssh_tunnel_ws(
    State(state): State<AppState>,
    Extension(billing_route_policy): Extension<
        crate::services::billing::route_inventory::BillingRoutePolicy,
    >,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> AppResult<Response> {
    crate::mw::csrf::check_websocket_origin(&state.config, &auth_user.auth_method, &headers)?;
    let billing_egress_permit =
        crate::services::billing::route_inventory::enforce_billing_egress_classification(
            Some(billing_route_policy),
            crate::services::billing::BillingIngress::SshTunnel,
        )?;
    let connection = session_connection(&state, &auth_user, &service_id).await?;
    let service_id = connection
        .as_ref()
        .and_then(|row| row.catalog_service_id.clone())
        .unwrap_or(service_id);
    let operation = operation_descriptor::build_ssh_descriptor(
        operation_descriptor::SshOperationKind::Tunnel,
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
    let ssh_service = ssh_service::get_ssh_service(&state.db, &service_id).await?;
    let service_slug = auth_context.service_slug.clone();
    if auth_context.mode == SshAuthMode::NodeKey {
        return Err(AppError::SshAuthModeUnsupportedForOperation(
            "ssh proxy is not supported for node-key SSH services; use ssh exec or terminal"
                .to_string(),
        ));
    }
    validate_runtime_ssh_target(&service_id, &ssh_service).await?;
    let session_admission = match crate::services::assistant_ssh_session::admit(
        &state,
        auth_user.assistant_chat.as_deref(),
        connection.as_ref(),
        &ssh_service,
        &service_id,
        "SSH tunnel session",
        serde_json::json!({"host":ssh_service.host,"port":ssh_service.port}),
        headers
            .get(crate::services::assistant_service_execution::ACK_HEADER)
            .and_then(|v| v.to_str().ok()),
        state.config.ssh_max_tunnel_duration_secs,
    )
    .await?
    {
        Ok(admission) => admission,
        Err(refusal) => {
            return Ok((axum::http::StatusCode::CONFLICT, Json(refusal)).into_response());
        }
    };
    let session_guard = state
        .ssh_session_manager
        .try_acquire(&auth_user.user_id.to_string())
        .await?;
    let client_meta = TunnelClientMeta {
        ip_address: Some(addr.ip().to_string()),
        user_agent: headers
            .get(axum::http::header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string),
    };

    // Snapshot the request-scoped telemetry context BEFORE the WS upgrade
    // so SshTunnelOpened / SshTunnelClosed (fired from the spawned socket
    // task) can carry the original `X-NyxID-Client` surface. Without this
    // the websocket task falls back to `TelemetryContext::default()` and
    // every SSH session gets recorded as `surface="backend"`.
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
                    handle_ssh_socket(
                        state,
                        auth_user,
                        service_id,
                        service_slug,
                        ssh_service,
                        socket,
                        session_guard,
                        client_meta,
                        tele,
                        auth_context.owner_user_id,
                        auth_context.approval_bypass,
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
async fn handle_ssh_socket(
    state: AppState,
    auth_user: AuthUser,
    service_id: String,
    service_slug: String,
    ssh_service: crate::models::downstream_service::SshServiceConfig,
    mut socket: WebSocket,
    session_guard: ssh_service::SshSessionGuard,
    client_meta: TunnelClientMeta,
    tele: TelemetryContext,
    resource_owner_id: String,
    approval_auto: Option<crate::services::assistant_acknowledgement_service::AutoAllowed>,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    session_admission: Option<crate::services::assistant_ssh_session::SessionAdmission>,
) {
    // Held for Drop-based session count cleanup for the tunnel lifetime.
    let _ = &session_guard;
    let slot_cancel = session_guard.cancellation_token();
    let user_id = auth_user.user_id.to_string();
    let billing_resolution_user_id = auth_user.proxy_resolution_user_id();
    let session_id = uuid::Uuid::new_v4().to_string();
    let started_at = Instant::now();
    let route_result = Box::pin(crate::services::node_routing_service::resolve_ssh_route(
        &state.db,
        &user_id,
        &service_id,
        &state.node_ws_manager,
        session_admission
            .as_ref()
            .and_then(|admission| admission.connection()),
        (!auth_user.allow_all_nodes).then_some(auth_user.allowed_node_ids.as_slice()),
    ))
    .await;
    let node_route = match route_result {
        Ok(route) => route,
        Err(error) => {
            let reason = match error {
                AppError::NodeOffline(_) => error.public_message(),
                _ => "Failed to resolve SSH route".to_owned(),
            };
            let _ = socket
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 1011,
                    reason: reason.into(),
                })))
                .await;
            return;
        }
    };
    let credential_class = if node_route.is_some() {
        CredentialClass::NodeManaged
    } else {
        CredentialClass::NoAuth
    };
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
            tracing::warn!(service_id = %service_id, error = %error, "Failed to resolve SSH billing owner");
            let _ = socket
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 1011,
                    reason: "Failed to resolve billing owner".into(),
                })))
                .await;
            return;
        }
    };
    let node_intent = match &node_route {
        Some(route) if !route.fallback_node_ids.is_empty() => {
            crate::services::billing::NodeIntent::NodeWithFallback
        }
        Some(_) => crate::services::billing::NodeIntent::Node,
        None => crate::services::billing::NodeIntent::Direct,
    };
    let billing_ctx = crate::services::billing::BillingRouteContext::new(
        crate::services::billing::BillingIngress::SshTunnel,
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
    let metered = match state.billing.open(&billing_ctx).await {
        Ok(metered) => metered,
        Err(error) => {
            tracing::warn!(service_id = %service_id, error = %error, "Failed to open SSH usage meter");
            let _ = socket
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 1011,
                    reason: "Failed to open billing meter".into(),
                })))
                .await;
            return;
        }
    };

    if let Some(node_route) = node_route {
        handle_node_ssh_socket(
            state,
            service_id,
            service_slug,
            ssh_service,
            socket,
            user_id,
            auth_user.api_key_id.clone(),
            session_id,
            started_at,
            client_meta,
            node_route,
            tele,
            metered,
            billing_egress_permit,
            slot_cancel,
            auth_user.assistant_chat.clone(),
            approval_auto,
            session_admission,
        )
        .await;
        return;
    }

    if let Some(admission) = session_admission.as_ref()
        && admission.revalidate(&state, None).await.is_err()
    {
        let _ = state
            .billing
            .fail(&metered, "assistant_authority_changed")
            .await;
        let _ = socket.close().await;
        return;
    }
    let mut tcp_stream = match tokio::time::timeout(
        Duration::from_secs(state.config.ssh_connect_timeout_secs),
        async {
            let peers =
                ssh_service::resolve_direct_ssh_target(&ssh_service.host, ssh_service.port).await?;
            tokio::net::TcpStream::connect(peers.as_slice()).await
        },
    )
    .await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(error)) => {
            tracing::warn!(service_id = %service_id, error = %error, "SSH tunnel connect failed");
            let (code, reason) = if error.kind() == std::io::ErrorKind::PermissionDenied {
                (1008, "SSH destination is not permitted")
            } else {
                (1011, "Failed to connect downstream SSH target")
            };
            let _ = socket
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code,
                    reason: reason.into(),
                })))
                .await;

            audit_service::log_async(
                state.db.clone(),
                Some(user_id),
                "ssh_tunnel_connect_failed".to_string(),
                Some(serde_json::json!({
                    "service_id": service_id,
                    "session_id": session_id,
                    "routed_via": "ssh",
                    "target_host": ssh_service.host,
                    "target_port": ssh_service.port,
                    "error": error.to_string(),
                })),
                client_meta.ip_address,
                client_meta.user_agent,
                None,
                None,
            );
            return;
        }
        Err(_) => {
            tracing::warn!(
                service_id = %service_id,
                timeout_secs = state.config.ssh_connect_timeout_secs,
                "SSH tunnel connect timed out"
            );
            let _ = socket
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 1011,
                    reason: "SSH target connect timed out".into(),
                })))
                .await;

            audit_service::log_async(
                state.db.clone(),
                Some(user_id),
                "ssh_tunnel_connect_failed".to_string(),
                Some(serde_json::json!({
                    "service_id": service_id,
                    "session_id": session_id,
                    "routed_via": "ssh",
                    "target_host": ssh_service.host,
                    "target_port": ssh_service.port,
                    "error": "connect_timeout",
                    "timeout_secs": state.config.ssh_connect_timeout_secs,
                })),
                client_meta.ip_address,
                client_meta.user_agent,
                None,
                None,
            );
            return;
        }
    };

    let mut from_client_bytes: u64 = 0;
    let mut to_client_bytes: u64 = 0;
    let initial_downstream_bytes = match read_direct_ssh_banner(
        &mut tcp_stream,
        state.config.ssh_connect_timeout_secs,
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(service_id = %service_id, error = %error, "SSH tunnel target failed banner validation");
            let _ = socket
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 1011,
                    reason: "Downstream target is not a valid SSH server".into(),
                })))
                .await;

            audit_service::log_async(
                state.db.clone(),
                Some(user_id),
                "ssh_tunnel_connect_failed".to_string(),
                Some(serde_json::json!({
                    "service_id": service_id,
                    "session_id": session_id,
                    "routed_via": "ssh",
                    "target_host": ssh_service.host,
                    "target_port": ssh_service.port,
                    "error": error.to_string(),
                })),
                client_meta.ip_address,
                client_meta.user_agent,
                None,
                None,
            );
            return;
        }
    };
    if socket
        .send(Message::Binary(initial_downstream_bytes.clone().into()))
        .await
        .is_err()
    {
        audit_service::log_async(
            state.db.clone(),
            Some(user_id.clone()),
            "ssh_tunnel_connect_failed".to_string(),
            Some(serde_json::json!({
                "service_id": service_id,
                "session_id": session_id,
                "routed_via": "ssh",
                "target_host": ssh_service.host,
                "target_port": ssh_service.port,
                "error": "banner_send_failed",
            })),
            client_meta.ip_address.clone(),
            client_meta.user_agent.clone(),
            None,
            None,
        );
        return;
    }
    if let Err(error) = state.billing.mark_forwarded(&metered).await {
        tracing::warn!(service_id = %service_id, error = %error, "Failed to mark SSH usage forwarded");
        return;
    }
    to_client_bytes += initial_downstream_bytes.len() as u64;

    audit_service::log_async(
        state.db.clone(),
        Some(user_id.clone()),
        "ssh_tunnel_connected".to_string(),
        Some(serde_json::json!({
            "service_id": service_id,
            "session_id": session_id,
            "routed_via": "ssh",
            "target_host": ssh_service.host,
            "target_port": ssh_service.port,
        })),
        client_meta.ip_address.clone(),
        client_meta.user_agent.clone(),
        None,
        None,
    );

    if approval_auto.is_none()
        && let Some(admission) = session_admission.as_ref()
    {
        admission.receipt(&state).await;
    }

    approval_service::record_chat_approval(
        &state.db,
        auth_user.assistant_chat.as_deref(),
        approval_auto,
        &service_id,
        &service_slug,
        &operation_descriptor::build_ssh_descriptor(
            operation_descriptor::SshOperationKind::Tunnel,
            None,
        ),
    )
    .await;

    // Telemetry: ssh.tunnel_opened (direct path).
    crate::telemetry::observe_and_emit(
        &state,
        &user_id,
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::SshTunnelOpened {
            service_slug: service_slug.clone(),
            mode: "tunnel".to_string(),
        },
    )
    .await;

    let mut read_buf = vec![0_u8; 16 * 1024];
    let tunnel_timeout = tokio::time::sleep(Duration::from_secs(
        state.config.ssh_max_tunnel_duration_secs,
    ));
    tokio::pin!(tunnel_timeout);

    let authority_lost =
        crate::services::assistant_ssh_session::monitor(&state, session_admission.as_ref(), None);
    tokio::pin!(authority_lost);
    let disconnect_reason = loop {
        tokio::select! {
            () = &mut authority_lost => { break Some("assistant_authority_changed"); }

            () = slot_cancel.cancelled() => {
                break Some("capacity_slot_lost");
            }
            _ = &mut tunnel_timeout => {
                let _ = socket
                    .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: 1008,
                        reason: "SSH tunnel reached maximum duration".into(),
                    })))
                    .await;
                break Some("max_tunnel_duration_exceeded");
            }
            ws_message = socket.next() => {
                match ws_message {
                    Some(Ok(Message::Binary(bytes))) => {
                        from_client_bytes += bytes.len() as u64;
                        if tcp_stream.write_all(&bytes).await.is_err() {
                            break Some("downstream_write_failed");
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break Some("client_write_failed");
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break Some("client_closed");
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Text(_))) => {
                        let _ = socket.send(Message::Close(Some(axum::extract::ws::CloseFrame {
                            code: 1003,
                            reason: "SSH tunnel accepts binary frames only".into(),
                        }))).await;
                        break Some("invalid_client_frame");
                    }
                    Some(Err(_)) => break Some("client_socket_error"),
                }
            }
            tcp_read = tcp_stream.read(&mut read_buf) => {
                match tcp_read {
                    Ok(0) => break Some("downstream_closed"),
                    Ok(n) => {
                        to_client_bytes += n as u64;
                        if socket.send(Message::Binary(read_buf[..n].to_vec().into())).await.is_err() {
                            break Some("client_write_failed");
                        }
                    }
                    Err(_) => break Some("downstream_read_failed"),
                }
            }
        }
    };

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
        tracing::warn!(service_id = %service_id, error = %error, "Failed to settle SSH usage meter");
    }
    audit_service::log_async(
        state.db.clone(),
        Some(user_id.clone()),
        "ssh_tunnel_disconnected".to_string(),
        Some(serde_json::json!({
            "service_id": service_id,
            "session_id": session_id,
            "routed_via": "ssh",
            "duration_ms": duration_ms,
            "bytes_from_client": from_client_bytes,
            "bytes_to_client": to_client_bytes,
            "disconnect_reason": disconnect_reason,
        })),
        client_meta.ip_address,
        client_meta.user_agent,
        None,
        None,
    );

    // Telemetry: ssh.tunnel_closed (direct path).
    // Best-effort: normal close only, abrupt close may miss -- see
    // TELEMETRY.md §6.5.
    emit_event(
        state.telemetry.as_deref(),
        &user_id,
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::SshTunnelClosed {
            service_slug,
            duration_ms,
        },
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn handle_node_ssh_socket(
    state: AppState,
    service_id: String,
    service_slug: String,
    ssh_service: crate::models::downstream_service::SshServiceConfig,
    mut socket: WebSocket,
    user_id: String,
    api_key_id: Option<String>,
    session_id: String,
    started_at: Instant,
    client_meta: TunnelClientMeta,
    node_route: crate::services::node_routing_service::NodeRoute,
    tele: TelemetryContext,
    metered: crate::services::billing::MeteredProxyContext,
    billing_egress_permit: crate::services::billing::route_inventory::BillingEgressPermit,
    slot_cancel: tokio_util::sync::CancellationToken,
    approval_chat: Option<
        std::sync::Arc<crate::services::assistant_acknowledgement_service::ChatAuthority>,
    >,
    approval_auto: Option<crate::services::assistant_acknowledgement_service::AutoAllowed>,
    session_admission: Option<crate::services::assistant_ssh_session::SessionAdmission>,
) {
    let all_node_ids: Vec<&str> = std::iter::once(node_route.node_id.as_str())
        .chain(node_route.fallback_node_ids.iter().map(|id| id.as_str()))
        .collect();

    let mut tunnel_rx = None;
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
                        "SSH node tunnel signing secret resolution failed"
                    );
                    continue;
                }
            }
        } else {
            None
        };
        if let Some(admission) = session_admission.as_ref()
            && admission.revalidate(&state, Some(node_id)).await.is_err()
        {
            let _ = state
                .billing
                .fail(&metered, "assistant_authority_changed")
                .await;
            let _ = socket.close().await;
            return;
        }
        match state
            .node_dispatch
            .open_ssh_tunnel(
                node_id,
                crate::services::node_ws_manager::NodeSshTunnelRequest {
                    session_id: session_id.clone(),
                    service_id: service_id.clone(),
                    host: ssh_service.host.clone(),
                    port: ssh_service.port,
                },
                signing_secret.as_ref().map(|secret| secret.as_slice()),
                billing_egress_permit,
            )
            .await
        {
            Ok(rx) => {
                tunnel_rx = Some(rx);
                selected_node_id = Some(node_id.to_string());
                break;
            }
            Err(error) => {
                tracing::warn!(service_id = %service_id, node_id = %node_id, error = %error, "SSH node tunnel open failed");
            }
        }
    }

    let Some(mut tunnel_rx) = tunnel_rx else {
        let _ = socket
            .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                code: 1011,
                reason: "Failed to connect downstream SSH target via node".into(),
            })))
            .await;
        audit_service::log_async(
            state.db.clone(),
            Some(user_id),
            "ssh_tunnel_connect_failed".to_string(),
            Some(serde_json::json!({
                "service_id": service_id,
                "session_id": session_id,
                "routed_via": "node",
                "target_host": ssh_service.host,
                "target_port": ssh_service.port,
                "error": "node_connect_failed",
            })),
            client_meta.ip_address,
            client_meta.user_agent,
            None,
            None,
        );
        return;
    };
    let Some(node_id) = selected_node_id else {
        tracing::error!(
            service_id = %service_id,
            session_id = %session_id,
            "Node-routed SSH tunnel opened without a selected node id"
        );
        let _ = socket
            .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                code: 1011,
                reason: "Failed to bind SSH tunnel to node".into(),
            })))
            .await;
        audit_service::log_async(
            state.db.clone(),
            Some(user_id),
            "ssh_tunnel_connect_failed".to_string(),
            Some(serde_json::json!({
                "service_id": service_id,
                "session_id": session_id,
                "routed_via": "node",
                "target_host": ssh_service.host,
                "target_port": ssh_service.port,
                "error": "missing_selected_node_id",
            })),
            client_meta.ip_address,
            client_meta.user_agent,
            None,
            None,
        );
        return;
    };

    let mut from_client_bytes: u64 = 0;
    let mut to_client_bytes: u64 = 0;
    let initial_downstream_bytes = match read_node_ssh_banner(
        &mut tunnel_rx,
        state.config.ssh_connect_timeout_secs,
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(service_id = %service_id, node_id = %node_id, error = %error, "Node-routed SSH tunnel failed banner validation");
            close_node_ssh_tunnel(
                &state,
                &service_id,
                &node_id,
                &session_id,
                "banner_validation_failed",
            );
            let _ = socket
                .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 1011,
                    reason: "Downstream target is not a valid SSH server".into(),
                })))
                .await;
            audit_service::log_async(
                state.db.clone(),
                Some(user_id),
                "ssh_tunnel_connect_failed".to_string(),
                Some(serde_json::json!({
                    "service_id": service_id,
                    "session_id": session_id,
                    "routed_via": "node",
                    "node_id": node_id,
                    "target_host": ssh_service.host,
                    "target_port": ssh_service.port,
                    "error": error.to_string(),
                })),
                client_meta.ip_address,
                client_meta.user_agent,
                None,
                None,
            );
            return;
        }
    };
    if socket
        .send(Message::Binary(initial_downstream_bytes.clone().into()))
        .await
        .is_err()
    {
        close_node_ssh_tunnel(
            &state,
            &service_id,
            &node_id,
            &session_id,
            "banner_send_failed",
        );
        audit_service::log_async(
            state.db.clone(),
            Some(user_id.clone()),
            "ssh_tunnel_connect_failed".to_string(),
            Some(serde_json::json!({
                "service_id": service_id,
                "session_id": session_id,
                "routed_via": "node",
                "node_id": node_id,
                "target_host": ssh_service.host,
                "target_port": ssh_service.port,
                "error": "banner_send_failed",
            })),
            client_meta.ip_address.clone(),
            client_meta.user_agent.clone(),
            None,
            None,
        );
        return;
    }
    if let Err(error) = state.billing.mark_forwarded(&metered).await {
        tracing::warn!(service_id = %service_id, error = %error, "Failed to mark node SSH usage forwarded");
        close_node_ssh_tunnel(
            &state,
            &service_id,
            &node_id,
            &session_id,
            "billing_mark_forwarded_failed",
        );
        return;
    }
    to_client_bytes += initial_downstream_bytes.len() as u64;

    audit_service::log_async(
        state.db.clone(),
        Some(user_id.clone()),
        "ssh_tunnel_connected".to_string(),
        Some(serde_json::json!({
            "service_id": service_id,
            "session_id": session_id,
            "routed_via": "node",
            "node_id": node_id,
            "target_host": ssh_service.host,
            "target_port": ssh_service.port,
        })),
        client_meta.ip_address.clone(),
        client_meta.user_agent.clone(),
        None,
        None,
    );

    if approval_auto.is_none()
        && let Some(admission) = session_admission.as_ref()
    {
        admission.receipt(&state).await;
    }

    approval_service::record_chat_approval(
        &state.db,
        approval_chat.as_deref(),
        approval_auto,
        &service_id,
        &service_slug,
        &operation_descriptor::build_ssh_descriptor(
            operation_descriptor::SshOperationKind::Tunnel,
            None,
        ),
    )
    .await;

    // Telemetry: ssh.tunnel_opened (node path).
    crate::telemetry::observe_and_emit(
        &state,
        &user_id,
        api_key_id.as_deref(),
        &tele,
        TelemetryEvent::SshTunnelOpened {
            service_slug: service_slug.clone(),
            mode: "tunnel".to_string(),
        },
    )
    .await;

    let tunnel_timeout = tokio::time::sleep(Duration::from_secs(
        state.config.ssh_max_tunnel_duration_secs,
    ));
    tokio::pin!(tunnel_timeout);

    let authority_lost = crate::services::assistant_ssh_session::monitor(
        &state,
        session_admission.as_ref(),
        Some(node_id.as_str()),
    );
    tokio::pin!(authority_lost);
    let disconnect_reason = loop {
        tokio::select! {
            () = &mut authority_lost => { break Some("assistant_authority_changed"); }

            () = slot_cancel.cancelled() => {
                break Some("capacity_slot_lost");
            }
            _ = &mut tunnel_timeout => {
                let _ = socket
                    .send(Message::Close(Some(axum::extract::ws::CloseFrame {
                        code: 1008,
                        reason: "SSH tunnel reached maximum duration".into(),
                    })))
                    .await;
                break Some("max_tunnel_duration_exceeded");
            }
            ws_message = socket.next() => {
                match ws_message {
                    Some(Ok(Message::Binary(bytes))) => {
                        from_client_bytes += bytes.len() as u64;
                        if state.node_dispatch.send_ssh_tunnel_data(&node_id, &session_id, &bytes).is_err() {
                            break Some("node_tunnel_send_failed");
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break Some("client_write_failed");
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break Some("client_closed");
                    }
                    Some(Ok(Message::Pong(_))) => {}
                    Some(Ok(Message::Text(_))) => {
                        let _ = socket.send(Message::Close(Some(axum::extract::ws::CloseFrame {
                            code: 1003,
                            reason: "SSH tunnel accepts binary frames only".into(),
                        }))).await;
                        break Some("invalid_client_frame");
                    }
                    Some(Err(_)) => break Some("client_socket_error"),
                }
            }
            tunnel_message = tunnel_rx.recv() => {
                match tunnel_message {
                    Some(crate::services::node_ws_manager::SshTunnelChunk::Data(bytes)) => {
                        to_client_bytes += bytes.len() as u64;
                        if socket.send(Message::Binary(bytes.into())).await.is_err() {
                            break Some("client_write_failed");
                        }
                    }
                    Some(crate::services::node_ws_manager::SshTunnelChunk::Closed(error)) => {
                        break if error.is_some() {
                            Some("node_tunnel_closed_with_error")
                        } else {
                            Some("node_tunnel_closed")
                        };
                    }
                    None => break Some("node_tunnel_channel_closed"),
                }
            }
        }
    };

    close_node_ssh_tunnel(
        &state,
        &service_id,
        &node_id,
        &session_id,
        "session_cleanup",
    );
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
        tracing::warn!(service_id = %service_id, error = %error, "Failed to settle node SSH usage meter");
    }
    audit_service::log_async(
        state.db.clone(),
        Some(user_id.clone()),
        "ssh_tunnel_disconnected".to_string(),
        Some(serde_json::json!({
            "service_id": service_id,
            "session_id": session_id,
            "routed_via": "node",
            "node_id": node_id,
            "duration_ms": duration_ms,
            "bytes_from_client": from_client_bytes,
            "bytes_to_client": to_client_bytes,
            "disconnect_reason": disconnect_reason,
        })),
        client_meta.ip_address,
        client_meta.user_agent,
        None,
        None,
    );

    // Telemetry: ssh.tunnel_closed (node path).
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

pub(crate) async fn session_connection(
    state: &AppState,
    auth: &AuthUser,
    reference: &str,
) -> AppResult<Option<crate::models::user_service::UserService>> {
    if auth.assistant_chat.is_some() {
        match crate::services::assistant_native_execution::ssh_connection(
            state,
            &auth.proxy_resolution_user_id(),
            reference,
        )
        .await
        {
            Ok(row) => Ok(Some(row)),
            Err(AppError::NotFound(_)) => {
                fetch_service(state, reference).await?;
                Ok(None)
            }
            Err(error) => Err(error),
        }
    } else {
        Ok(None)
    }
}

#[cfg(test)]
pub(crate) async fn authorize_ssh_access(
    state: &AppState,
    auth_user: &AuthUser,
    service_id: &str,
) -> AppResult<ssh_service::ResolvedSshAuthContext> {
    let operation = operation_descriptor::build_ssh_descriptor(
        operation_descriptor::SshOperationKind::Tunnel,
        None,
    );
    authorize_ssh_access_for_operation(state, auth_user, service_id, &operation).await
}

#[cfg(test)]
pub(crate) async fn authorize_ssh_access_for_operation(
    state: &AppState,
    auth_user: &AuthUser,
    service_id: &str,
    operation: &operation_descriptor::OperationDescriptor,
) -> AppResult<ssh_service::ResolvedSshAuthContext> {
    let connection = session_connection(state, auth_user, service_id).await?;
    let catalog = connection
        .as_ref()
        .and_then(|row| row.catalog_service_id.as_deref())
        .unwrap_or(service_id);
    authorize_ssh_access_for_connection(state, auth_user, catalog, operation, connection.as_ref())
        .await
}

pub(crate) async fn authorize_ssh_access_for_connection(
    state: &AppState,
    auth_user: &AuthUser,
    service_id: &str,
    operation: &operation_descriptor::OperationDescriptor,
    connection: Option<&crate::models::user_service::UserService>,
) -> AppResult<ssh_service::ResolvedSshAuthContext> {
    let approval_owner_user_id = auth_user.effective_approval_owner_user_id();
    let resolution_user_id = auth_user.proxy_resolution_user_id();
    let service = fetch_service(state, service_id).await?;
    if !service.is_active {
        return Err(AppError::NotFound("SSH service not found".to_string()));
    }
    ssh_service::ensure_ssh_service(&service)?;

    // Select the connection for mode, scope, approvals and billing. Catalog
    // authority is checked independently for its effective owner below.
    let effective_owner = if let Some(connection) = connection {
        let access = crate::services::org_service::resolve_owner_access(
            &state.db,
            &resolution_user_id,
            &connection.user_id,
        )
        .await?;
        let allowed = match &access {
            crate::services::org_service::OwnerAccess::Direct
            | crate::services::org_service::OwnerAccess::AsOrgAdmin { .. } => true,
            crate::services::org_service::OwnerAccess::AsOrgMember { role, .. } => {
                role.can_proxy() && !connection.admin_only
            }
            crate::services::org_service::OwnerAccess::Forbidden => false,
        };
        if !allowed || !access.allows_resource(&connection.id) {
            return Err(AppError::Forbidden("SSH access revoked".into()));
        }
        Some(connection.user_id.clone())
    } else {
        crate::services::proxy_service::ssh_service_owner(
            &state.db,
            &resolution_user_id,
            service_id,
        )
        .await?
    };
    let owner_for_resolution = effective_owner.as_deref().unwrap_or(&resolution_user_id);
    let mut auth_context = if let Some(connection) = connection {
        if connection.catalog_service_id.as_deref() != Some(service.id.as_str()) {
            return Err(AppError::Conflict("SSH catalog identity changed".into()));
        }
        ssh_service::ResolvedSshAuthContext {
            approval_bypass: None,
            concurrency_policy: service.concurrency_policy.clone(),
            mode: connection.ssh_auth_mode,
            service_slug: connection.slug.clone(),
            owner_user_id: connection.user_id.clone(),
        }
    } else {
        ssh_service::resolve_ssh_auth_context_for_owner(&state.db, owner_for_resolution, &service)
            .await?
    };
    use crate::services::catalog_service::{CatalogUse, require_catalog_use};
    let purpose = if auth_context.mode == SshAuthMode::Cert {
        CatalogUse::SshCertificate
    } else {
        CatalogUse::Connection
    };
    require_catalog_use(&state.db, owner_for_resolution, &service, purpose).await?;
    let (approval_outcome, automatic) = approval_service::evaluate_for_chat(
        &state.db,
        &approval_owner_user_id,
        owner_for_resolution,
        service_id,
        operation,
        auth_user.approval_requester_type(),
        &auth_user.approval_requester_id(),
        auth_user.auth_method == AuthMethod::Session,
        // SSH services are not auto-provisioned today, so there is no
        // auto-connected source to exempt from the global fallback here.
        false,
        connection.map(|c| c.id.as_str()),
        auth_user.assistant_chat.as_deref(),
        auth_user.api_key_id.as_deref(),
    )
    .await?;
    if let Some(connection) = connection {
        auth_context.mode = connection.ssh_auth_mode;
        auth_context.service_slug.clone_from(&connection.slug);
        auth_context.owner_user_id.clone_from(&connection.user_id);
    }
    auth_context.approval_bypass = automatic;

    let pending = match approval_outcome {
        approval_service::ApprovalOutcome::Allowed { .. } => return Ok(auth_context),
        approval_service::ApprovalOutcome::Denied => {
            return Err(AppError::Forbidden(
                "Operation denied by approval policy".to_string(),
            ));
        }
        approval_service::ApprovalOutcome::NeedsApproval(pending) => pending,
    };

    let notify_user_ids = approval_service::approval_notification_recipients(
        &state.db,
        &approval_owner_user_id,
        &pending,
    )
    .await?;

    let timeout_recipient = notify_user_ids.first().cloned().ok_or_else(|| {
        AppError::Internal("approval recipient list unexpectedly empty".to_string())
    })?;
    let channel =
        notification_service::get_or_create_channel(&state.db, &timeout_recipient).await?;
    let timeout_secs = channel.approval_timeout_secs;
    let approval_service_slug =
        resolve_ssh_approval_service_slug(&state.db, owner_for_resolution, &service).await?;
    let mut request_operation = approval_service::ApprovalRequestOperation::from_descriptor(
        operation,
        pending.resolution.grant_scope.clone(),
    );
    request_operation.fresh_decision = pending.resolution.fresh_decision;
    request_operation.caller_api_key_id = auth_user.api_key_id.clone();
    request_operation.org_policy = pending.resolution.policy_stamp();
    request_operation.assistant_group = crate::services::org_group_service::approval_binding(
        &state.db,
        auth_user.assistant_group_id.as_deref(),
        &auth_user.user_id.to_string(),
        auth_user.api_key_id.as_deref(),
    )
    .await?;
    request_operation.apply_connected_budget(timeout_secs);
    let approval_request = approval_service::create_approval_request(
        &state.db,
        &state.config,
        &state.http_client,
        state.fcm_auth.as_deref(),
        state.apns_auth.as_deref(),
        &pending.primary_owner_user_id,
        service_id,
        &service.name,
        &approval_service_slug,
        &pending.requester_type,
        &pending.requester_id,
        None,
        request_operation,
        pending.resolution.mode.clone(),
        timeout_secs,
        notify_user_ids,
        pending.resolution.from_org_policy,
    )
    .await?;

    let req_id = approval_request.id.clone();
    approval_service::wait_for_decision(&state.db, &approval_request.id, timeout_secs)
        .await
        .map_err(|error| {
            approval_service::map_wait_for_decision_error(
                error,
                &req_id,
                &state.config.frontend_url,
            )
        })?;
    approval_service::recheck_after_decision(
        &state.db,
        &approval_owner_user_id,
        owner_for_resolution,
        service_id,
        operation,
        false,
        auth_user.api_key_id.as_deref(),
        &approval_request.approval_mode,
    )
    .await?;

    Ok(auth_context)
}

async fn resolve_ssh_approval_service_slug(
    db: &mongodb::Database,
    owner_user_id: &str,
    service: &crate::models::downstream_service::DownstreamService,
) -> AppResult<String> {
    let user_service =
        user_service_service::find_by_catalog_service_id(db, owner_user_id, &service.id).await?;
    Ok(ssh_approval_display_slug(
        user_service.as_ref().map(|svc| svc.slug.as_str()),
        &service.slug,
        &service.name,
    ))
}

fn ssh_approval_display_slug(
    user_service_slug: Option<&str>,
    backing_slug: &str,
    service_name: &str,
) -> String {
    if let Some(slug) = user_service_slug {
        return slug.to_string();
    }
    if !backing_slug.starts_with("_ssh_") {
        return backing_slug.to_string();
    }
    service_name.to_string()
}

async fn read_direct_ssh_banner(
    stream: &mut tokio::net::TcpStream,
    timeout_secs: u64,
) -> AppResult<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(timeout_secs), async {
        let mut buffer = Vec::with_capacity(256);
        let mut chunk = [0_u8; 512];
        loop {
            let read = stream.read(&mut chunk).await.map_err(|error| {
                AppError::BadRequest(format!(
                    "Failed to read SSH banner from downstream: {error}"
                ))
            })?;
            if read == 0 {
                return Err(AppError::BadRequest(
                    "Downstream target closed before sending an SSH banner".to_string(),
                ));
            }
            buffer.extend_from_slice(&chunk[..read]);
            if ssh_banner_validated(&buffer)? {
                return Ok(buffer);
            }
        }
    })
    .await
    .map_err(|_| {
        AppError::BadRequest("Timed out waiting for SSH banner from downstream".to_string())
    })?
}

async fn read_node_ssh_banner(
    tunnel_rx: &mut tokio::sync::mpsc::Receiver<crate::services::node_ws_manager::SshTunnelChunk>,
    timeout_secs: u64,
) -> AppResult<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(timeout_secs), async {
        let mut buffer = Vec::with_capacity(256);
        loop {
            match tunnel_rx.recv().await {
                Some(crate::services::node_ws_manager::SshTunnelChunk::Data(bytes)) => {
                    buffer.extend_from_slice(&bytes);
                    if ssh_banner_validated(&buffer)? {
                        return Ok(buffer);
                    }
                }
                Some(crate::services::node_ws_manager::SshTunnelChunk::Closed(Some(error))) => {
                    return Err(AppError::NodeOffline(format!(
                        "Node tunnel closed before SSH banner: {error}"
                    )));
                }
                Some(crate::services::node_ws_manager::SshTunnelChunk::Closed(None)) | None => {
                    return Err(AppError::NodeOffline(
                        "Node tunnel closed before SSH banner".to_string(),
                    ));
                }
            }
        }
    })
    .await
    .map_err(|_| AppError::BadRequest("Timed out waiting for SSH banner from node".to_string()))?
}

fn ssh_banner_validated(buffer: &[u8]) -> AppResult<bool> {
    let mut offset = 0;
    while let Some(relative_end) = buffer[offset..].iter().position(|byte| *byte == b'\n') {
        let end = offset + relative_end + 1;
        let line = &buffer[offset..end];
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);

        if line.starts_with(b"SSH-2.0-") || line.starts_with(b"SSH-1.99-") {
            return Ok(true);
        }
        if line.starts_with(b"SSH-") {
            return Err(AppError::BadRequest(
                "Downstream target returned an unsupported SSH banner".to_string(),
            ));
        }

        offset = end;
    }

    if buffer.len() >= MAX_SSH_BANNER_BYTES {
        return Err(AppError::BadRequest(
            "Downstream target did not present an SSH identification banner".to_string(),
        ));
    }

    Ok(false)
}

async fn validate_runtime_ssh_target(
    service_id: &str,
    ssh_service: &crate::models::downstream_service::SshServiceConfig,
) -> AppResult<()> {
    ssh_service::validate_resolved_ssh_target(&ssh_service.host, ssh_service.port)
        .await
        .map_err(|error| {
            tracing::warn!(
                service_id,
                host = %ssh_service.host,
                port = ssh_service.port,
                error = %error,
                "Rejected invalid SSH target during tunnel setup"
            );
            error
        })
}

fn close_node_ssh_tunnel(
    state: &AppState,
    service_id: &str,
    node_id: &str,
    session_id: &str,
    reason: &str,
) {
    if let Err(error) = state.node_dispatch.close_ssh_tunnel(node_id, session_id) {
        tracing::warn!(
            service_id,
            node_id,
            session_id,
            reason,
            error = %error,
            "Failed to close node-routed SSH tunnel"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_SSH_BANNER_BYTES, ssh_approval_display_slug, ssh_banner_validated,
        validate_runtime_ssh_target,
    };
    use crate::models::downstream_service::{DownstreamService, SshServiceConfig};
    use crate::models::ssh_auth_mode::SshAuthMode;

    #[test]
    fn accepts_valid_ssh_banner_after_preamble() {
        let buffer = b"NOTICE banner\r\nSSH-2.0-OpenSSH_9.7\r\n";
        assert!(ssh_banner_validated(buffer).expect("valid banner"));
    }

    #[test]
    fn rejects_unsupported_ssh_version_banner() {
        let error = ssh_banner_validated(b"SSH-1.5-legacy\r\n").expect_err("unsupported banner");
        assert!(error.to_string().contains("unsupported SSH banner"));
    }

    #[test]
    fn rejects_non_ssh_target_when_banner_limit_is_exceeded() {
        let buffer = vec![b'x'; MAX_SSH_BANNER_BYTES];
        let error = ssh_banner_validated(&buffer).expect_err("missing banner");
        assert!(
            error
                .to_string()
                .contains("did not present an SSH identification banner")
        );
    }

    #[test]
    fn ssh_approval_display_slug_prefers_user_service_slug() {
        assert_eq!(
            ssh_approval_display_slug(Some("my-server"), "_ssh_1234", "Shared Label"),
            "my-server"
        );
    }

    #[test]
    fn ssh_approval_display_slug_keeps_legacy_backing_slug_when_human_readable() {
        assert_eq!(
            ssh_approval_display_slug(None, "legacy-ssh-slug", "Shared Label"),
            "legacy-ssh-slug"
        );
    }

    #[test]
    fn ssh_approval_display_slug_falls_back_to_name_for_internal_backing_slug() {
        assert_eq!(
            ssh_approval_display_slug(None, "_ssh_1234", "Shared Label"),
            "Shared Label"
        );
    }

    #[tokio::test]
    async fn allows_private_ip_ssh_target() {
        validate_runtime_ssh_target(
            "svc-1",
            &SshServiceConfig {
                ca_context_version: None,
                host: "192.168.1.50".to_string(),
                port: 22,
                ssh_auth_mode: SshAuthMode::ProxyOnly,
                certificate_auth_enabled: false,
                certificate_ttl_minutes: 30,
                allowed_principals: Vec::new(),
                ca_private_key_encrypted: None,
                ca_public_key: None,
            },
        )
        .await
        .expect("private IPs should be allowed for SSH targets");
    }

    #[tokio::test]
    async fn rejects_metadata_ssh_target() {
        let error = validate_runtime_ssh_target(
            "svc-1",
            &SshServiceConfig {
                ca_context_version: None,
                host: "metadata.google.internal".to_string(),
                port: 22,
                ssh_auth_mode: SshAuthMode::ProxyOnly,
                certificate_auth_enabled: false,
                certificate_ttl_minutes: 30,
                allowed_principals: Vec::new(),
                ca_private_key_encrypted: None,
                ca_public_key: None,
            },
        )
        .await
        .expect_err("metadata endpoint should be blocked");

        assert!(error.to_string().contains("cloud metadata endpoint"));
    }

    // ── authorize_ssh_access: owner / membership access ──────────────────
    // All four SSH endpoints route through authorize_ssh_access. For a private
    // service it should grant access to the service creator and authorized
    // members of the owning org, and deny everyone else -- matching the
    // ownership resolution the HTTP proxy already applies. These two tests
    // cover the deny (non-member) and allow (creator) directions.

    fn ssh_service_row(id: &str, created_by: &str, visibility: &str) -> DownstreamService {
        DownstreamService {
            secret_context_versions: Default::default(),
            offering_kind: Default::default(),
            topics: Vec::new(),
            supplier: None,
            import_source: None,
            destination_targets: Default::default(),
            owner_user_id: None,
            recommended_skill_refs: None,
            skills_revision: 0,
            id: id.to_string(),
            name: "Bastion".to_string(),
            slug: format!("ssh-{id}"),
            description: None,
            base_url: "ssh://10.0.0.5:22".to_string(),
            service_type: "ssh".to_string(),
            visibility: visibility.to_string(),
            auth_method: "none".to_string(),
            auth_key_name: String::new(),
            credential_encrypted: vec![],
            platform_key: None,
            auth_type: None,
            auth_scheme: None,
            openapi_spec_url: None,
            asyncapi_spec_url: None,
            streaming_supported: false,
            ssh_config: Some(SshServiceConfig {
                ca_context_version: None,
                host: "10.0.0.5".to_string(),
                port: 22,
                ssh_auth_mode: SshAuthMode::Cert,
                certificate_auth_enabled: true,
                certificate_ttl_minutes: 30,
                allowed_principals: vec!["ubuntu".to_string()],
                ca_private_key_encrypted: None,
                ca_public_key: None,
            }),
            oauth_client_id: None,
            service_category: "connection".to_string(),
            requires_user_credential: false,
            is_active: true,
            deactivation_cleanup_pending_at: None,
            created_by: created_by.to_string(),
            caller_token_approved_destinations: Default::default(),
            approved_private_base_url: None,
            catalog_manager_created: false,
            tools_manager_created: false,
            icon_url: None,
            tools_credential_frozen: false,
            identity_propagation_mode: "none".to_string(),
            identity_include_user_id: false,
            identity_include_email: false,
            identity_include_name: false,
            identity_include_principal: false,
            identity_jwt_audience: None,
            identity_token_issuer: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: String::new(),
            provider_config_id: None,
            homepage_url: None,
            repository_url: None,
            issues_url: None,
            capabilities: None,
            inference: None,
            git_http: None,
            concurrency_policy: None,
            inference_admin_modified: false,
            credential_verification: None,
            credential_verification_admin_modified: false,
            billing: None,
            auth_notes: None,
            known_limitations: None,
            required_permissions: None,
            examples_url: None,
            recommended_skills: None,
            custom_user_agent: None,
            default_request_headers: None,
            ws_frame_injections: vec![],
            developer_app_ids: None,
            app_access: None,
            refused_app_ids: Vec::new(),
            introspection_client_ids: None,
            token_exchange_config: None,
            anonymous_endpoints: Vec::new(),
            proxy_operation_policy: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    #[tokio::test]
    async fn authorize_ssh_access_denies_non_member_of_private_org_service() {
        use crate::errors::AppError;
        use crate::models::downstream_service::COLLECTION_NAME as DOWNSTREAM_SERVICES;
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user, test_user};

        let Some(db) = connect_test_database("ssh_authz_nonmember").await else {
            eprintln!("Skipping MongoDB-backed test; no test database available");
            return;
        };

        let org_id = uuid::Uuid::new_v4().to_string();
        let outsider_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();

        db.collection::<User>(USERS)
            .insert_one(test_user(&org_id, UserType::Org))
            .await
            .expect("insert org");
        db.collection::<User>(USERS)
            .insert_one(test_user(&outsider_id, UserType::Person))
            .await
            .expect("insert outsider");
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(ssh_service_row(&service_id, &org_id, "private"))
            .await
            .expect("insert org-owned private ssh service");

        let state = test_app_state(db);
        let err = super::authorize_ssh_access(&state, &test_auth_user(&outsider_id), &service_id)
            .await
            .expect_err("a non-member must be denied a private org SSH service");
        assert!(
            matches!(err, AppError::NotFound(_)),
            "expected NotFound (no existence leak), got {err:?}"
        );
    }

    #[tokio::test]
    async fn ssh_certificate_authority_requires_catalog_entitlement() {
        use crate::models::downstream_service::COLLECTION_NAME as SERVICES;
        use crate::models::user_service::{COLLECTION_NAME as CONNECTIONS, UserService};
        use crate::test_utils::{
            connect_transaction_test_database, set_test_approval_preference, test_app_state,
            test_auth_user, test_user_service,
        };

        let db = connect_transaction_test_database("ssh_catalog_entitlement").await;
        let actor = uuid::Uuid::new_v4().to_string();
        let owner = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let catalog = ssh_service_row(&service_id, &owner, "private");
        db.collection::<DownstreamService>(SERVICES)
            .insert_one(catalog)
            .await
            .unwrap();
        let mut connection = test_user_service(
            "connection",
            &actor,
            "ssh-service",
            "endpoint",
            Some(&service_id),
            None,
        );
        connection.service_type = "ssh".into();
        connection.ssh_auth_mode = SshAuthMode::Cert;
        db.collection::<UserService>(CONNECTIONS)
            .insert_one(connection)
            .await
            .unwrap();
        set_test_approval_preference(&db, &actor, false).await;
        let state = test_app_state(db);
        assert!(matches!(
            super::authorize_ssh_access(&state, &test_auth_user(&actor), &service_id).await,
            Err(crate::errors::AppError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn personal_ssh_alias_uses_current_org_connection_scope() {
        use crate::models::org_membership::{OrgMembership, OrgRole};
        use crate::models::user::{User, UserType};
        use crate::models::user_service::UserService;
        use crate::test_utils::{
            connect_transaction_test_database, set_test_approval_preference, test_app_state,
            test_auth_user, test_membership, test_user, test_user_service,
        };

        let db = connect_transaction_test_database("ssh_alias_org_scope").await;
        let org = uuid::Uuid::new_v4().to_string();
        let actor = uuid::Uuid::new_v4().to_string();
        let catalog = ssh_service_row("catalog", &org, "private");
        db.collection::<User>(crate::models::user::COLLECTION_NAME)
            .insert_many([
                test_user(&actor, UserType::Person),
                test_user(&org, UserType::Org),
            ])
            .await
            .unwrap();
        db.collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
            .insert_one(&catalog)
            .await
            .unwrap();
        let mut org_row = test_user_service(
            "org-connection",
            &org,
            "org-ssh",
            "org-endpoint",
            Some(&catalog.id),
            None,
        );
        org_row.service_type = "ssh".into();
        org_row.ssh_auth_mode = SshAuthMode::Cert;
        let mut personal = org_row.clone();
        personal.id = "personal-connection".into();
        personal.user_id.clone_from(&actor);
        db.collection::<UserService>(crate::models::user_service::COLLECTION_NAME)
            .insert_many([org_row.clone(), personal])
            .await
            .unwrap();
        let memberships =
            db.collection::<OrgMembership>(crate::models::org_membership::COLLECTION_NAME);
        let membership = test_membership(&org, &actor, OrgRole::Member, Some(vec![org_row.id]));
        memberships.insert_one(&membership).await.unwrap();
        set_test_approval_preference(&db, &actor, false).await;
        let state = test_app_state(db);
        let auth = test_auth_user(&actor);
        super::authorize_ssh_access(&state, &auth, &catalog.id)
            .await
            .unwrap();
        memberships
            .update_one(
                mongodb::bson::doc! {"_id": &membership.id},
                mongodb::bson::doc! {"$set": {"allowed_service_ids": []}},
            )
            .await
            .unwrap();
        assert!(matches!(
            super::authorize_ssh_access(&state, &auth, &catalog.id).await,
            Err(crate::errors::AppError::NotFound(_))
        ));
    }

    #[tokio::test]
    async fn authorize_ssh_access_allows_service_creator() {
        use crate::models::downstream_service::COLLECTION_NAME as DOWNSTREAM_SERVICES;
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user, test_user};

        let Some(db) = connect_test_database("ssh_authz_creator").await else {
            eprintln!("Skipping MongoDB-backed test; no test database available");
            return;
        };

        let creator_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();

        db.collection::<User>(USERS)
            .insert_one(test_user(&creator_id, UserType::Person))
            .await
            .expect("insert creator");
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(ssh_service_row(&service_id, &creator_id, "private"))
            .await
            .expect("insert creator-owned private ssh service");

        let state = test_app_state(db);
        super::authorize_ssh_access(&state, &test_auth_user(&creator_id), &service_id)
            .await
            .expect("the service creator must retain access to their own private SSH service");
    }

    #[tokio::test]
    async fn authorize_ssh_access_carries_service_account_owner_to_billing() {
        use crate::models::downstream_service::COLLECTION_NAME as DOWNSTREAM_SERVICES;
        use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
        use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
        use crate::mw::auth::AuthMethod;
        use crate::test_utils::{
            connect_test_database, test_app_state, test_auth_user, test_user, test_user_service,
        };

        let Some(db) = connect_test_database("ssh_authz_service_account_owner").await else {
            eprintln!("Skipping MongoDB-backed test; no test database available");
            return;
        };

        let catalog_author_id = uuid::Uuid::new_v4().to_string();
        let owner_id = uuid::Uuid::new_v4().to_string();
        crate::test_utils::set_test_approval_preference(&db, &owner_id, false).await;

        let service_account_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let user_service_id = uuid::Uuid::new_v4().to_string();

        db.collection::<User>(USERS)
            .insert_one(test_user(&owner_id, UserType::Person))
            .await
            .expect("insert service-account owner");
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(ssh_service_row(&service_id, &catalog_author_id, "public"))
            .await
            .expect("insert catalog SSH service");
        let mut user_service = test_user_service(
            &user_service_id,
            &owner_id,
            "owner-ssh",
            &uuid::Uuid::new_v4().to_string(),
            Some(&service_id),
            None,
        );
        user_service.service_type = "ssh".to_string();
        user_service.ssh_auth_mode = SshAuthMode::NodeKey;
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(user_service)
            .await
            .expect("insert owner SSH service");

        let state = test_app_state(db);
        let mut auth_user = test_auth_user(&service_account_id);
        auth_user.auth_method = AuthMethod::ServiceAccount;
        auth_user.approval_owner_user_id = Some(owner_id.clone());

        let auth_context = super::authorize_ssh_access(&state, &auth_user, &service_id)
            .await
            .expect("service account should use its owner's SSH service");
        let billing_principal_user_id = auth_user.proxy_resolution_user_id();
        let payer = state
            .billing
            .owner_resolver()
            .resolve_for_ordinary_execution(
                &billing_principal_user_id,
                &auth_context.owner_user_id,
                crate::models::usage_meter::CredentialClass::NodeManaged,
            )
            .await
            .expect("resolve service-account SSH payer");

        assert_eq!(auth_context.owner_user_id, owner_id);
        assert_eq!(auth_context.service_slug, "owner-ssh");
        assert_eq!(auth_context.mode, SshAuthMode::NodeKey);
        assert_eq!(payer.owner_id, owner_id);
        assert_ne!(payer.owner_id, service_account_id);
        assert_ne!(payer.owner_id, catalog_author_id);
    }

    // ── ssh_banner_validated: additional edge cases ──────────────────────

    #[test]
    fn accepts_ssh_2_0_banner_without_preamble() {
        let buffer = b"SSH-2.0-OpenSSH_9.7\r\n";
        assert!(ssh_banner_validated(buffer).expect("valid banner"));
    }

    #[test]
    fn accepts_ssh_1_99_compatibility_banner() {
        let buffer = b"SSH-1.99-OpenSSH_9.7\r\n";
        assert!(ssh_banner_validated(buffer).expect("valid 1.99 banner"));
    }

    #[test]
    fn accepts_banner_with_lf_only_line_endings() {
        let buffer = b"SSH-2.0-dropbear\n";
        assert!(ssh_banner_validated(buffer).expect("valid LF-only banner"));
    }

    #[test]
    fn returns_false_when_buffer_has_no_complete_line() {
        // No newline yet -- banner validation should return Ok(false) to request
        // more data.
        let buffer = b"SSH-2.0-OpenSSH";
        assert!(!ssh_banner_validated(buffer).expect("incomplete line"));
    }

    #[test]
    fn returns_false_for_empty_buffer() {
        assert!(!ssh_banner_validated(b"").expect("empty buffer"));
    }

    #[test]
    fn returns_false_for_preamble_only_no_banner_yet() {
        // Pre-banner lines that are not SSH identification strings. The spec
        // allows servers to send informational lines before the banner.
        let buffer = b"NOTICE: please accept terms\r\n";
        assert!(!ssh_banner_validated(buffer).expect("preamble without banner"));
    }

    #[test]
    fn rejects_ssh_1_0_banner() {
        let error = ssh_banner_validated(b"SSH-1.0-ancient\r\n")
            .expect_err("SSH-1.0 should be unsupported");
        assert!(error.to_string().contains("unsupported SSH banner"));
    }

    #[test]
    fn rejects_ssh_3_0_banner() {
        let error =
            ssh_banner_validated(b"SSH-3.0-future\r\n").expect_err("SSH-3.0 should be unsupported");
        assert!(error.to_string().contains("unsupported SSH banner"));
    }

    #[test]
    fn accepts_banner_after_multiple_preamble_lines() {
        let buffer = b"NOTICE: line1\r\nNOTICE: line2\r\nSSH-2.0-OpenSSH_9.7\r\n";
        assert!(ssh_banner_validated(buffer).expect("banner after multi-line preamble"));
    }

    #[test]
    fn rejects_when_preamble_exactly_at_max_bytes_with_no_banner() {
        // Fill the buffer to exactly MAX_SSH_BANNER_BYTES with non-banner lines.
        let line = b"AAAA\n";
        let count = MAX_SSH_BANNER_BYTES / line.len();
        let mut buffer = Vec::with_capacity(MAX_SSH_BANNER_BYTES);
        for _ in 0..count {
            buffer.extend_from_slice(line);
        }
        // Pad remainder with newline-terminated content to reach the limit.
        while buffer.len() < MAX_SSH_BANNER_BYTES {
            buffer.push(b'X');
        }
        let error = ssh_banner_validated(&buffer).expect_err("should exceed limit");
        assert!(
            error
                .to_string()
                .contains("did not present an SSH identification banner")
        );
    }

    #[test]
    fn banner_validated_just_under_limit_returns_false() {
        // Buffer filled with non-newline bytes just under the limit should
        // return Ok(false) because the banner might still arrive.
        let buffer = vec![b'x'; MAX_SSH_BANNER_BYTES - 1];
        assert!(!ssh_banner_validated(&buffer).expect("under limit, no newline"));
    }

    // ── ssh_approval_display_slug: additional edge cases ────────────────

    #[test]
    fn ssh_approval_display_slug_returns_empty_user_slug_as_is() {
        // An empty user-service slug is still preferred -- the function does not
        // second-guess what the user configured.
        assert_eq!(
            ssh_approval_display_slug(Some(""), "_ssh_abc", "Service Name"),
            ""
        );
    }

    #[test]
    fn ssh_approval_display_slug_with_underscore_ssh_prefix_variations() {
        // Only the exact `_ssh_` prefix triggers the name fallback.
        assert_eq!(
            ssh_approval_display_slug(None, "_sshx_1234", "Name"),
            "_sshx_1234"
        );
        assert_eq!(
            ssh_approval_display_slug(None, "_ssh_", "My Server"),
            "My Server"
        );
    }

    #[test]
    fn ssh_approval_display_slug_falls_back_to_empty_service_name() {
        assert_eq!(ssh_approval_display_slug(None, "_ssh_foo", ""), "");
    }

    // ── Struct serialization / deserialization ───────────────────────────

    #[test]
    fn issue_ssh_certificate_request_deserialization() {
        let json = r#"{"public_key":"ssh-ed25519 AAAA...","principal":"deploy"}"#;
        let req: super::IssueSshCertificateRequest =
            serde_json::from_str(json).expect("deserialize request");
        assert_eq!(req.public_key, "ssh-ed25519 AAAA...");
        assert_eq!(req.principal, "deploy");
    }

    #[test]
    fn issue_ssh_certificate_response_serialization() {
        let resp = super::IssueSshCertificateResponse {
            service_id: "svc-1".to_string(),
            key_id: "key-1".to_string(),
            principal: "deploy".to_string(),
            certificate: "cert-data".to_string(),
            ca_public_key: "ca-pub".to_string(),
            valid_after: "2024-01-01T00:00:00Z".to_string(),
            valid_before: "2024-01-01T01:00:00Z".to_string(),
        };
        let json = serde_json::to_value(&resp).expect("serialize response");
        assert_eq!(json["service_id"], "svc-1");
        assert_eq!(json["key_id"], "key-1");
        assert_eq!(json["principal"], "deploy");
        assert_eq!(json["certificate"], "cert-data");
        assert_eq!(json["ca_public_key"], "ca-pub");
        assert_eq!(json["valid_after"], "2024-01-01T00:00:00Z");
        assert_eq!(json["valid_before"], "2024-01-01T01:00:00Z");
    }

    #[test]
    fn max_ssh_banner_bytes_is_4kb() {
        assert_eq!(MAX_SSH_BANNER_BYTES, 4096);
    }
    #[tokio::test]
    async fn ssh_exec_tunnel_and_terminal_honor_only_the_calling_keys_block() {
        use super::{
            AppError, AuthMethod, authorize_ssh_access_for_operation, operation_descriptor,
        };
        use crate::models::user::UserType;
        use crate::test_utils::{connect_test_database, test_app_state, test_auth_user, test_user};
        let db = connect_test_database("ssh_key_rules").await.unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        let id = uuid::Uuid::new_v4().to_string();
        db.collection(crate::models::user::COLLECTION_NAME)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        db.collection(crate::models::downstream_service::COLLECTION_NAME)
            .insert_one(ssh_service_row(&id, &owner, "private"))
            .await
            .unwrap();
        crate::test_utils::set_test_approval_preference(&db, &owner, false).await;
        let state = test_app_state(db.clone());
        let mut auth = test_auth_user(&owner);
        auth.auth_method = AuthMethod::ApiKey;
        auth.api_key_id = Some("key-a".into());
        for (kind, command) in [
            (
                operation_descriptor::SshOperationKind::Exec,
                Some("ls /tmp"),
            ),
            (operation_descriptor::SshOperationKind::Tunnel, None),
            // Web terminals use the same whole-session Tunnel descriptor.
            (operation_descriptor::SshOperationKind::Tunnel, None),
        ] {
            let operation = operation_descriptor::build_ssh_descriptor(kind, command);
            let configs = db.collection::<mongodb::bson::Document>("service_approval_configs");
            configs.insert_one(mongodb::bson::doc! {"_id":uuid::Uuid::new_v4().to_string(),"user_id":&owner,"service_id":&id,"service_name":"SSH",
                "approval_required":false,"rules":[{"resource_pattern":"*","effect":"deny","api_key_ids":["key-a"]}],
                "created_at":mongodb::bson::DateTime::now(),"updated_at":mongodb::bson::DateTime::now()}).await.unwrap();
            for (key, denied) in [(Some("key-a"), true), (Some("key-b"), false), (None, false)] {
                auth.api_key_id = key.map(str::to_owned);
                // Browser Session bypass must still honor general Deny.
                auth.auth_method = if key.is_some() {
                    AuthMethod::ApiKey
                } else {
                    AuthMethod::Session
                };
                let result =
                    authorize_ssh_access_for_operation(&state, &auth, &id, &operation).await;
                assert_eq!(
                    matches!(result, Err(AppError::Forbidden(_))),
                    denied,
                    "{key:?}/{operation:?}: {result:?}"
                );
                if !denied {
                    result.unwrap();
                }
            }
            configs
                .update_many(
                    mongodb::bson::doc! {},
                    mongodb::bson::doc! {"$set":{"rules.0.api_key_ids":[]}},
                )
                .await
                .unwrap();
            for key in [Some("key-a"), Some("key-b"), None] {
                auth.api_key_id = key.map(str::to_owned);
                assert!(matches!(
                    authorize_ssh_access_for_operation(&state, &auth, &id, &operation).await,
                    Err(AppError::Forbidden(_))
                ));
            }
            configs.delete_many(mongodb::bson::doc! {}).await.unwrap();
        }
        crate::test_utils::drop_test_database(&db).await;
    }
}

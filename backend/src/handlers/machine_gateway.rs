//! Node-signed service calls execute with the live key of a server-issued job.
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::machine_job::{COLLECTION_NAME as JOBS, MachineJob},
    mw::auth::AuthUser,
    services::{
        billing::{BillingIngress, route_inventory::BillingRoutePolicy},
        node_service,
        node_ws_manager::NodeOutboundMessage,
    },
};
use axum::{
    body::Body,
    http::Request,
    response::{IntoResponse, Response},
};
use futures::StreamExt;
use mongodb::bson::doc;
use nyxid_machine::{
    binary::{Frame, Kind},
    signing::ReplayGuard,
};
use serde_json::json;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::{Mutex, mpsc};

pub struct Session {
    uploads: Mutex<HashMap<uuid::Uuid, Upload>>,
    calls: Mutex<HashMap<uuid::Uuid, ActiveCall>>,
    closed: tokio_util::sync::CancellationToken,
    replay: Mutex<ReplayGuard>,
    sender: mpsc::Sender<NodeOutboundMessage>,
}

struct ActiveCall {
    job_id: String,
    cancel: tokio_util::sync::CancellationToken,
}

struct Upload {
    sender: mpsc::Sender<Result<Vec<u8>, std::io::Error>>,
    sequence: u64,
}

impl Session {
    pub fn new(sender: mpsc::Sender<NodeOutboundMessage>) -> Arc<Self> {
        Arc::new(Self {
            uploads: Mutex::new(HashMap::new()),
            calls: Mutex::new(HashMap::new()),
            closed: tokio_util::sync::CancellationToken::new(),
            replay: Mutex::new(ReplayGuard::default()),
            sender,
        })
    }
    pub async fn receive(&self, frame: Frame<'_>) {
        if frame.kind == Kind::GatewayCancel {
            if let Some(call) = self.calls.lock().await.get(&frame.id) {
                call.cancel.cancel();
            }
            return;
        }
        if !matches!(frame.kind, Kind::GatewayUpload | Kind::GatewayUploadAbort) {
            return;
        }
        let (sender, valid) = {
            let mut uploads = self.uploads.lock().await;
            let Some(upload) = uploads.get_mut(&frame.id) else {
                return;
            };
            let valid = upload.sequence == frame.sequence && frame.kind != Kind::GatewayUploadAbort;
            upload.sequence += 1;
            let sender = upload.sender.clone();
            if frame.end || !valid {
                uploads.remove(&frame.id);
            }
            (sender, valid)
        };
        if !valid {
            let _ = sender.try_send(Err(std::io::Error::other("machine upload interrupted")));
            return;
        }
        if !frame.bytes.is_empty()
            && !tokio::time::timeout(
                Duration::from_secs(1),
                sender.send(Ok(frame.bytes.to_vec())),
            )
            .await
            .is_ok_and(|r| r.is_ok())
        {
            self.uploads.lock().await.remove(&frame.id);
            if let Some(call) = self.calls.lock().await.get(&frame.id) {
                call.cancel.cancel();
            }
            return;
        }
        if frame.end {
            let _ = tokio::time::timeout(Duration::from_secs(1), sender.send(Ok(Vec::new()))).await;
        }
    }
    pub async fn start(
        self: &Arc<Self>,
        state: AppState,
        node_id: &str,
        request: nyxid_machine::Request,
    ) {
        if request.operation == nyxid_machine::Operation::JobFinished {
            if verify(state.clone(), self, node_id, &request).await.is_ok() {
                let job_id = request.parameters["job_id"].as_str().unwrap_or_default();
                let result = finish_request(&state.db, node_id, &request).await;
                // Late completion never overwrites revoked/stopped state. A
                // replay gets an acknowledgement only for its exact binding.
                if result.is_ok() {
                    for call in self
                        .calls
                        .lock()
                        .await
                        .values()
                        .filter(|call| call.job_id == job_id)
                    {
                        call.cancel.cancel();
                    }
                    let _ = self
                        .sender
                        .send(NodeOutboundMessage::Text(
                            (json!({
                                "type":"machine_job_finished_ack", "request_id":request.request_id
                            })
                            .to_string())
                            .into(),
                        ))
                        .await;
                }
            }
            return;
        }
        let session = self.clone();
        let node_id = node_id.to_owned();
        let id = request.request_id.clone();
        let header_timeout = if request.parameters["path"]
            .as_str()
            .is_some_and(|p| p.starts_with("/git/"))
        {
            nyxid_machine::GIT_UPLOAD_TIMEOUT_SECS
        } else {
            120
        };
        let Ok(uuid) = uuid::Uuid::parse_str(&id) else {
            return;
        };
        let cancel = self.closed.child_token();
        {
            let mut calls = self.calls.lock().await;
            if calls.contains_key(&uuid) {
                return;
            }
            if calls.len() >= 32 {
                drop(calls);
                // A node must get a bounded HTTP failure, not wait for the
                // request timeout when its gateway concurrency is exhausted.
                let response = AppError::RateLimited.into_response();
                let status = response.status().as_u16();
                let bytes = axum::body::to_bytes(response.into_body(), 65536)
                    .await
                    .unwrap_or_default();
                let reply = async {
                    self.sender
                        .send(NodeOutboundMessage::Text(
                            (json!({
                                "type":"machine_service_response",
                                "request_id":id,
                                "status":status,
                                "headers":[["content-type","application/json"]]
                            })
                            .to_string())
                            .into(),
                        ))
                        .await
                        .ok()?;
                    let frame = (Frame {
                        kind: Kind::GatewayDownload,
                        end: true,
                        id: uuid,
                        sequence: 0,
                        bytes: &bytes,
                    })
                    .encode()
                    .ok()?;
                    self.sender
                        .send(NodeOutboundMessage::Binary(frame))
                        .await
                        .ok()
                };
                let _ = tokio::time::timeout(Duration::from_secs(1), reply).await;
                return;
            }
            calls.insert(
                uuid,
                ActiveCall {
                    job_id: request.parameters["job_id"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                    cancel: cancel.clone(),
                },
            );
        }
        let (tx, rx) = mpsc::channel(16);
        {
            let mut uploads = self.uploads.lock().await;
            uploads.insert(
                uuid,
                Upload {
                    sender: tx,
                    sequence: 0,
                },
            );
        }
        #[cfg(test)]
        let target_client = crate::services::proxy_service::TARGET_HTTP_CLIENT_BUILDER
            .try_with(Clone::clone)
            .ok();
        crate::services::shutdown::process().spawn(async move {
            let execute = execute_service_response(
                &state,
                &session,
                &node_id,
                request,
                rx,
                &id,
                uuid,
                header_timeout,
            );
            #[cfg(test)]
            let execute = async {
                if let Some(builder) = target_client {
                    crate::services::proxy_service::TARGET_HTTP_CLIENT_BUILDER
                        .scope(builder, execute)
                        .await;
                } else {
                    execute.await;
                }
            };
            tokio::select! {
                _ = execute => {},
                _ = cancel.cancelled() => {
                    // Abort also releases a node still waiting for response
                    // headers: removing its pending row drops that oneshot.
                    if let Ok(frame) = (Frame {
                        kind: Kind::GatewayDownloadAbort,
                        end: true,
                        id: uuid,
                        sequence: 0,
                        bytes: &[],
                    }).encode() {
                        let _ = tokio::time::timeout(
                            Duration::from_secs(1),
                            session.sender.send(NodeOutboundMessage::Binary(frame)),
                        ).await;
                    }
                }
            }
            session.uploads.lock().await.remove(&uuid);
            session.calls.lock().await.remove(&uuid);
        });
    }
    pub async fn close(&self) {
        self.closed.cancel();
        self.uploads.lock().await.clear();
    }
}

// Construct the response future outside Session's select/task-local poll frames.
// Its header/body temporaries must not multiply the nested proxy stack cost.
#[allow(clippy::too_many_arguments)]
fn execute_service_response<'a>(
    state: &'a AppState,
    session: &'a Session,
    node_id: &'a str,
    request: nyxid_machine::Request,
    rx: mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
    id: &'a str,
    uuid: uuid::Uuid,
    header_timeout: u64,
) -> futures::future::BoxFuture<'a, ()> {
    Box::pin(async move {
        let request_method = request.parameters["method"]
            .as_str()
            .unwrap_or("GET")
            .to_owned();
        let response = tokio::time::timeout(
            Duration::from_secs(header_timeout),
            authorize_and_execute(state, session, node_id, request, rx),
        )
        .await;
        let response = match response {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => error.into_response(),
            Err(_) => AppError::NodeProxyTimeout.into_response(),
        };
        let status = response.status().as_u16();
        // Machine calls execute the proxy directly, outside the public router.
        let mut forwarded = axum::http::HeaderMap::new();
        for (name, value) in response.headers() {
            if nyxid_machine::gateway::should_forward_response_header(name.as_str(), status) {
                forwarded.append(name.clone(), value.clone());
            }
        }
        nyxid_service_adapters::response_cache::prevent_shared_caching(&mut forwarded);
        let headers: Vec<_> = forwarded
            .iter()
            .filter_map(|(k, v)| {
                v.to_str()
                    .ok()
                    .map(|v| (k.as_str().to_owned(), v.to_owned()))
            })
            .collect();
        if nyxid_machine::gateway::is_bodyless_response(&request_method, status) {
            // Drain the empty stream before sending headers so proxy billing
            // settlement and diagnostics finish before the node completes the
            // bodyless response.
            let mut body = response.into_body().into_data_stream();
            while let Some(Ok(_)) = body.next().await {}
            if session
                .sender
                .send(NodeOutboundMessage::Text(
                    (json!({
                        "type":"machine_service_response",
                        "request_id":id,
                        "status":status,
                        "headers":headers
                    })
                    .to_string())
                    .into(),
                ))
                .await
                .is_ok()
                && let Ok(frame) = (Frame {
                    kind: Kind::GatewayDownload,
                    end: true,
                    id: uuid,
                    sequence: 0,
                    bytes: &[],
                })
                .encode()
            {
                let _ = session
                    .sender
                    .send(NodeOutboundMessage::Binary(frame))
                    .await;
            }
            return;
        }
        if session
            .sender
            .send(NodeOutboundMessage::Text(
                (json!({
                    "type":"machine_service_response",
                    "request_id":id,
                    "status":status,
                    "headers":headers
                })
                .to_string())
                .into(),
            ))
            .await
            .is_ok()
        {
            let mut body = response.into_body().into_data_stream();
            let mut sequence = 0;
            let mut aborted = false;
            while let Some(result) = body.next().await {
                let Ok(bytes) = result else {
                    aborted = true;
                    break;
                };
                for chunk in bytes.chunks(nyxid_machine::STREAM_CHUNK_BYTES) {
                    let Ok(frame) = (Frame {
                        kind: Kind::GatewayDownload,
                        end: false,
                        id: uuid,
                        sequence,
                        bytes: chunk,
                    })
                    .encode() else {
                        return;
                    };
                    if session
                        .sender
                        .send(NodeOutboundMessage::Binary(frame))
                        .await
                        .is_err()
                    {
                        return;
                    }
                    sequence += 1;
                }
            }
            if let Ok(frame) = (Frame {
                kind: if aborted {
                    Kind::GatewayDownloadAbort
                } else {
                    Kind::GatewayDownload
                },
                end: true,
                id: uuid,
                sequence,
                bytes: &[],
            })
            .encode()
            {
                let _ = session
                    .sender
                    .send(NodeOutboundMessage::Binary(frame))
                    .await;
            }
        }
    })
}

async fn authorize_and_execute(
    state: &AppState,
    session: &Session,
    node_id: &str,
    request: nyxid_machine::Request,
    receiver: mpsc::Receiver<Result<Vec<u8>, std::io::Error>>,
) -> AppResult<Response> {
    let admitted_at = chrono::Utc::now();
    if request.operation != nyxid_machine::Operation::ServiceCall || request.node_id != node_id {
        return Err(AppError::Forbidden("Invalid machine service call".into()));
    }
    verify(state.clone(), session, node_id, &request).await?;
    let p = &request.parameters;
    let id = p["job_id"].as_str().unwrap_or_default();
    // The unique _id index handles the one job-binding lookup. Authority never
    // comes from identity or key IDs supplied by the node.
    let job = crate::services::machine_service::gateway_job(
        &state.db,
        node_id,
        p["runtime_id"].as_str().unwrap_or_default(),
        p["conversation_id"].as_str().unwrap_or_default(),
        id,
    )
    .await?;
    let auth = job_auth(state, &job).await?;
    let binding = state
        .db
        .collection::<mongodb::bson::Document>(JOBS)
        .find_one(doc! {"_id":&job.id})
        .projection(doc! {"machine_authority":1,"external_authority":1})
        .await?;
    if let Some(authority) = binding
        .as_ref()
        .and_then(|r| r.get_document("machine_authority").ok())
        && p["authority_binding"]
            != json!({"context_id":authority.get_str("context_id").unwrap_or_default(),"revision":authority.get_i64("revision").unwrap_or_default(),"lease_id":authority.get_str("lease_id").unwrap_or_default()})
    {
        return Err(AppError::MachineAuthorityStale);
    }

    if let Some(authority) = binding
        .as_ref()
        .and_then(|r| r.get_document("external_authority").ok())
    {
        let expected = json!({"kind":"external","context_id":authority.get_str("context_id").unwrap_or_default(),"grant_id":authority.get_str("grant_id").unwrap_or_default(),"grant_revision":authority.get_i64("grant_revision").unwrap_or_default(),"assignment_revision":authority.get_i64("assignment_revision").unwrap_or_default(),"lease_id":authority.get_str("lease_id").unwrap_or_default()});
        if p["authority_binding"] != expected {
            return Err(AppError::MachineAuthorityStale);
        }
    }
    crate::services::machine_desktop_service::agent_allowed(&state.db, node_id).await?;
    let session_info = state.node_ws_manager.session_info(node_id);
    let controls = if auth.execution_permission.is_some()
        && session_info.is_connected
        && session_info.capabilities_resolved
        && session_info.capabilities.machine_execution_approval_v1
    {
        p.get("execution_approval")
            .map(|value| {
                serde_json::from_value::<nyxid_machine::gateway::ExecutionApproval>(value.clone())
                    .map_err(|_| {
                        AppError::ValidationError("Invalid Machine approval protocol".into())
                    })
            })
            .transpose()?
    } else {
        None
    };
    if controls.as_ref().is_some_and(|c| c.version != 1) {
        return Err(AppError::ValidationError(
            "Unsupported Machine approval protocol".into(),
        ));
    }
    if let Some(path) = p["path"]
        .as_str()
        .filter(|path| path.starts_with("/_nyxid/"))
    {
        if controls.is_none() || p["method"] != "GET" {
            return Err(AppError::NotFound("Permission request not found".into()));
        }
        let id = path
            .strip_prefix("/_nyxid/approvals/")
            .and_then(|s| s.strip_suffix("/status"))
            .filter(|s| uuid::Uuid::parse_str(s).is_ok())
            .ok_or_else(|| AppError::NotFound("Permission request not found".into()))?;
        let execution =
            crate::services::execution_permission_dispatch::proposals::v2::machine_readback(
                state, &auth, &job, id,
            )
            .await?;
        return Ok(axum::Json(json!({"execution":execution})).into_response());
    }

    let raw_path = p["path"]
        .as_str()
        .ok_or_else(|| AppError::ValidationError("Invalid gateway path".into()))?;
    if raw_path.len() > 8192 {
        return Err(AppError::ValidationError("Gateway path too long".into()));
    }
    let method = p["method"].as_str().unwrap_or("GET");
    let available = if matches!(
        job.binding,
        Some(crate::models::machine_job::MachineJobBinding::External { .. })
    ) {
        crate::services::machine_gateway_service::external_services(
            &state.db,
            &job.user_id,
            &auth.allowed_service_ids,
        )
        .await?
    } else {
        crate::services::machine_gateway_service::services(&state.db, &job.user_id, &job.api_key_id)
            .await?
    };
    let is_declared = |row: &&crate::services::machine_gateway_service::AvailableService| {
        job.services
            .iter()
            .any(|grant| grant.id == row.id && grant.slug == row.slug)
    };
    let selected;
    let git;
    let gateway_prefix;
    let (slug, path) = if raw_path.starts_with("/git/") {
        let (host, path) = crate::services::machine_gateway_service::git_path(raw_path, method)?;
        selected = available.iter().filter(is_declared).find(|row| {
            row.git.as_ref().is_some_and(|git| {
                crate::services::machine_gateway_service::git_host(git).ok().as_deref() == Some(host)
            })
        }).ok_or_else(|| AppError::ApiKeyScopeForbidden(
            format!("Declare the connected git host service for {host} in services on nyx__machine_exec"),
        ))?;
        git = selected.git.clone();
        gateway_prefix = format!("/git/{host}/");
        (selected.slug.as_str(), path)
    } else {
        let (slug, path) = raw_path
            .strip_prefix("/s/")
            .and_then(|p| p.split_once('/'))
            .ok_or_else(|| {
                AppError::ValidationError("Use /s/{slug}/{path} or /git/{host}/{repository}".into())
            })?;
        selected = available.iter().filter(is_declared).find(|row| row.slug == slug)
            .ok_or_else(|| AppError::ApiKeyScopeForbidden(format!(
                "Declare {slug} in services on nyx__machine_exec; this job may only call its declared, still-accessible services"
            )))?;
        git = None;
        gateway_prefix = format!("/s/{slug}/");
        (slug, path)
    };
    if slug.is_empty()
        || !slug
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
    {
        return Err(AppError::ValidationError("Invalid service slug".into()));
    }
    if !matches!(
        method,
        "GET" | "HEAD" | "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
    ) {
        return Err(AppError::ValidationError(
            "HTTP method is not supported".into(),
        ));
    }
    let stream = futures::stream::unfold((receiver, false), |(mut receiver, ended)| async move {
        if ended {
            return None;
        }
        match tokio::time::timeout(Duration::from_secs(60), receiver.recv()).await {
            Ok(Some(Ok(bytes))) if bytes.is_empty() => None,
            Ok(Some(value)) => {
                let ended = value.is_err();
                Some((value, (receiver, ended)))
            }
            Ok(None) | Err(_) => Some((
                Err(std::io::Error::other(
                    "machine disconnected or idle before upload completion",
                )),
                (receiver, true),
            )),
        }
    });
    // A process may not override the server-bound credential selection through
    // the ordinary proxy's routing query parameter.
    let (resource, query) = path.split_once('?').unwrap_or((path, ""));
    let query = {
        let mut query_builder = url::form_urlencoded::Serializer::new(String::new());
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            if key != "_nyxid_via" {
                query_builder.append_pair(&key, &value);
            }
        }
        if selected.user_service {
            query_builder.append_pair("_nyxid_via", &selected.id);
        }
        query_builder.finish()
    };
    let suffix = if query.is_empty() {
        String::new()
    } else {
        format!("?{query}")
    };
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("{gateway_prefix}{resource}{suffix}"));
    if let Some(headers) = p["headers"].as_array() {
        if headers.len() > 64 {
            return Err(AppError::ValidationError("Too many gateway headers".into()));
        }
        for pair in headers {
            if let (Some(key), Some(value)) = (pair[0].as_str(), pair[1].as_str()) {
                let lower = key.to_ascii_lowercase();
                if lower.starts_with("x-nyxid-")
                    || lower.starts_with("x-forwarded-")
                    || lower.starts_with("proxy-")
                    || lower == "forwarded"
                {
                    continue;
                }
                if matches!(
                    key.to_ascii_lowercase().as_str(),
                    "authorization"
                        | "x-api-key"
                        | "host"
                        | "cookie"
                        | "connection"
                        | "transfer-encoding"
                        | "proxy-authorization"
                        | "upgrade"
                ) {
                    continue;
                }
                if key.len() + value.len() > 8192 {
                    return Err(AppError::ValidationError("Gateway header too long".into()));
                }
                builder = builder.header(key, value);
            }
        }
    }
    let signed_for_approval =
        (auth.execution_permission.is_some() && controls.is_some() && git.is_none())
            .then(|| request.clone());
    let mut request = builder
        .body(Body::from_stream(stream))
        .map_err(|_| AppError::ValidationError("Invalid gateway HTTP request".into()))?;
    request
        .extensions_mut()
        .insert(BillingRoutePolicy::Metered(BillingIngress::Proxy));
    request
        .extensions_mut()
        .insert(crate::services::machine_gateway_service::Ingress {
            declared_id: selected.id.clone(),
            git: git.clone(),
            job: Some((&job).into()),
        });
    let (grant_id, principal_kind) = match &job.binding {
        Some(crate::models::machine_job::MachineJobBinding::External {
            grant_id,
            principal,
            ..
        }) => (
            Some(grant_id.clone()),
            match principal {
                crate::models::machine_external_grant::ExternalPrincipalRef::OAuth { .. } => {
                    "oauth"
                }
                crate::models::machine_external_grant::ExternalPrincipalRef::ApiKey { .. } => {
                    "api_key"
                }
            },
        ),
        _ => (None, "assistant"),
    };
    request.extensions_mut().insert(
        crate::services::machine_gateway_service::MachineUsageAttribution {
            node_id: job.node_id.clone(),
            job_id: job.id.clone(),
            runtime_id: job.runtime_id.clone(),
            runtime_generation: job.runtime_generation,
            grant_id,
            principal_kind,
        },
    );
    if git.is_none()
        && let Some(signed_for_approval) = signed_for_approval.as_ref()
        && let Some(controls) = controls.as_ref()
        && let Some(authority) = binding
            .as_ref()
            .and_then(|b| b.get_document("machine_authority").ok())
    {
        let deadline = chrono::DateTime::from_timestamp_millis(controls.waiter_until_ms)
            .ok_or_else(|| AppError::ValidationError("Invalid Machine approval deadline".into()))?
            .min(admitted_at + chrono::Duration::seconds(120));
        let token = if let Ok(uuid) = uuid::Uuid::parse_str(&signed_for_approval.request_id) {
            session
                .calls
                .lock()
                .await
                .get(&uuid)
                .map(|c| c.cancel.clone())
                .unwrap_or_else(|| session.closed.child_token())
        } else {
            session.closed.child_token()
        };
        crate::services::execution_permission_dispatch::machine::bind(
            &state.db,
            &auth,
            &job,
            authority,
            &selected.id,
            signed_for_approval,
            controls,
            request.headers(),
            deadline,
            token,
        )
        .await?;
    }
    let path_only = path.split('?').next().unwrap_or_default();
    let response = super::proxy::proxy_request_by_slug_inner(
        state,
        &auth,
        slug,
        path_only,
        request,
        &mut String::new(),
    )
    .await?;
    crate::services::execution_permission_dispatch::machine::delivery(state, &auth, response).await
}

pub(crate) async fn job_auth(state: &AppState, job: &MachineJob) -> AppResult<AuthUser> {
    Box::pin(crate::services::machine_gateway_service::job_auth(
        &state.db, job,
    ))
    .await
}

async fn finish_request(
    db: &mongodb::Database,
    node_id: &str,
    request: &nyxid_machine::Request,
) -> AppResult<()> {
    let p = &request.parameters;
    let job=db.collection::<MachineJob>(JOBS).find_one(doc!{"_id":p["job_id"].as_str().unwrap_or_default(),"node_id":node_id,"runtime_id":p["runtime_id"].as_str().unwrap_or_default()}).await?.ok_or(AppError::MachineJobNotFound)?;
    if let Some(crate::models::machine_job::MachineJobBinding::External {
        grant_id,
        grant_revision,
        assignment_revision,
        lease_id,
        ..
    }) = &job.binding
    {
        let stored = db
            .collection::<mongodb::bson::Document>(JOBS)
            .find_one(doc! {"_id":&job.id})
            .await?
            .ok_or(AppError::MachineJobNotFound)?;
        let authority = stored
            .get_document("external_authority")
            .map_err(|_| AppError::MachineAuthorityStale)?;
        if p["authority_binding"]
            != json!({"kind":"external","context_id":authority.get_str("context_id").unwrap_or_default(),"grant_id":grant_id,"grant_revision":grant_revision,"assignment_revision":assignment_revision,"lease_id":lease_id})
        {
            return Err(AppError::MachineAuthorityStale);
        }
    } else if job.conversation_id.is_empty()
        || p["conversation_id"].as_str() != Some(&job.conversation_id)
    {
        return Err(AppError::MachineAuthorityStale);
    }
    crate::services::machine_external_service::finish_observed(
        db,
        &job.id,
        node_id,
        &job.runtime_id,
        p,
    )
    .await
}

async fn verify(
    state: AppState,
    session: &Session,
    node_id: &str,
    request: &nyxid_machine::Request,
) -> AppResult<()> {
    let secret =
        node_service::get_node_signing_secret(&state.db, &state.encryption_keys, node_id).await?;
    session
        .replay
        .lock()
        .await
        .verify(request, node_id, &secret, chrono::Utc::now().timestamp())
        .map_err(|_| AppError::Forbidden("Machine service signature refused".into()))
}

#[cfg(test)]
#[path = "machine_service_policy_tests.rs"]
mod service_policy_tests;

#[cfg(test)]
#[path = "machine_execution_proposal_tests.rs"]
mod execution_proposal_tests;

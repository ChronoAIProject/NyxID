//! Background assistant calls use the same MCP authentication, authorization,
//! proxy resolution, metering and concurrency admission as foreground calls.
use super::*;
use crate::models::async_service_operation::AsyncServiceOperation;
use crate::services::async_service_operation::{self as watches, ControlStep};
use crate::services::job_health::mongo::DbJob;

pub(super) async fn call(
    state: &AppState,
    watch: &AsyncServiceOperation,
    name: &str,
) -> crate::errors::AppResult<mcp_service::ToolResponse> {
    use crate::errors::AppError;
    let denied = || AppError::Forbidden("Async operation authority lost".into());
    if !watches::owns_lease(&state.db, watch).await? {
        return Err(AppError::Conflict("Async operation claim changed".into()));
    }
    let credential = crate::services::assistant_agent_credential_service::load_for_conversation(
        &state.db,
        &state.encryption_keys,
        &watch.user_id,
        &watch.conversation_id,
    )
    .await?
    .ok_or_else(denied)?;
    if credential.api_key_id != watch.api_key_id {
        return Err(denied());
    }
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-api-key",
        credential.raw_key.as_str().parse().map_err(|_| denied())?,
    );
    let mut auth = if watch.workspace_run_id.is_some()
        || watch.shared_execution.is_some()
        || watch.execution_task.is_some()
    {
        let key =
            crate::services::key_service::get_api_key(&state.db, &watch.user_id, &watch.api_key_id)
                .await?;
        let auth = crate::mw::auth::api_key_auth_user_for_watch(&state.db, &key, watch).await?;
        McpAuthContext::from_watch_auth(auth)
    } else {
        authenticate_mcp(state, &headers, false)
            .await
            .map_err(|_| denied())?
    };
    if let Some(work) = auth
        .chat
        .as_ref()
        .and_then(|c| c.org_agent_access.as_ref())
        .and_then(|a| a.workspace())
        && !work
            .payer
            .bound(&watch.conversation_id, &watch.turn_id, &watch.api_key_id)
    {
        return Err(denied());
    }
    // Old watches never borrow a newer foreground turn's enrollment or task.
    if watch.execution_task.is_none() {
        auth.execution_permission = None;
        if let Some(chat) = auth.chat.as_mut() {
            chat.execution_permission = None;
        }
    }
    let permission_admission = if auth.execution_permission.is_some() {
        let mut user = super::permission_dispatch_auth(&auth)?;
        let admitted = crate::services::execution_permission_dispatch::proposals::v2::watch::admit(
            state, &mut user, watch, name,
        )
        .await?;
        auth.execution_permission = user.execution_permission;
        auth.chat = user.assistant_chat.map(|c| (*c).clone());
        if let crate::services::execution_permission_dispatch::proposals::v2::watch::Admission::Result(result)=admitted{return Ok(result);}
        admitted
    } else {
        crate::services::execution_permission_dispatch::proposals::v2::watch::Admission::Fresh
    };
    // This watch was admitted only for an owner turn. A later guest message
    // on the same thread neither owns nor changes this background request.
    if let Some(chat) = auth.chat.as_mut() {
        chat.guest = false;
    }
    crate::mw::rate_limit::check_agent_rate_limit_raw(
        &state.per_agent_limiter,
        auth.api_key_id.as_deref(),
        auth.rate_limit_per_second,
        auth.rate_limit_burst,
    )
    .await?;
    let chat = auth.chat.as_ref().ok_or_else(denied)?;
    if chat.conversation_id != watch.conversation_id || chat.agent_id != watch.agent_id {
        return Err(denied());
    }
    if let Some(request_id) = &watch.delivery.voice_request_id
        && Some(name) != watch.contract.cancel_operation.as_deref()
        && state
            .db
            .collection::<bson::Document>(crate::models::assistant_voice::REQUESTS)
            .find_one(doc! {"_id":request_id,"user_id":&watch.user_id,"state":{"$ne":"cancelled"}})
            .await?
            .is_none()
    {
        return Err(denied());
    }
    let outcome = async {
        let catalog = mcp_service::load_operation_catalog(
            &state.db,
            state.node_ws_manager.as_ref(),
            &auth.user_id,
            mcp_node_scope(&auth),
            mcp_service_scope(&auth),
        )
        .await?;
        let service = catalog
            .services
            .iter()
            .find(|s| s.service_id == watch.service_id)
            .ok_or_else(denied)?;
        ensure_service_in_scope(&auth, service, None).map_err(|_| denied())?;
        let submit = service
            .endpoints
            .iter()
            .find(|e| e.endpoint_id == watch.submit_endpoint_id)
            .ok_or_else(denied)?;
        if submit.async_operation.as_ref() != Some(&watch.contract) {
            return Err(denied());
        }
        watches::validate_endpoints(&watch.contract, service, submit).map_err(|_| denied())?;
        if crate::services::generated_artifacts::admitted(watch) {
            let trusted = crate::services::generated_artifacts::trusted_sandbox_catalog(
                &state.db, service, submit,
            )
            .await?;
            if trusted.is_none() || trusted != watch.artifact_catalog_service_id {
                return Err(AppError::Conflict("artifact_source_changed".into()));
            }
        }
        let endpoint = service
            .endpoints
            .iter()
            .find(|e| e.name == name)
            .ok_or_else(denied)?;
        if endpoint.target_id != submit.target_id
            || (name != watch.contract.cancel_operation.as_deref().unwrap_or("")
                && endpoint.method != "GET")
            || (Some(name) == watch.contract.cancel_operation.as_deref()
                && endpoint.method != "POST")
        {
            return Err(denied());
        }
        let id = crate::services::cma_operation::poll_id(watch).ok_or_else(denied)?;
        let args = serde_json::json!({watch.contract.id_parameter.clone():id});
        let prepared = mcp_service::prepare_proxy_tool_call(service, endpoint, &args)?
            .with_async_continuation(
                crate::services::assistant_service_execution::AsyncContinuation::new(
                    watch,
                    endpoint,
                    state.node_ws_manager.clone(),
                )?,
            );
        prepared.authorize_agent_operations(&auth.assistant_operation_scopes, service, endpoint)?;
        if auth.execution_permission.is_some() {
            let user = super::permission_dispatch_auth(&auth)?;
            prepared
                .admit_execution_permission(state, &user, service, endpoint)
                .await?;
        }
        authorize_mcp_tool_operation(
            state,
            &auth,
            service,
            &prepared.operation_descriptor(),
            None,
            None,
        )
        .await
        .map_err(|_| denied())?;
        // There is deliberately no synthetic live chat turn: this durable watch is
        // permission to poll only these exact operations, not arbitrary execution.
        let permit =
            crate::services::billing::route_inventory::enforce_billing_egress_classification(
                Some(
                    crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                        crate::services::billing::route_inventory::BillingIngress::Mcp,
                    ),
                ),
                crate::services::billing::route_inventory::BillingIngress::Mcp,
            )?;
        let mut exec = mcp_exec_context(&auth);
        exec.attachment_owner_key = false;
        let cma_response = crate::services::cma_operation::watch_result::applies(watch, endpoint);
        exec.response_body_limit = Some(
            if crate::services::generated_artifacts::admitted(watch)
                && name == watch.contract.result_operation
            {
                if !crate::services::generated_artifacts::sandbox_contract(service, submit) {
                    return Err(denied());
                }
                exec.strict_response_utf8 = true;
                crate::services::generated_artifacts::sandbox::RESPONSE_BYTES
            } else if cma_response {
                crate::services::cma_operation::watch_result::RESPONSE_BYTES
            } else {
                watches::RESULT_BYTES
            },
        );
        let mut response = mcp_service::execute_tool_response(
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
            &exec,
            permit,
        )
        .await?;
        if cma_response && (200..300).contains(&response.status) && response.media.is_none() {
            let cma = watch.cma.as_ref().ok_or_else(denied)?;
            response.text = crate::services::cma_operation::watch_result::project(
                &response.text,
                watch.operation_id.as_deref().ok_or_else(denied)?,
                cma.agent_id.as_deref().ok_or_else(denied)?,
            )?;
        }
        Ok(response)
    }
    .await;
    crate::services::execution_permission_dispatch::proposals::v2::watch::complete(
        state,
        watch,
        permission_admission,
        outcome,
    )
    .await
}

// The contract does not promise that a successful cancel response means stopped.
// Only a bounded, declared read of a terminal state can confirm settlement.
fn terminal_contract_status(
    contract: &crate::models::async_service_operation::AsyncOperationContract,
    text: &str,
) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return false;
    };
    let Some(phase) = value
        .pointer(&contract.status_field)
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    contract
        .success_states
        .iter()
        .chain(&contract.failure_states)
        .any(|state| state == phase)
}

async fn tracked_cancel_outcome<F, Fut, V, Verified>(
    operation_id: Option<&str>,
    cancel_operation: Option<&str>,
    timeout: Duration,
    step: ControlStep,
    dispatch: F,
    verify: V,
) -> Result<(bool, &'static str), ControlStep>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = crate::errors::AppResult<u16>>,
    V: FnOnce() -> Verified,
    Verified: std::future::Future<Output = crate::errors::AppResult<bool>>,
{
    if operation_id.is_none() {
        return Ok((false, "cancellation_operation_id_missing"));
    }
    if cancel_operation.is_none() {
        return Ok((false, "cancellation_unsupported"));
    }
    let outcome = tokio::time::timeout(timeout, async {
        if step == ControlStep::Cancel {
            let status = dispatch().await.map_err(|e| (e, ControlStep::Cancel))?;
            if !(200..300).contains(&status) {
                return Ok(false);
            }
        }
        verify().await.map_err(|e| (e, ControlStep::Verify))
    })
    .await;
    match outcome {
        Ok(Err((crate::errors::AppError::BillingProviderUnavailable(_), step))) => Err(step),
        Ok(Ok(true)) => Ok((true, "cancelled")),
        _ => Ok((false, "cancellation_unknown")),
    }
}

// This worker has no chat credential. It can only stop the submitted
// operation and verify its status on the same organization's connection.
async fn workspace_control(
    state: &AppState,
    w: &AsyncServiceOperation,
    cancel: bool,
    funding_deadline: tokio::time::Instant,
) -> crate::errors::AppResult<mcp_service::ToolResponse> {
    use crate::services::{
        assistant_service_execution as execution, billing::route_inventory::*, proxy_service,
    };
    let denied = || crate::errors::AppError::Forbidden("Operation control unavailable".into());
    let owner = &w.user_id;
    let id = w
        .operation_id
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(denied)?;
    let mut auth = McpAuthContext::user(owner.clone(), AuthMethod::ApiKey);
    auth.allow_all_services = false;
    auth.allowed_service_ids = vec![w.service_id.clone()];
    auth.allow_all_nodes = false;
    auth.is_api_key = true;
    let catalog = mcp_service::load_operation_catalog(
        &state.db,
        state.node_ws_manager.as_ref(),
        owner,
        mcp_node_scope(&auth),
        mcp_service_scope(&auth),
    )
    .await?;
    let service = catalog
        .services
        .iter()
        .find(|s| s.service_id == w.service_id)
        .ok_or_else(denied)?;
    let mcp_service::McpToolSource::UserManaged {
        user_service_id,
        catalog_service_id,
        effective_owner_id,
        ..
    } = &service.source
    else {
        return Err(denied());
    };
    if effective_owner_id != owner || user_service_id != &w.service_id {
        return Err(denied());
    }
    let submit = service
        .endpoints
        .iter()
        .find(|e| e.endpoint_id == w.submit_endpoint_id)
        .ok_or_else(denied)?;
    let contract = execution::async_contract_binding(service, submit)?;
    if submit.async_operation.as_ref() != Some(&w.contract)
        || w.contract_binding.as_ref() != Some(&contract)
    {
        return Err(denied());
    }
    let name = if cancel {
        w.contract.cancel_operation.as_ref().ok_or_else(denied)?
    } else {
        &w.contract.status_operation
    };
    let endpoint = service
        .endpoints
        .iter()
        .find(|e| e.name == *name)
        .ok_or_else(denied)?;
    if endpoint.async_operation.is_some()
        || endpoint.endpoint_id == submit.endpoint_id
        || endpoint.path == submit.path
    {
        return Err(denied());
    }
    let prepared = mcp_service::prepare_proxy_tool_call(
        service,
        endpoint,
        &serde_json::json!({w.contract.id_parameter.clone():id}),
    )?;
    let mut route = proxy_service::resolve_proxy_target_by_user_service_id(
        &state.db,
        &state.encryption_keys,
        owner,
        user_service_id,
        Some(&service.service_slug),
        catalog_service_id.as_deref(),
        proxy_service::ProxyExecutionContext::new(
            Some(&state.connection_expiry_notifier),
            crate::mw::rate_limit::PlatformUserRateLimitPolicy::new(
                state.config.platform_service_rate_limit_per_second,
                state.config.platform_service_rate_limit_burst,
            ),
        ),
    )
    .await?
    .ok_or_else(denied)?;
    prepared.resolve_destination(&mut route.target)?;
    let binding = execution::workspace_control(owner, &route, &route.target)?;
    let control = watches::WorkspaceCleanup::check(
        &state.db,
        w,
        &binding,
        &contract,
        cancel,
        funding_deadline,
    )
    .await?;
    let mut builder =
        mcp_service::McpBillingRouteContextBuilder::from_user_service_resolution(owner, &route);
    builder.cleanup = Some(control);
    let permit = enforce_billing_egress_classification(
        Some(BillingRoutePolicy::Metered(BillingIngress::Mcp)),
        BillingIngress::Mcp,
    )?;
    let mut exec = mcp_exec_context(&auth);
    exec.response_body_limit = Some(watches::RESULT_BYTES);
    mcp_service::execute_tool_resolved(
        &state.http_client,
        &state.db,
        &state.encryption_keys,
        &state.node_ws_manager,
        &state.billing,
        owner,
        owner,
        service,
        endpoint,
        prepared,
        &state.jwt_keys,
        &state.config,
        &state.connection_expiry_notifier,
        &state.token_exchange_cache,
        &state.cloud_response_cache,
        &exec,
        permit,
        route.target,
        None,
        route.has_server_credential,
        builder,
        route.catalog_service_slug.as_deref(),
        None,
    )
    .await?
    .into_response()
}

async fn step(state: &AppState, w: &AsyncServiceOperation) -> crate::errors::AppResult<()> {
    if watches::meta_lineage::retire_unavailable(&state.db, w).await? {
        return Ok(());
    }
    if w.state == "queued" {
        return watches::defer(&state.db, w).await;
    }
    if w.state == "ready" {
        if watches::enqueue(&state.db, w).await? {
            crate::handlers::assistant_team::wake(state, &w.user_id, &w.conversation_id).await;
        } else {
            watches::defer(&state.db, w).await?;
        }
        return Ok(());
    }
    if w.state == "cancelling" {
        if crate::services::cma_operation::poll_id(w).is_none()
            && chrono::Utc::now() < w.created_at + chrono::Duration::minutes(2)
        {
            return watches::defer(&state.db, w).await;
        }
        let workspace = state
            .db
            .collection::<bson::Document>(crate::models::async_service_operation::COLLECTION_NAME)
            .find_one(doc! {"_id":&w.id,"workspace_owner":&w.user_id})
            .projection(doc! {"workspace_control_retry":1,"workspace_control_attempt":1})
            .await?;
        let retry = workspace
            .as_ref()
            .and_then(|d| d.get_str("workspace_control_retry").ok());
        let attempt = workspace
            .as_ref()
            .and_then(|d| d.get_i64("workspace_control_attempt").ok())
            .unwrap_or(0);
        let workspace = workspace.is_some();
        if w.delivery.invocation_id.is_some() || workspace {
            let step = if retry == Some("verify") {
                ControlStep::Verify
            } else {
                ControlStep::Cancel
            };
            let admitted = if retry.is_some() {
                step.resume(&state.db, w).await?
            } else {
                watches::begin_tracked_cancellation(&state.db, w).await?
            };
            if !admitted {
                return watches::finish_tracked_cancellation(
                    &state.db,
                    w,
                    false,
                    "cancellation_unknown",
                )
                .await;
            }
            // Both steps share one timeout. Leave time to distinguish an
            // unanswered billing check from an uncertain remote call.
            let budget = Duration::from_secs(5);
            let funding_deadline = tokio::time::Instant::now() + budget - Duration::from_secs(1);
            let outcome = tracked_cancel_outcome(
                w.operation_id.as_deref(),
                w.contract.cancel_operation.as_deref(),
                budget,
                step,
                || async {
                    let name = w
                        .contract
                        .cancel_operation
                        .as_deref()
                        .expect("validated operation");
                    Ok(if workspace {
                        workspace_control(state, w, true, funding_deadline).await?
                    } else {
                        call(state, w, name).await?
                    }
                    .status)
                },
                || async {
                    let status = if workspace {
                        workspace_control(state, w, false, funding_deadline).await?
                    } else {
                        call(state, w, &w.contract.status_operation).await?
                    };
                    Ok((200..300).contains(&status.status)
                        && status.text.len() <= watches::RESULT_BYTES
                        && terminal_contract_status(&w.contract, &status.text))
                },
            )
            .await;
            let (confirmed, reason) = match outcome {
                Ok(result) => result,
                Err(step) if workspace && step.retry(&state.db, w, attempt).await? => return Ok(()),
                Err(_) => (false, "cancellation_unknown"),
            };
            return watches::finish_tracked_cancellation(&state.db, w, confirmed, reason).await;
        }
        if let Some(name) = w.contract.cancel_operation.as_deref()
            && w.operation_id.is_some()
            && let Ok(Err(error @ crate::errors::AppError::ApprovalRequired { .. })) =
                tokio::time::timeout(Duration::from_secs(5), call(state, w, name)).await
        {
            return Err(error);
        }
        return watches::cancelled(&state.db, w, &state.config.frontend_url).await;
    }
    if chrono::Utc::now() >= w.deadline {
        return watches::ready(&state.db, w, None, "timeout", None).await;
    }
    if w.state == "submitting" {
        if watches::submission_in_progress(&state.db, w).await? {
            // The first poll can precede the end of a streaming submit. Keep
            // its receipt writable; defer's lease/state fence preserves a
            // concurrent submitted() or Stop transition.
            return watches::defer(&state.db, w).await;
        }
        return watches::ready(&state.db, w, None, "submission_uncertain", None).await;
    }
    let read = Box::pin(poll(state, w));
    if w.workspace_run_id.is_some() {
        return Box::pin(
            crate::services::guild::worker::service_jobs::with_poll_access(state, w, read),
        )
        .await;
    }
    read.await
}

async fn poll(state: &AppState, w: &AsyncServiceOperation) -> crate::errors::AppResult<()> {
    if w.execution_task.is_some()
        && state
            .db
            .collection::<bson::Document>("assistant_async_operations")
            .find_one(doc! {"_id":&w.id,"execution_pending.operation":&w.contract.result_operation})
            .await?
            .is_some()
    {
        let result = call(state, w, &w.contract.result_operation).await?;
        return watches::ready(
            &state.db,
            w,
            Some(&state.encryption_keys),
            "completed",
            Some(&result.text),
        )
        .await;
    }
    let status = call(state, w, &w.contract.status_operation).await?;
    if status.status == 410 && crate::services::generated_artifacts::admitted(w) {
        return watches::ready(&state.db, w, None, "result_expired", None).await;
    }
    if matches!(status.status, 401 | 403 | 404 | 410) {
        return watches::ready(&state.db, w, None, "authority_lost", None).await;
    }
    if !(200..300).contains(&status.status) {
        return watches::defer(&state.db, w).await;
    }
    if status.text.len() > watches::RESULT_BYTES {
        return watches::ready(&state.db, w, None, "result_too_large", None).await;
    }
    let parsed: serde_json::Value = match serde_json::from_str(&status.text) {
        Ok(value) => value,
        Err(_) if crate::services::generated_artifacts::admitted(w) => {
            // Generated-artifact status is a bounded, server-owned lifecycle
            // contract. A successful response that is not JSON cannot become
            // a retrying defer: settle it terminally before any result fetch.
            return watches::ready(&state.db, w, None, "artifact_invalid", None).await;
        }
        Err(_) => {
            // Preserve ordinary async operation behavior and error contract.
            return Err(crate::errors::AppError::ValidationError(
                "Invalid async operation status".into(),
            ));
        }
    };
    // The result is a separate proxy call and must acquire its own slot.
    drop(status);
    let phase = parsed
        .pointer(&w.contract.status_field)
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let observation = crate::services::cma_operation::record_observation(state, w, &parsed).await?;
    if observation.wake_enqueued {
        crate::handlers::assistant_team::wake(state, &w.user_id, &w.conversation_id).await;
    }
    if let Some(task) = observation.first_task {
        return watches::ready(
            &state.db,
            w,
            Some(&state.encryption_keys),
            task.reason,
            task.answer.as_ref().map(|text| text.as_str()),
        )
        .await;
    }
    if crate::services::cma_operation::response_cancelled(
        w.cma.as_ref(),
        w.operation_id.as_deref(),
        &parsed,
    ) {
        return watches::ready(
            &state.db,
            w,
            Some(&state.encryption_keys),
            "operation_cancelled",
            Some(&parsed.to_string()),
        )
        .await;
    }
    if w.contract.failure_states.iter().any(|s| s == phase) {
        if crate::services::generated_artifacts::admitted(w) {
            return watches::ready(&state.db, w, None, "operation_failed", None).await;
        }
        // Error payloads are equally untrusted; retain only bounded encrypted data.
        let detail = w
            .contract
            .error_field
            .as_ref()
            .and_then(|f| parsed.pointer(f))
            .map(serde_json::Value::to_string);
        return watches::ready(
            &state.db,
            w,
            Some(&state.encryption_keys),
            "operation_failed",
            detail.as_deref(),
        )
        .await;
    }
    if observation.awaiting_activity || !w.contract.success_states.iter().any(|s| s == phase) {
        return watches::defer(&state.db, w).await;
    }
    if crate::services::generated_artifacts::admitted(w) {
        return crate::services::generated_artifacts::acquisition::acquire(
            &state.db,
            &state.encryption_keys,
            w,
            &parsed,
            |name| async move { call(state, w, &name).await },
        )
        .await;
    }
    let result = call(state, w, &w.contract.result_operation).await?;
    if !(200..300).contains(&result.status) {
        return watches::ready(&state.db, w, None, "result_unavailable", None).await;
    }
    if result.text.len() > watches::RESULT_BYTES || result.media.is_some() {
        return watches::ready(&state.db, w, None, "result_too_large", None).await;
    }
    watches::ready(
        &state.db,
        w,
        Some(&state.encryption_keys),
        "completed",
        Some(&result.text),
    )
    .await
}

pub(crate) async fn sweep(state: &AppState) -> crate::errors::AppResult<()> {
    watches::expire_results(&state.db).await?;
    // Claim just before dispatch: never queue leased jobs behind slow I/O.
    let results = futures::future::join_all((0..4).map(|_| Box::pin(sweep_worker(state)))).await;
    for result in results {
        result?;
    }
    Ok(())
}

async fn sweep_worker(state: &AppState) -> crate::errors::AppResult<()> {
    use crate::errors::AppError;
    for _ in 0..8 {
        let Some(_work) = state.shutdown.background() else {
            break;
        };
        let Some(w) = watches::claim(&state.db).await? else {
            break;
        };
        let release = watches::retain_shutdown_release(&state.db, &w, &state.shutdown);
        match tokio::time::timeout(Duration::from_secs(45), Box::pin(step(state, &w))).await {
            Ok(Ok(())) => {}
            Ok(Err(AppError::Conflict(reason)))
                if crate::services::generated_artifacts::admitted(&w)
                    && reason == "artifact_source_changed" =>
            {
                watches::ready(&state.db, &w, None, "artifact_source_changed", None).await?;
            }
            Ok(Err(
                AppError::Forbidden(_)
                | AppError::Unauthorized(_)
                | AppError::ApiKeyScopeForbidden(_)
                | AppError::NotFound(_),
            )) => {
                watches::ready(&state.db, &w, None, "authority_lost", None).await?;
            }
            _ => watches::defer(&state.db, &w).await?,
        }
        release.completed();
    }
    Ok(())
}

pub(crate) async fn cancel_conversation(
    state: &AppState,
    user: &str,
    id: &str,
) -> crate::errors::AppResult<()> {
    watches::cancel(&state.db, user, id).await?;
    drain_cancellations(state, user, id).await
}

pub(crate) async fn drain_cancellations(
    state: &AppState,
    user: &str,
    id: &str,
) -> crate::errors::AppResult<()> {
    // Immediate best-effort cancellation; leases fence the background retry.
    // A submit still in flight is left for the sweep once its ID arrives.
    let mut claimed = Vec::new();
    for _ in 0..watches::MAX_CONVERSATION {
        let Some(w) = watches::claim_cancel(&state.db, user, id).await? else {
            break;
        };
        claimed.push(w);
    }
    for result in futures::future::join_all(claimed.iter().map(|w| Box::pin(step(state, w)))).await
    {
        result?;
    }
    Ok(())
}

pub(crate) fn spawn_sweep(state: AppState) {
    let shutdown = state.shutdown.clone();
    shutdown.spawn_recurring(DbJob::McpSessions, async move {
        let mut interval = tokio::time::interval(Duration::from_secs(15));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let Some(_work) = state.shutdown.tick(&mut interval).await else {
                break;
            };
            if let Err(error) = Box::pin(sweep(&state)).await {
                tracing::debug!(code = error.error_code(), "Async service sweep deferred");
            }
        }
    });
}

#[cfg(test)]
mod invocation_cancellation_tests {
    use super::*;
    #[tokio::test]
    async fn invocation_async_cancel_outcomes_do_not_claim_accepted_or_failed_requests_stopped() {
        let budget = Duration::from_millis(10);
        for (operation, endpoint, reason) in [
            (None, Some("cancel"), "cancellation_operation_id_missing"),
            (Some("id"), None, "cancellation_unsupported"),
        ] {
            let result = tracked_cancel_outcome(
                operation,
                endpoint,
                budget,
                ControlStep::Cancel,
                || async { panic!("must not dispatch") },
                || async { panic!("must not verify") },
            )
            .await
            .unwrap();
            assert_eq!(result, (false, reason));
        }
        for (status, confirmed) in [
            (200, true),
            (204, true),
            (202, true),
            (400, false),
            (503, false),
        ] {
            assert_eq!(
                tracked_cancel_outcome(
                    Some("id"),
                    Some("cancel"),
                    budget,
                    ControlStep::Cancel,
                    || async { Ok(status) },
                    || async { Ok(true) }
                )
                .await
                .unwrap()
                .0,
                confirmed
            );
        }
        for status in [200, 202, 204] {
            assert!(
                !tracked_cancel_outcome(
                    Some("id"),
                    Some("cancel"),
                    budget,
                    ControlStep::Cancel,
                    || async { Ok(status) },
                    || async { Ok(false) }
                )
                .await
                .unwrap()
                .0
            );
        }
        assert!(
            !tracked_cancel_outcome(
                Some("id"),
                Some("cancel"),
                budget,
                ControlStep::Cancel,
                std::future::pending,
                || async { Ok(true) }
            )
            .await
            .unwrap()
            .0
        );
    }
}

#[cfg(test)]
mod invocation_cancel_http_tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };

    #[tokio::test]
    async fn invocation_async_cancel_requires_terminal_declared_status_after_http_acceptance() {
        let contract = serde_json::from_value(serde_json::json!({
            "status_operation":"status","result_operation":"result","cancel_operation":"cancel",
            "id_field":"/id","id_parameter":"id","status_field":"/status",
            "success_states":["done"],"failure_states":["failed","cancelled"],"error_field":null
        }))
        .unwrap();
        for (code, phase, expected) in [
            (200, "running", false),
            (200, "cancelling", false),
            (202, "running", false),
            (202, "cancelled", true),
            (204, "done", true),
            (200, "failed", true),
            (503, "done", false),
        ] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/cancel"))
                .respond_with(ResponseTemplate::new(code))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/status"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"status":phase})),
                )
                .expect(if code < 300 { 1 } else { 0 })
                .mount(&server)
                .await;
            let client = reqwest::Client::new();
            let cancel = format!("{}/cancel", server.uri());
            let status = format!("{}/status", server.uri());
            let outcome = tracked_cancel_outcome(
                Some("fixture"),
                Some("cancel"),
                Duration::from_secs(2),
                ControlStep::Cancel,
                || async {
                    let response = client.post(&cancel).send().await.map_err(|_| {
                        crate::errors::AppError::Internal("Loopback cancel failed".into())
                    })?;
                    Ok(response.status().as_u16())
                },
                || async {
                    let response = client.get(&status).send().await.map_err(|_| {
                        crate::errors::AppError::Internal("Loopback status failed".into())
                    })?;
                    let text = response.text().await.map_err(|_| {
                        crate::errors::AppError::Internal("Loopback status failed".into())
                    })?;
                    Ok(terminal_contract_status(&contract, &text))
                },
            )
            .await
            .unwrap();
            assert_eq!(outcome.0, expected);
            server.verify().await;
        }
    }
}

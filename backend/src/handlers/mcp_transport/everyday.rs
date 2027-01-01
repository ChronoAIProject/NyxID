//! Native account dispatch, preserving the caller's MCP authority and egress permit.
use super::{
    McpAuthContext, authorize_mcp_tool_operation, chat_service_gate, ensure_service_in_scope,
    mcp_exec_context, mcp_node_scope, mcp_service_scope, permission_dispatch_auth,
};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    mw::auth::AuthUser,
    services::{
        assistant_account_tools::ToolResult,
        assistant_acknowledgement_service as acks,
        assistant_everyday::{self as tools, checks},
        audit_service,
        billing::route_inventory::BillingEgressPermit,
        mcp_service::{
            self as mcp, McpToolExecutionOutcome as Outcome, McpToolService, McpToolSource,
        },
        platform_key_service as platform, unified_key_service as keys,
        user_service_service::CredentialSource,
    },
};
use serde_json::{Value, json};

pub(super) async fn execute(
    state: &AppState,
    auth: &McpAuthContext,
    user: &AuthUser,
    tool: &str,
    args: &Value,
    class: acks::OwnerActionClass,
    permit: BillingEgressPermit,
) -> AppResult<ToolResult> {
    let chat = auth
        .chat
        .as_ref()
        .filter(|c| c.user_id == auth.user_id && auth.api_key_id.as_deref() == Some(&c.api_key_id))
        .ok_or_else(|| AppError::Forbidden("Personal chat required".into()))?;
    tools::require(&state.db, chat).await?;
    let name = tool.trim_start_matches("nyxid__");
    tools::validate(name, args)?;
    let result = async {
        let gate =
            acks::confirmation_needed(&state.db, chat, acks::ActionFacts::of(class), false).await?;
        let value = match name {
            "check_my_services" => Box::pin(check_services(state, auth, args, permit)).await?,
            "read_my_account" if args["what"] == "spending" => {
                Box::pin(super::super::billing::account_spending(state, user, args)).await?
            }
            "read_my_account" => Box::pin(tools::read(&state.db, &chat.user_id, args)).await?,
            _ => {
                let action = Box::pin(tools::prepare(&state.db, &chat.user_id, name, args)).await?;
                let summary = action.summary();
                if let Some(need) = gate.ask()
                    && let Some(refusal) =
                        acks::confirm_action(&state.db, chat, tool, args, &need, &summary).await?
                {
                    return Ok(ToolResult {
                        value: refusal,
                        is_error: true,
                        permission_request: None,
                    });
                }
                tools::require(&state.db, chat).await?;
                let value = Box::pin(action.apply(state, user)).await?;
                if let Some(auto) = gate.auto_allowed() {
                    acks::record_auto_allowed(&state.db, chat, tool, args, &auto, &summary).await;
                }
                value
            }
        };
        if value.to_string().len() > 65536 {
            return Err(AppError::BadRequest("Account view is too large.".into()));
        }
        Ok(ToolResult {
            value,
            is_error: false,
            permission_request: None,
        })
    }
    .await;
    audit_service::log_for_user(
        state.db.clone(),
        user,
        "assistant_account_tool_call",
        Some(
            json!({"tool_name":tool,"outcome":if result.as_ref().is_ok_and(|r|!r.is_error) {"success"} else {"refused"}}),
        ),
    );
    result
}

async fn check_services(
    state: &AppState,
    auth: &McpAuthContext,
    args: &Value,
    permit: BillingEgressPermit,
) -> AppResult<Value> {
    let (grants, providers) = tokio::try_join!(
        platform::OwnerGrants::load_for_listing(&state.db, &auth.user_id),
        platform::load_providers(&state.db)
    )?;
    let list = keys::list_keys_read_only_with_grants(
        &state.db,
        &state.encryption_keys,
        &auth.user_id,
        &grants,
        &providers,
    )
    .await?;
    let mut personal = list
        .iter()
        .filter(|key| matches!(key.credential_source, CredentialSource::Personal))
        .collect::<Vec<_>>();
    personal.sort_by_key(|key| &key.id);
    let more = if let Some(ids) = args["service_ids"].as_array() {
        personal.retain(|key| ids.iter().any(|id| id == &key.id));
        if ids.len() != personal.len() {
            return Err(AppError::NotFound(
                "Choose personal connections from list_my_services.".into(),
            ));
        }
        false
    } else {
        personal.len() > 8
    };
    personal.truncate(8);
    let catalog = tokio::sync::OnceCell::new();
    let jobs = personal.into_iter().map(|key| {
        let shared = &catalog;
        async move {
            let result = checks::bounded(check_one(state, auth, key, shared, permit)).await;
            let name = key.label.chars().take(120).collect::<String>();
            json!({"service_id":key.id, "name":name, "result":result})
        }
    });
    Ok(
        json!({"services":futures::future::join_all(jobs).await,"more":more,"instructions":"Use list_my_services for remaining IDs. Report age for recent responses. Report HTTP reachability only for services such as Slack and Lark that can return errors with HTTP 200. A successful read does not verify every operation."}),
    )
}

async fn check_one(
    state: &AppState,
    auth: &McpAuthContext,
    key: &keys::KeyView,
    catalog: &tokio::sync::OnceCell<AppResult<mcp::McpOperationCatalog>>,
    permit: BillingEgressPermit,
) -> AppResult<Value> {
    if !key.is_active {
        return Ok(checks::skipped("Connection disabled."));
    }
    if key.connection_status.as_deref() == Some("expired") {
        return Ok(checks::status(401));
    }
    if key.credential_missing {
        return Ok(checks::skipped(
            "Credential missing. Reconnect this service.",
        ));
    }
    let mut changed = key
        .updated_at
        .parse::<chrono::DateTime<chrono::Utc>>()
        .map_err(|_| AppError::Internal("Invalid connection time".into()))?;
    if let Some(at) = key
        .last_authorized_at
        .as_deref()
        .and_then(|s| s.parse().ok())
    {
        changed = changed.max(at);
    }
    if let Some(result) = checks::recent(&state.db, &auth.user_id, &key.id, changed).await? {
        return Ok(result);
    }
    let catalog = catalog
        .get_or_init(|| {
            mcp::load_operation_catalog(
                &state.db,
                state.node_ws_manager.as_ref(),
                &auth.user_id,
                mcp_node_scope(auth),
                mcp_service_scope(auth),
            )
        })
        .await;
    let personal = |service: &&McpToolService| {
        matches!(
            &service.source,
            McpToolSource::UserManaged { user_service_id, effective_owner_id, .. }
                if user_service_id == &key.id && effective_owner_id == &auth.user_id
        )
    };
    let Some(service) = catalog
        .as_ref()
        .ok()
        .and_then(|c| c.services.iter().find(personal))
    else {
        return Ok(checks::skipped("Connection unavailable for this chat."));
    };
    let McpToolSource::UserManaged {
        catalog_service_id: Some(id),
        ..
    } = &service.source
    else {
        return Ok(checks::no_read());
    };
    if key.catalog_service_id.as_ref() != Some(id) {
        return Ok(checks::skipped("The connection changed."));
    }
    match checks::select(&state.db, service, id, key.catalog_service_slug.as_deref()).await? {
        checks::Selection::Read(endpoint, args) => {
            Box::pin(probe(state, auth, service, endpoint, &args, permit)).await
        }
        checks::Selection::Charge => Ok(checks::skipped("This read could incur a charge.")),
        checks::Selection::Unavailable => Ok(checks::no_read()),
    }
}

async fn probe(
    state: &AppState,
    caller: &McpAuthContext,
    service: &McpToolService,
    endpoint: &mcp::McpToolEndpoint,
    args: &Value,
    permit: BillingEgressPermit,
) -> AppResult<Value> {
    let mut auth = caller.clone();
    let chat = auth.chat.as_mut().expect("private chat");
    tools::require(&state.db, chat).await?;
    if let Some(context) = &caller.execution_permission {
        auth.execution_permission = Some(context.for_service_check(chat)?);
        chat.execution_permission = auth.execution_permission.clone();
    }
    if ensure_service_in_scope(&auth, service, None).is_err()
        || chat_service_gate(state, &auth, service, None)
            .await
            .is_some()
    {
        return Ok(checks::skipped("Outside the current permission scope."));
    }
    crate::mw::rate_limit::check_agent_rate_limit_raw(
        &state.per_agent_limiter,
        auth.api_key_id.as_deref(),
        auth.rate_limit_per_second,
        auth.rate_limit_burst,
    )
    .await?;
    let mut prepared = mcp::prepare_chat_proxy_tool_call(
        &state.db,
        &state.encryption_keys,
        auth.chat.as_ref(),
        &auth.assistant_operation_scopes,
        service,
        endpoint,
        args,
    )
    .await?;
    if !prepared.effects().reads
        || prepared.carries_method_override()
        || prepared.method() != reqwest::Method::GET
    {
        return Ok(checks::no_read());
    }
    if prepared
        .authorize_agent_operations(&auth.assistant_operation_scopes, service, endpoint)
        .is_err()
    {
        return Ok(checks::skipped("Outside the current permission scope."));
    }
    if auth.execution_permission.is_some() {
        prepared
            .admit_execution_permission(state, &permission_dispatch_auth(&auth)?, service, endpoint)
            .await?;
    }
    let operation = prepared.operation_descriptor();
    match authorize_mcp_tool_operation(state, &auth, service, &operation, None, Some(&mut prepared))
        .await
    {
        Ok(Some(choice)) => {
            prepared = prepared.with_automatic_receipt(
                Some(choice),
                &format!("{}__{}", service.service_slug, endpoint.name),
                args,
                &format!(
                    "{} on {}",
                    operation.operation_summary(),
                    service.service_name
                ),
            );
        }
        Ok(None) => {}
        Err(_) => return Ok(checks::skipped("Approval or policy prevents this check.")),
    }
    let mut ctx = mcp_exec_context(&auth);
    ctx.attachment_owner_key = false;
    ctx.response_body_limit = Some(64 * 1024);
    let execution = mcp::execute_tool_response_with_outcome(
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
        &ctx,
        permit,
    )
    .await?;
    Ok(match execution {
        Outcome::Response(response) => response
            .wire_downstream_status()
            .map(checks::status)
            .unwrap_or_else(|| checks::skipped("Permission or consent required.")),
        Outcome::ProviderResponseBodyError { status, .. } => checks::status(status),
        Outcome::ProviderUnreachable(_)
        | Outcome::ProgramPreDispatchError(_)
        | Outcome::ProviderOutcomeUnknown(_) => checks::unreachable(),
    })
}

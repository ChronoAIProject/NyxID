//! Optional GitHub metadata for job logs, deployments and ref updates.
//! No operation grants access to another read or prompts for it.
use super::{AppState, AuthMethod, McpAuthContext, guest_service_refusal, mcp_exec_context};
use crate::models::downstream_service::COLLECTION_NAME;
use crate::services::{
    approval_service::{self, ApprovalOutcome},
    assistant_acknowledgement_service as acks,
    billing::route_inventory::BillingEgressPermit,
    mcp_approval, mcp_service,
    mcp_service::{
        McpToolEndpoint, McpToolService, McpToolSource, PreparedProxyCall, ToolResponse,
        github::{Branch, PENDING, job_log},
    },
};
use serde_json::{Value, json};

const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub(super) async fn annotate_log(
    state: &AppState,
    auth: &McpAuthContext,
    service: &McpToolService,
    args: &Value,
    response: &mut ToolResponse,
    permit: BillingEgressPermit,
) {
    if response.status != 200 || response.is_policy_refusal() {
        return;
    }
    let lookup = read(state, auth, service, args, Metadata::Job, permit);
    if let Ok(Some(job)) = tokio::time::timeout(TIMEOUT, lookup).await
        && let Some(status) = job["status"].as_str()
    {
        job_log::label_status(&mut response.text, status);
    }
}

pub(super) fn invalid_review(
    auth: &McpAuthContext,
    id: Option<Value>,
    message: &str,
    connection_id: Option<String>,
) -> super::Response {
    use crate::services::service_tool_outcome::{self, ServiceToolStage};
    super::chat_tool_result_with_outcome(
        auth,
        id,
        message,
        true,
        service_tool_outcome::build(
            ServiceToolStage::InvalidRequest,
            None,
            Some("invalid_tool_arguments"),
            Some("review_pending_deployments"),
            connection_id,
        ),
    )
}

pub(super) async fn prepare_review(
    state: &AppState,
    auth: &McpAuthContext,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    args: &Value,
    prepared: &mut PreparedProxyCall,
    permit: BillingEgressPermit,
) -> Result<(), String> {
    if auth.chat.is_none()
        || endpoint.method != "POST"
        || endpoint.path != PENDING
        || endpoint.target_id.is_some()
        || endpoint.async_operation.is_some()
        || mcp_service::producer_operation_generation(service, endpoint).is_none()
    {
        return Ok(());
    }
    let lookup = read(
        state,
        auth,
        service,
        args,
        Metadata::Pending(prepared),
        permit,
    );
    if let Ok(Some(pending)) = tokio::time::timeout(TIMEOUT, lookup).await {
        prepared.check_pending_deployments(&pending)?;
    }
    Ok(())
}

// The branch name comes from the prepared PATCH. A lookup is evidence
// only for that repository on the same connection, never a cached decision.
pub(super) async fn classify_ref(
    state: &AppState,
    auth: &McpAuthContext,
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    prepared: &mut PreparedProxyCall,
    permit: BillingEgressPermit,
) {
    let Some(update) = prepared.git_ref_update() else {
        return;
    };
    if auth.chat.as_ref().is_none_or(|c| c.guest)
        || endpoint.name != "update_ref"
        || endpoint.target_id.is_some()
        || endpoint.async_operation.is_some()
        || !catalog_operation(service, endpoint)
    {
        return;
    }
    let Some(name) = update.reference.strip_prefix("heads/") else {
        return;
    };
    let Some((owner, repo)) = update.repo.split_once('/') else {
        return;
    };
    let args = json!({"owner":owner,"repo":repo});
    let lookup = async {
        let repo = read(state, auth, service, &args, Metadata::Repository, permit).await?;
        let default = repo["default_branch"]
            .as_str()
            .filter(|s| !s.trim().is_empty())?;
        if name == default {
            return Some(Branch::Default);
        }
        // At most three pages, sharing one deadline with the repository read.
        for page in 1..=3 {
            let rows = read(
                state,
                auth,
                service,
                &args,
                Metadata::Branches(page),
                permit,
            )
            .await?;
            let rows = rows.as_array()?;
            let mut matches = rows.iter().filter(|row| row["name"] == name);
            if let Some(branch) = matches.next() {
                let protected = branch["protected"].as_bool()?;
                if matches.next().is_some() {
                    return None;
                }
                return Some(if protected {
                    Branch::Protected
                } else {
                    Branch::Ordinary
                });
            }
            if rows.len() < 100 {
                break;
            }
        }
        None
    };
    if let Ok(Some(status)) = tokio::time::timeout(TIMEOUT, lookup).await {
        update.status = status;
    }
}

fn catalog_operation(service: &McpToolService, ep: &McpToolEndpoint) -> bool {
    service
        .durable_endpoint_metadata
        .get(&ep.endpoint_id)
        .is_some_and(|m| m.catalog_contract)
}

#[derive(Clone, Copy)]
enum Metadata<'a> {
    Repository,
    Branches(u8),
    Job,
    Pending(&'a PreparedProxyCall),
}

async fn read(
    state: &AppState,
    auth: &McpAuthContext,
    service: &McpToolService,
    args: &Value,
    metadata: Metadata<'_>,
    permit: BillingEgressPermit,
) -> Option<Value> {
    if auth.execution_permission.is_some()
        || auth.auth_method == AuthMethod::Delegated
        || auth.org_agent_access.is_some()
        || auth
            .chat
            .as_ref()
            .is_some_and(|chat| chat.org_agent_access.is_some())
    {
        return None;
    }
    let McpToolSource::UserManaged {
        catalog_service_id: Some(catalog),
        effective_owner_id,
        ..
    } = &service.source
    else {
        return None;
    };
    let actor = auth.effective_approval_owner_user_id();
    if *effective_owner_id != actor {
        return None;
    }
    if !matches!(metadata, Metadata::Job) {
        // A custom service with a similarly named write cannot trigger a GET.
        state.db.collection::<mongodb::bson::Document>(COLLECTION_NAME)
            .find_one(mongodb::bson::doc! {
                "_id": catalog, "is_active": true, "created_by": "system",
                "tools_manager_created": {"$ne": true}, "slug": {"$in":["api-github","api-github-pat"]}
            })
            .projection(mongodb::bson::doc! {"_id": 1})
            .await.ok()??;
    }
    let mut params = json!({"owner":args["owner"],"repo":args["repo"]});
    let (name, path) = match metadata {
        Metadata::Job => {
            params["job_id"] = args["job_id"].clone();
            (
                "get_workflow_job",
                "/repos/{owner}/{repo}/actions/jobs/{job_id}",
            )
        }
        Metadata::Pending(_) => {
            params["run_id"] = args["run_id"].clone();
            ("list_pending_deployments", PENDING)
        }
        Metadata::Repository => ("get_repo", "/repos/{owner}/{repo}"),
        Metadata::Branches(page) => {
            if page > 1 {
                params["page"] = json!(page);
            }
            params["per_page"] = json!(100);
            ("list_branches", "/repos/{owner}/{repo}/branches")
        }
    };
    let endpoint = service.endpoints.iter().find(|ep| {
        ep.name == name
            && ep.method == "GET"
            && ep.path == path
            && ep.target_id.is_none()
            && ep.async_operation.is_none()
            && match metadata {
                Metadata::Repository | Metadata::Branches(_) => catalog_operation(service, ep),
                _ => mcp_service::producer_operation_generation(service, ep).is_some(),
            }
    })?;
    let mut prepared = mcp_service::prepare_proxy_tool_call(service, endpoint, &params).ok()?;
    if matches!(metadata, Metadata::Repository | Metadata::Branches(_)) {
        prepared.require_github_branch_source();
        let expected = path
            .replace("{owner}", args["owner"].as_str()?)
            .replace("{repo}", args["repo"].as_str()?);
        if prepared.canonical_path().ok()?.as_policy_path() != expected || !prepared.effects().reads
        {
            return None;
        }
    }
    if let Metadata::Pending(review) = metadata
        && prepared.canonical_path().ok()? != review.canonical_path().ok()?
    {
        return None;
    }
    prepared
        .authorize_agent_operations(&auth.assistant_operation_scopes, service, endpoint)
        .ok()?;
    if guest_service_refusal(state, auth, service, endpoint, &prepared, None)
        .await
        .is_some()
    {
        return None;
    }
    if let Some(chat) = &auth.chat
        && !matches!(
            acks::confirmation_needed(&state.db, chat, prepared.action_facts(), false)
                .await
                .ok()?,
            acks::Gate::Proceed
        )
    {
        return None;
    }
    let target = mcp_approval::approval_target_for_tool(&state.db, &actor, service, None)
        .await
        .ok()?;
    let (ApprovalOutcome::Allowed { required: false }, None) = approval_service::evaluate_for_chat(
        &state.db,
        &actor,
        &target.service_owner_user_id,
        &target.service_id,
        &prepared.operation_descriptor(),
        auth.approval_requester_type(),
        &auth.approval_requester_id(),
        auth.auth_method == AuthMethod::Session,
        target.is_auto_connected,
        target.connection_id.as_deref(),
        auth.chat.as_ref(),
        auth.api_key_id.as_deref(),
    )
    .await
    .ok()?
    else {
        return None;
    };
    let mut ctx = mcp_exec_context(auth);
    ctx.response_body_limit = Some(256 * 1024);
    let response = super::program::helper_read(mcp_service::execute_tool_response(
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
    ))
    .await
    .ok()?;
    if response.status != 200
        || response.is_policy_refusal()
        || response.response_body_error_code().is_some()
    {
        return None;
    }
    serde_json::from_str(&response.text).ok()
}

//! CMA-native bridges. These never select/create an Agent or alter its lifecycle.
use super::{
    assistant_acknowledgement_service as acks, assistant_cma_agent_service as agents,
    assistant_cma_gateway::{CatalogCmaGateway, CmaFileWrite, CmaGateway, CmaGatewayError},
    assistant_cma_sandbox_service as sandboxes,
};
use crate::{
    errors::{AppError, AppResult},
    models::{assistant_agent::AssistantAgent, assistant_cma_agent::AssistantCmaAgent},
};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, doc},
};
use serde_json::{Value, json};

pub const NAMES: &[&str] = &[
    "list_cma_resources",
    "cma_save_attachment",
    "cma_guide",
    "list_cma_access_requests",
    "approve_cma_access_request",
    "deny_cma_access_request",
];
pub fn owns(name: &str) -> bool {
    NAMES.contains(&name)
}
fn refused() -> AppError {
    AppError::Forbidden("CMA requires this owner's enabled feature and current CMA grant".into())
}

async fn feature_enabled(db: &Database, owner: &str) -> AppResult<bool> {
    super::feature_flag_service::personal_flag_enabled(
        db,
        owner,
        super::feature_flag_service::ASSISTANT_CMA_SANDBOXES_FLAG_KEY,
    )
    .await
}

async fn has_cma_grant(
    db: &Database,
    owner: &str,
    agent: Option<&AssistantAgent>,
) -> AppResult<bool> {
    let service =
        match super::catalog_service::get_downstream_service_by_slug(db, "cma", owner).await {
            Ok(service) => service,
            Err(AppError::NotFound(_)) => return Ok(false),
            Err(error) => return Err(error),
        };
    let Some(agent) = agent else {
        return Ok(true);
    };
    if agent.user_id != owner || agent.destroyed_at.is_some() {
        return Ok(false);
    }
    if agent.is_nyxbot() || agent.grants.platform_service_ids.contains(&service.id) {
        return Ok(true);
    }
    Ok(db.collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME).find_one(doc! {
        "_id":{"$in":&agent.grants.service_ids},"user_id":owner,"catalog_service_id":&service.id,"is_active":true,"deleted_at":null
    }).await?.is_some())
}
pub async fn chat_eligible(db: &Database, chat: &acks::ChatAuthority) -> AppResult<bool> {
    if !feature_enabled(db, &chat.user_id).await? {
        return Ok(false);
    }
    chat_has_cma_grant(db, chat).await
}

async fn chat_has_cma_grant(db: &Database, chat: &acks::ChatAuthority) -> AppResult<bool> {
    if chat.guest
        || chat.collaboration_thread
        || chat.org_agent_access.is_some()
        || super::assistant_service_execution::is_shared_chat(chat)
    {
        return Ok(false);
    }
    let agent = super::assistant_team_service::agent(db, &chat.user_id, &chat.agent_id).await?;
    has_cma_grant(db, &chat.user_id, Some(&agent)).await
}

pub fn schema(name: &str) -> Value {
    let id = json!({"type":"string","minLength":1,"maxLength":256});
    match name {
        "list_cma_resources" => {
            json!({"type":"object","properties":{"cursor":{"type":"string","maxLength":1024}},"required":[],"additionalProperties":false})
        }
        "cma_save_attachment" => {
            json!({"type":"object","properties":{"agent_id":id,"attachment_id":id,"path":{"type":"string","minLength":1,"maxLength":4096,"description":"Path relative to the CMA filesystem API root /home/. Use the returned absolute_path in Agent commands."},"acknowledgement_id":id},"required":["agent_id","attachment_id","path"],"additionalProperties":false})
        }
        "cma_guide" => {
            json!({"type":"object","properties":{},"required":[],"additionalProperties":false})
        }
        "list_cma_access_requests" => json!({
            "type":"object","properties":{"agent_id":id},
            "required":["agent_id"],"additionalProperties":false
        }),
        "approve_cma_access_request" | "deny_cma_access_request" => json!({
            "type":"object","properties":{
                "agent_id":id,"request_id":id,"snapshot":id,"acknowledgement_id":id
            },
            "required":["agent_id","request_id","snapshot"],"additionalProperties":false
        }),
        _ => json!({}),
    }
}
pub fn description(name: &str) -> String {
    match name {
        "list_cma_resources" => "For sandbox existence AND adding an Agent, check sandbox_presence. Read NyxID-created Sandboxes, active personal Sandboxes linked from CMA (distinguished by created_via: nyxid or cma), and their live Agent facts with bounded pagination. Only NyxID-created Sandboxes use the one-per-account NyxID creation slot. Returns a fresh new_creation_idempotency_key: copy it into Idempotency-Key for one NEW creation intent; never replace an existing creation's key during confirmation or recovery. This does not allocate, reserve or select an Agent; Agents can share an environment and context across chats. Read nyxid__cma_guide first.",
        "cma_save_attachment" => "Copy an original attachment from this conversation to a path relative to the CMA filesystem API root /home/. Returns path, absolute_path, size and SHA256. Use the returned absolute_path in Agent commands regardless of the Agent's working directory. A different existing file is not overwritten. Requires the current CMA grant and action policy. Read nyxid__cma_guide first.",
        "cma_guide" => "Read the CMA Worker Guide to check whether an authorized cloud worker can make a short video from images, add captions or subtitles, and export an MP4 (你能做视频吗、制作短视频、图片加字幕、导出 MP4). Also read it for cloud environments, cloud assistants, or shared desktops (云端环境、云端助手、共享桌面、带共享桌面的环境), including creating an assistant without running a task. Read before using CMA. Reading the guide returns local instructions only. For existing sandboxes or adding an Agent call nyxid__list_cma_resources.",
        "list_cma_access_requests" => "List pending CMA service access requests for this Agent. Show the Sandbox, requested services and quoted reason as data. Ask which request if ambiguous.",
        "approve_cma_access_request" => "Approve the listed services for every Agent in the personal Sandbox in the owner's private NyxBot chat. Copy agent_id, request_id and snapshot from the list. Report the returned status. A GitHub connection choice must be made in CMA.",
        "deny_cma_access_request" => "Deny one pending request in the owner's private NyxBot chat. Copy agent_id, request_id and snapshot from the list. Declining a confirmation alone does not deny the request.",
        _ => "",
    }.into()
}
fn field<'a>(args: &'a Value, key: &str) -> AppResult<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::ValidationError("Invalid CMA tool arguments".into()))
}
async fn remote_id(db: &Database, owner: &str, input: &str) -> AppResult<String> {
    if input.starts_with("agt_") {
        super::assistant_cma_gateway::validate_remote_id(input)?;
        return Ok(input.into());
    }
    db.collection::<AssistantCmaAgent>(crate::models::assistant_cma_agent::COLLECTION_NAME)
        .find_one(doc! {"_id":input,"user_id":owner})
        .await?
        .map(|row| row.cma_agent_id)
        .ok_or_else(|| AppError::NotFound("CMA Agent not found".into()))
}
fn check_scope_inputs(
    scopes: &crate::models::agent_operation_scope::OperationScopes,
    connection: &str,
    service: &str,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: &[u8],
) -> AppResult<()> {
    let path = super::proxy_authorization::CanonicalPath::from_mcp_literal(path)?;
    // A producer-owned catalog route intersects all catalog-bound alias scopes,
    // including a grant whose former connection has since become unavailable.
    let catalog = (connection != service).then_some(service);
    super::agent_operation_scope_service::authorize(
        scopes, connection, catalog, None, method, &path, false, false,
    )?;
    super::agent_operation_scope_service::check_inputs(
        scopes,
        connection,
        catalog,
        None,
        method,
        &path,
        query,
        body,
        (!body.is_empty()).then_some("application/json"),
    )
}
#[allow(
    clippy::too_many_arguments,
    reason = "Native dispatch revalidates the complete HTTP request and action mode together"
)]
pub(crate) async fn scope(
    db: &Database,
    chat: &acks::ChatAuthority,
    service: &str,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: &[u8],
    mode: crate::models::assistant_settings::AccessMode,
) -> AppResult<()> {
    let live =
        super::assistant_service_execution::live_authority(db, chat, "cma_native_dispatch").await?;
    if !chat_eligible(db, &live).await? {
        return Err(refused());
    }
    if !matches!(method, "GET" | "HEAD") && acks::effective_access_mode(db, &live).await? != mode {
        return Err(AppError::Conflict(
            "CMA action access mode changed; confirm again".into(),
        ));
    }
    key_scope(
        db,
        &live.user_id,
        &live.api_key_id,
        None,
        service,
        method,
        path,
        query,
        body,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn key_scope(
    db: &Database,
    owner: &str,
    key_id: &str,
    watch_grants: Option<&[String]>,
    service: &str,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: &[u8],
) -> AppResult<()> {
    let key = super::key_service::get_api_key(db, owner, key_id).await?;
    if !crate::mw::auth::scope_allows_rest_proxy(&key.scopes) {
        return Err(refused());
    }
    if key
        .expires_at
        .is_some_and(|expiry| expiry <= chrono::Utc::now())
        || key
            .assistant_agent_owner_id
            .as_deref()
            .is_some_and(|bound| bound != owner)
    {
        return Err(refused());
    }
    let allowed = match watch_grants {
        Some(ids) => ids.to_vec(),
        None => super::key_service::effective_allowed_service_ids(db, &key).await?,
    };
    let connections: Vec<crate::models::user_service::UserService> = db
        .collection(crate::models::user_service::COLLECTION_NAME)
        .find(
            doc! {"user_id":owner,"catalog_service_id":service,"is_active":true,"deleted_at":null},
        )
        .await?
        .try_collect()
        .await?;
    if !key.allow_all_services
        && !allowed.iter().any(|id| id == service)
        && !connections.iter().any(|row| allowed.contains(&row.id))
    {
        return Err(refused());
    }
    for connection in connections
        .iter()
        .filter(|row| key.allow_all_services || allowed.contains(&row.id))
    {
        // Applicable restrictions remain an intersection, even when an alias is used.
        check_scope_inputs(
            &key.assistant_operation_scopes,
            &connection.id,
            service,
            method,
            path,
            query,
            body,
        )?;
    }
    check_scope_inputs(
        &key.assistant_operation_scopes,
        service,
        service,
        method,
        path,
        query,
        body,
    )?;
    Ok(())
}

/// Legacy personal watches may enrich an authenticated observation without a
/// live turn. Task-marked watches need admission for each actual supplemental
/// route; a declared lifecycle permission cannot authorize these extra reads.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn watch_scope(
    db: &Database,
    nodes: &super::node_ws_manager::NodeWsManager,
    watch: &crate::models::async_service_operation::AsyncServiceOperation,
    service: &str,
    method: &str,
    path: &str,
    query: Option<&str>,
    body: &[u8],
) -> AppResult<()> {
    use super::{assistant_service_execution as execution, mcp_service};
    let now = chrono::Utc::now();
    if method != "GET"
        || !body.is_empty()
        || watch.shared_execution.is_some()
        || watch.execution_task.is_some()
        || watch.state != "waiting"
        || watch.lease_id.is_none()
        || watch.lease_until.is_none_or(|until| until <= now)
        || watch.deadline <= now
        || watch.expires_at <= now
        || super::cma_operation::poll_id(watch).is_none()
    {
        return Err(refused());
    }
    let cma = watch.cma.as_ref().ok_or_else(refused)?;
    if watch.authority_version > 0
        && (watch.execution_binding.is_none()
            || watch.contract_binding.is_none()
            || cma.observer_binding.is_none())
    {
        return Err(refused());
    }
    let mut identity = doc! {
        "_id":&watch.id,"user_id":&watch.user_id,"conversation_id":&watch.conversation_id,
        "api_key_id":&watch.api_key_id,"agent_id":&watch.agent_id,"turn_id":&watch.turn_id,
        "service_id":&watch.service_id,"submit_endpoint_id":&watch.submit_endpoint_id,
        "operation_id":&watch.operation_id,"contract":bson::to_bson(&watch.contract).map_err(|_|refused())?,
        "contract_binding":&watch.contract_binding,"execution_binding":&watch.execution_binding,
        "execution_task":null,"shared_execution":null,
        "cma.kind":bson::to_bson(&cma.kind).map_err(|_|refused())?,
        "cma.observer_binding":&cma.observer_binding,
        "delivery.invocation_id":&watch.delivery.invocation_id,
        "state":"waiting","lease_id":&watch.lease_id,"lease_until":{"$gt":bson::DateTime::now()},
        "deadline":bson::DateTime::from_chrono(watch.deadline),
        "expires_at":bson::DateTime::from_chrono(watch.expires_at),
    };
    if watch.authority_version == 0 {
        identity.insert(
            "$or",
            vec![
                doc! {"authority_version":0},
                doc! {"authority_version":null},
            ],
        );
    } else {
        identity.insert("authority_version", i32::from(watch.authority_version));
    }
    if watch.operation_id.is_none() {
        identity.insert("cma.agent_id", super::cma_operation::poll_id(watch));
    }
    let current = db
        .collection::<bson::Document>(crate::models::async_service_operation::COLLECTION_NAME)
        .find_one(identity.clone())
        .projection(doc! {"_id":1})
        .await?;
    if current.is_none() {
        return Err(refused());
    }
    let key = super::key_service::get_api_key(db, &watch.user_id, &watch.api_key_id).await?;
    let mut chat = if watch.workspace_run_id.is_some() {
        Box::pin(acks::workspace_watch_chat(db, &key, watch)).await?
    } else {
        acks::chat_for_authenticated_key(db, &key, None)
            .await?
            .ok_or_else(refused)?
    };
    if chat.conversation_id != watch.conversation_id || chat.agent_id != watch.agent_id {
        return Err(refused());
    }
    // The admitted watch belongs to the original owner turn; a later guest
    // message cannot turn its narrowly scoped observation into guest authority.
    chat.guest = false;
    // Hiding the native/UI feature does not revoke already-admitted work.
    // Observation still needs the original personal scope and a current grant.
    if !chat_has_cma_grant(db, &chat).await? {
        return Err(refused());
    }
    let connection = db
        .collection::<crate::models::user_service::UserService>(crate::models::user_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&watch.service_id,"user_id":&watch.user_id,"is_active":true,"deleted_at":null})
        .await?
        .ok_or_else(refused)?;
    if connection.catalog_service_id.as_deref() != Some(service) {
        return Err(refused());
    }
    // Restore the original key/watch lineage. Legacy descendants are explicitly
    // excluded from fresh task enrollment by this existing authentication path.
    let auth = Box::pin(crate::mw::auth::api_key_auth_user_for_watch(
        db, &key, watch,
    ))
    .await?;
    super::org_agent_service::authorize_execution(db, &auth, Some(&watch.service_id)).await?;
    if !auth.allow_all_services && !auth.allowed_service_ids.contains(&watch.service_id) {
        return Err(refused());
    }
    let node_scope = if auth.allow_all_nodes {
        mcp_service::NodeScope::Unrestricted
    } else {
        mcp_service::NodeScope::Allowed(&auth.allowed_node_ids)
    };
    let catalog = Box::pin(mcp_service::load_operation_catalog(
        db,
        nodes,
        &watch.user_id,
        node_scope,
        mcp_service::ServiceScope::Unrestricted,
    ))
    .await?;
    let original_service = catalog
        .services
        .iter()
        .find(|service| service.service_id == watch.service_id)
        .ok_or_else(refused)?;
    let submit = original_service
        .endpoints
        .iter()
        .find(|endpoint| endpoint.endpoint_id == watch.submit_endpoint_id)
        .ok_or_else(refused)?;
    if submit.async_operation.as_ref() != Some(&watch.contract) {
        return Err(refused());
    }
    let contract = execution::async_contract_binding(original_service, submit)?;
    if watch
        .contract_binding
        .as_ref()
        .is_some_and(|original| original != &contract)
    {
        return Err(refused());
    }
    if let Some(invocation) = watch.delivery.invocation_id.as_deref()
        && db
            .collection::<bson::Document>(crate::models::assistant_invocation::COLLECTION_NAME)
            .find_one(
                doc! {"_id":invocation,"user_id":&watch.user_id,"terminal_status":null,
                "cancel_requested":false,"conversation_deleted":false},
            )
            .projection(doc! {"_id":1})
            .await?
            .is_none()
    {
        return Err(refused());
    }
    key_scope(
        db,
        &watch.user_id,
        &watch.api_key_id,
        watch
            .workspace_run_id
            .as_ref()
            .map(|_| auth.allowed_service_ids.as_slice()),
        service,
        method,
        path,
        query,
        body,
    )
    .await?;
    let personal = super::cma_session_origin::personal_binding(
        db,
        &watch.user_id,
        &watch.service_id,
        Some(&watch.api_key_id),
    )
    .await?
    .ok_or_else(refused)?;
    if cma
        .observer_binding
        .as_ref()
        .is_some_and(|original| original != &personal)
    {
        return Err(refused());
    }
    let binding = execution::watch_binding(db, watch).await?;
    if watch
        .execution_binding
        .as_ref()
        .is_some_and(|original| original != &binding)
    {
        return Err(refused());
    }
    // Catalog and credential checks may take time. Recheck the exact current
    // descendant immediately before returning to the provider send boundary.
    identity.insert("lease_until", doc! {"$gt":bson::DateTime::now()});
    if watch.deadline <= chrono::Utc::now()
        || watch.expires_at <= chrono::Utc::now()
        || db
            .collection::<bson::Document>(crate::models::async_service_operation::COLLECTION_NAME)
            .find_one(identity)
            .projection(doc! {"_id":1})
            .await?
            .is_none()
    {
        return Err(refused());
    }
    Ok(())
}

pub async fn execute(
    tools: &super::assistant_account_tools::AccountTools<'_>,
    chat: &acks::ChatAuthority,
    name: &str,
    args: &Value,
) -> AppResult<super::assistant_account_tools::ToolResult> {
    use super::assistant_account_tools::ToolResult;
    let live =
        super::assistant_service_execution::live_authority(tools.db, chat, "cma_native_tool")
            .await?;
    let chat = &live;
    if !chat_eligible(tools.db, chat).await? {
        return Err(refused());
    }
    if name == "cma_guide" {
        return Ok(ToolResult {
            value: guide_result(),
            is_error: false,
            permission_request: None,
        });
    }
    let mode = acks::effective_access_mode(tools.db, chat).await?;
    // Select the producer-owned catalog identity, never a supplied connection.
    let catalog =
        super::catalog_service::get_downstream_service_by_slug(tools.db, "cma", &chat.user_id)
            .await?;
    let gateway =
        CatalogCmaGateway::from_parts(tools.db, tools.jwt_keys, tools.config, &catalog.id)
            .with_native_authority(chat, mode);
    gateway.verify_catalog(&chat.user_id, &catalog).await?;
    if name == "list_cma_resources" {
        // The gateway checks the live key and the exact inputs for every page,
        // detail read and effect, including requests made during registration.
        let sandbox_list = sandboxes::list_live(tools.db, &gateway, &chat.user_id, None).await?;
        let parents = sandboxes::active_created(tools.db, &chat.user_id).await?;
        let mut parent_origins: std::collections::HashMap<String, sandboxes::SandboxOrigin> =
            parents
                .iter()
                .filter(|parent| parent.cma_service_id == catalog.id)
                .filter_map(|parent| {
                    parent
                        .cma_sandbox_id
                        .as_ref()
                        .map(|id| (id.clone(), sandboxes::SandboxOrigin::Nyxid))
                })
                .collect();
        for sandbox in &sandbox_list.sandboxes {
            if sandbox.created_via == sandboxes::SandboxOrigin::Cma
                && sandbox.retired_at.is_none()
                && sandbox.status
                    != crate::models::assistant_cma_sandbox::SandboxObservationState::Retired
                && let Some(remote_id) = &sandbox.cma_sandbox_id
            {
                parent_origins
                    .entry(remote_id.clone())
                    .or_insert(sandboxes::SandboxOrigin::Cma);
            }
        }
        let mut rows = Vec::new();
        let mut next_cursor = None;
        if !parent_origins.is_empty() {
            let page = gateway
                .list_agents(&chat.user_id, args.get("cursor").and_then(Value::as_str))
                .await?;
            for remote in &page.items {
                if let Some(origin) = remote
                    .sandbox_id
                    .as_deref()
                    .and_then(|id| parent_origins.get(id).copied())
                {
                    let registered =
                        agents::register_live(tools.db, &gateway, &chat.user_id, &remote.id, None)
                            .await?;
                    rows.push((registered, origin));
                }
            }
            next_cursor = page.next_cursor;
        }
        let value = resource_list_result(&sandbox_list, &rows, next_cursor);
        if value.to_string().len() > MAX_TOOL_PAGE_BYTES {
            return Err(AppError::Conflict("cma_resource_page_too_large".into()));
        }
        return Ok(ToolResult {
            value,
            is_error: false,
            permission_request: None,
        });
    }
    let remote = remote_id(tools.db, &chat.user_id, field(args, "agent_id")?).await?;
    if matches!(
        name,
        "list_cma_access_requests" | "approve_cma_access_request" | "deny_cma_access_request"
    ) {
        return Box::pin(super::assistant_cma_gateway::access::execute(
            &gateway, &remote, name, args,
        ))
        .await;
    }
    let row = agents::register_live(tools.db, &gateway, &chat.user_id, &remote, None).await?;
    let attachment = field(args, "attachment_id")?;
    let upload = super::assistant_upload_service::for_chat(tools.db, chat, attachment).await?;
    if upload.conversation_id != chat.conversation_id
        || upload.size < 0
        || upload.size > 32 * 1024 * 1024
    {
        return Err(AppError::ValidationError(
            "Use an attachment of at most 32 MiB from this conversation".into(),
        ));
    }
    let summary = format!(
        "Copy this conversation's attachment to CMA agent {}",
        super::assistant_card_text::label(&row.label)
    );
    let tool = "nyxid__cma_save_attachment";
    let gate = acks::confirmation_needed(
        tools.db,
        chat,
        acks::ActionFacts::of(acks::classify_owner_action(tool, args)),
        false,
    )
    .await?;
    if let Some(need) = gate.ask()
        && let Some(refusal) =
            acks::confirm_action(tools.db, chat, tool, args, &need, &summary).await?
    {
        return Ok(ToolResult {
            value: refusal,
            is_error: true,
            permission_request: None,
        });
    }
    let (_, bytes) =
        super::assistant_upload_service::chat_bytes(tools.db, tools.keys, chat, attachment, false)
            .await?;
    if !chat_eligible(tools.db, chat).await? {
        return Err(refused());
    }
    chat.ensure_live_turn(tools.db, None, None, "cma_save_attachment")
        .await?;
    let saved = write_attachment_to_created_parent(
        tools.db,
        &gateway,
        &chat.user_id,
        &row,
        field(args, "path")?,
        &bytes,
    )
    .await?;
    if let Some(auto) = gate.auto_allowed() {
        acks::record_auto_allowed(tools.db, chat, tool, args, &auto, &summary).await;
    }
    Ok(ToolResult {
        value: attachment_receipt(&saved),
        is_error: false,
        permission_request: None,
    })
}

/// Project only a successful gateway receipt, whose relative path, size and
/// digest have already been checked against the exact requested write.
fn attachment_receipt(saved: &CmaFileWrite) -> Value {
    json!({"path":saved.path,"absolute_path":format!("/home/{}", saved.path),"size":saved.size_bytes,"sha256":saved.sha256})
}

/// Recheck the exact parent immediately before the native file effect.
/// Accepts both NyxID-created Sandboxes and live-verified personal linked CMA
/// Sandboxes. The native gateway does not pass through generic dispatch admission.
pub(super) async fn write_attachment_to_created_parent(
    db: &Database,
    gateway: &dyn CmaGateway,
    owner: &str,
    agent: &AssistantCmaAgent,
    path: &str,
    bytes: &[u8],
) -> AppResult<super::assistant_cma_gateway::CmaFileWrite> {
    if agent.user_id != owner {
        return Err(refused());
    }
    let parent = agent.cma_sandbox_id.as_deref().ok_or_else(refused)?;
    if let Some(row) = sandboxes::find_created(db, gateway, owner, parent).await? {
        let sandbox = sandboxes::observe(db, gateway, owner, &row.id, row.generation).await?;
        if sandbox.cma_service_id != agent.cma_service_id
            || agent.sandbox_generation != Some(sandbox.generation)
        {
            return Err(AppError::Conflict("cma_sandbox_generation_changed".into()));
        }
        super::assistant_cma_admission::require_available_parent(&sandbox)?;
    } else {
        if agent.sandbox_generation.is_some() {
            return Err(AppError::Conflict("cma_sandbox_generation_changed".into()));
        }
        let service_id = gateway.service_id(owner).await?;
        if service_id != agent.cma_service_id {
            return Err(AppError::Conflict("cma_deployment_changed".into()));
        }
        let remote_agent = gateway
            .get_agent(owner, &agent.cma_agent_id)
            .await
            .map_err(|error| match error {
                CmaGatewayError::NotFound
                | CmaGatewayError::ResourceNotOwned
                | CmaGatewayError::UpstreamAuthorizationUnavailable => {
                    sandboxes::missing_creation()
                }
                other => other.into(),
            })?;
        if remote_agent.id != agent.cma_agent_id
            || remote_agent
                .owner_id
                .as_deref()
                .is_some_and(|value| value != owner)
            || remote_agent.sandbox_id.as_deref() != Some(parent)
        {
            return Err(sandboxes::missing_creation());
        }
        let remote_parent = sandboxes::verify_linked_sandbox(gateway, owner, parent).await?;
        if matches!(
            remote_parent.state,
            crate::models::assistant_cma_sandbox::SandboxObservationState::Retiring
                | crate::models::assistant_cma_sandbox::SandboxObservationState::Retired
        ) {
            return Err(AppError::Conflict(
                "cma_sandbox_retiring: new Agents and tasks are closed".into(),
            ));
        }
    }
    Ok(gateway
        .write_agent_file(owner, &agent.cma_agent_id, path, bytes)
        .await?)
}

const MAX_TOOL_PAGE_BYTES: usize = 64 * 1024;

fn tool_sandbox_summary(sandbox: &sandboxes::SandboxDto) -> Value {
    if sandbox.created_via == sandboxes::SandboxOrigin::Cma {
        json!({
            "id": sandbox.id,
            "label": sandbox.label,
            "cma_sandbox_id": sandbox.cma_sandbox_id,
            "occupies_account_slot": sandbox.occupies_account_slot,
            "created_via": sandbox.created_via,
            "status": sandbox.status,
            "resource_state": sandbox.resource_state,
            "last_observed": sandbox.last_observed,
            "last_activity_at": sandbox.last_activity_at,
            "created_at": sandbox.created_at,
            "updated_at": sandbox.updated_at,
        })
    } else {
        let mut summary = json!(sandbox);
        if let Some(sandboxes::SandboxSetupRequirement::CmaCredentials { login_url }) =
            &sandbox.setup_requirement
        {
            summary["message"] = json!(format!(
                "Sign in to CMA once at {login_url} and your Sandbox will continue automatically."
            ));
        } else if let Some(sandboxes::SandboxSetupRequirement::CmaConsent { login_url, .. }) =
            &sandbox.setup_requirement
        {
            summary["message"] = match login_url {
                Some(url) => json!(format!(
                    "Review access on the Sandbox card or sign in to CMA at {url}. Your Sandbox will continue automatically."
                )),
                None => json!(
                    "Review access on the Sandbox card. Your Sandbox will continue automatically."
                ),
            };
        }
        summary
    }
}

fn agent_summary(row: &AssistantCmaAgent, origin: sandboxes::SandboxOrigin) -> Value {
    json!({"id":row.id,"agent_id":row.cma_agent_id,"label":row.label,"sandbox_id":row.cma_sandbox_id,"workspace_id":row.cma_workspace_id,"created_via":origin,"status":row.resource_state,"last_observed":row.last_observed,"last_known_response_id":row.source_response_id})
}

fn resource_list_result(
    sandbox_list: &sandboxes::SandboxListDto,
    rows: &[(AssistantCmaAgent, sandboxes::SandboxOrigin)],
    next_cursor: Option<String>,
) -> Value {
    let tracked: Vec<Value> = sandbox_list
        .sandboxes
        .iter()
        .filter(|sandbox| sandbox.created_via == sandboxes::SandboxOrigin::Nyxid)
        .map(tool_sandbox_summary)
        .collect();
    let mut linked: Vec<Value> = sandbox_list
        .sandboxes
        .iter()
        .filter(|sandbox| sandbox.created_via == sandboxes::SandboxOrigin::Cma)
        .map(tool_sandbox_summary)
        .collect();
    let agents: Vec<Value> = rows
        .iter()
        .map(|(row, origin)| agent_summary(row, *origin))
        .collect();
    // Supply entropy at the producer. Date/ordinal keys invented by a model
    // collide across chats because creation identities are account-scoped.
    let key = uuid::Uuid::new_v4().to_string();
    let mut inventory_complete = sandbox_list.inventory_complete;
    loop {
        let mut sandboxes_out = Vec::with_capacity(tracked.len() + linked.len());
        sandboxes_out.extend(tracked.iter().cloned());
        sandboxes_out.extend(linked.iter().cloned());
        // The slot counts creations here. Linked resources need no slot and
        // historical reservations need not represent live environments.
        use crate::models::assistant_cma_sandbox::SandboxObservationState as Status;
        let visible = sandbox_list
            .sandboxes
            .iter()
            .filter(|s| s.retired_at.is_none() && s.status != Status::Retired);
        let presence = if visible
            .clone()
            .any(|s| s.cma_sandbox_id.is_some() && s.status != Status::Unknown)
        {
            "present"
        } else if inventory_complete
            && sandbox_list.next_cursor.is_none()
            && !sandbox_list.conflict
            && sandbox_list.occupied == 0
            && visible.count() == 0
        {
            "none"
        } else {
            "unknown"
        };
        let value = json!({
            "sandbox_presence":presence,
            "instructions":"For both existence and adding an Agent, use sandbox_presence. Only none establishes absence. Include active linked and created environments. Check status before use. Slot and Agent counts do not establish capacity.",
            "sandboxes": {
                "sandboxes": sandboxes_out,
                "next_cursor": sandbox_list.next_cursor,
                "occupied": sandbox_list.occupied,
                "limit": sandbox_list.limit,
                "conflict": sandbox_list.conflict,
                "inventory_complete": inventory_complete,
            },
            "agents": agents,
            "next_cursor": next_cursor,
            "new_creation_idempotency_key": key,
        });
        if value.to_string().len() <= MAX_TOOL_PAGE_BYTES || linked.is_empty() {
            return value;
        }
        linked.pop();
        inventory_complete = false;
    }
}

const GUIDE: &str = include_str!("../../../docs/assistant/CMA_WORKER_GUIDE.md");

fn guide_result() -> Value {
    json!({"contract_version": 1, "guide": GUIDE})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::agent_operation_scope::{
        AgentOperationScope, OperationScopes, ScopedOperation,
    };
    use crate::models::downstream_service::ProxyOperationRule;

    #[test]
    fn cma_guide_is_versioned_read_only_and_has_a_closed_empty_input() {
        assert_eq!(
            guide_result(),
            json!({"contract_version":1,"guide":include_str!("../../../docs/assistant/CMA_WORKER_GUIDE.md")})
        );
        let text = guide_result().to_string();
        let wire = json!({"content":[{"type":"text","text":text}],"isError":false});
        assert!(
            wire.to_string().len() <= 10_000,
            "guide must survive the model result limit"
        );
        assert!(super::super::assistant_account_tools::read_only(
            "cma_guide"
        ));
        super::super::assistant_account_tools::validate_arguments("cma_guide", &json!({})).unwrap();
        assert!(
            super::super::assistant_account_tools::validate_arguments(
                "cma_guide",
                &json!({"agent_id":"untrusted"})
            )
            .is_err()
        );
    }

    #[test]
    fn resource_reads_supply_distinct_creation_keys_without_allocating() {
        let inventory = sandboxes::SandboxListDto {
            sandboxes: Vec::new(),
            next_cursor: None,
            occupied: 0,
            limit: 1,
            conflict: false,
            inventory_complete: true,
        };
        let mut keys = std::collections::HashSet::new();
        for _ in 0..16 {
            let result = resource_list_result(&inventory, &[], None);
            let key = result["new_creation_idempotency_key"]
                .as_str()
                .expect("a new creation must use a server-generated key");
            super::super::assistant_cma_gateway::validate_idempotency_key(key).unwrap();
            assert_eq!(uuid::Uuid::parse_str(key).unwrap().get_version_num(), 4);
            assert!(
                keys.insert(key.to_owned()),
                "separate creation intents collided"
            );
            assert_eq!(result["sandboxes"]["occupied"], 0);
            assert_eq!(result["sandboxes"]["limit"], 1);
            assert_eq!(result["agents"], json!([]));
            assert!(result["next_cursor"].is_null());
        }
    }
    #[test]
    fn resource_summary_keeps_the_name_bound_to_its_remote_identity() {
        let mut row = AssistantCmaAgent {
            id: "local-reference".into(),
            user_id: "owner".into(),
            cma_service_id: "service".into(),
            cma_agent_id: "agt_test".into(),
            cma_sandbox_id: Some("sbx_test".into()),
            cma_workspace_id: None,
            cma_worktree_id: None,
            sandbox_generation: Some(1),
            label: "状态提示复验 1105".into(),
            profile_snapshot: None,
            observation_state: Default::default(),
            resource_state: Some("ready".into()),
            phase: None,
            last_observed: None,
            last_observed_revision: None,
            source_conversation_id: None,
            source_role: None,
            source_agent_id: None,
            source_turn_id: None,
            source_watch_id: None,
            source_response_id: Some("resp_known".into()),
            callback_url: None,
            creation_operation_id: None,
            deletion_operation_id: None,
            retired_at: None,
            deleted_at: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let summary = agent_summary(&row, sandboxes::SandboxOrigin::Nyxid);
        assert_eq!(summary["label"], "状态提示复验 1105");
        assert_eq!(summary["agent_id"], "agt_test");
        assert_eq!(summary["created_via"], "nyxid");
        assert_eq!(summary["status"], "ready");
        assert_eq!(summary["last_known_response_id"], "resp_known");
        assert!(summary.get("current_response_id").is_none());
        assert!(summary.get("user_id").is_none());
        assert!(summary.get("profile_snapshot").is_none());
        assert!(summary.get("source_conversation_id").is_none());
        row.source_response_id = None;
        assert!(
            agent_summary(&row, sandboxes::SandboxOrigin::Cma)["last_known_response_id"].is_null()
        );
        assert_eq!(
            agent_summary(&row, sandboxes::SandboxOrigin::Cma)["created_via"],
            "cma"
        );
    }

    #[test]
    fn attachment_receipt_preserves_api_path_and_exposes_home_absolute_path() {
        for (path, absolute) in [
            ("input.txt", "/home/input.txt"),
            (
                "acceptance/cma-v1-attachment.txt",
                "/home/acceptance/cma-v1-attachment.txt",
            ),
            (
                "uploads/quarterly report.txt",
                "/home/uploads/quarterly report.txt",
            ),
            (
                "folder with spaces/sub folder/input.txt",
                "/home/folder with spaces/sub folder/input.txt",
            ),
        ] {
            let saved = CmaFileWrite {
                path: path.into(),
                size_bytes: 68,
                sha256: "c".repeat(64),
            };
            let receipt = attachment_receipt(&saved);
            assert_eq!(
                receipt,
                json!({
                    "path":path,"absolute_path":absolute,"size":68,"sha256":"c".repeat(64)
                })
            );
        }
    }

    #[test]
    fn attachment_guidance_names_the_api_root_and_agent_command_path() {
        let description = description("cma_save_attachment");
        assert!(description.contains("/home/"));
        assert!(description.contains("absolute_path"));
        assert!(description.contains("working directory"));
        let schema = schema("cma_save_attachment");
        let path = schema["properties"]["path"]["description"]
            .as_str()
            .unwrap();
        assert!(path.contains("/home/"));
        assert!(path.contains("absolute_path"));
        assert!(GUIDE.contains("absolute_path"));
    }

    #[test]
    fn empty_resource_query_is_valid_and_unknown_inputs_are_rejected() {
        super::super::assistant_account_tools::validate_arguments("list_cma_resources", &json!({}))
            .unwrap();
        assert!(
            super::super::assistant_account_tools::validate_arguments(
                "list_cma_resources",
                &json!({"agent_id":"agt_other"})
            )
            .is_err()
        );
    }

    #[test]
    fn native_attachment_checks_exact_agent_and_final_file_body() {
        let inputs = serde_json::from_value(json!({
            "path":{"agent_id":{"type":"exact","value":"agt_allowed"}},
            "body":{"type":"object","properties":{
                "path":{"type":"exact","value":"uploads/input.txt"},
                "content_base64":{"type":"exact","value":"aGk="},
                "directory":{"type":"exact","value":false}
            },"required":["path","content_base64","directory"]}
        }))
        .unwrap();
        let scopes: OperationScopes = [(
            "connection".into(),
            AgentOperationScope {
                revision: 1,
                catalog_service_id: Some("catalog".into()),
                operations: vec![ScopedOperation {
                    rule: ProxyOperationRule {
                        method: "POST".into(),
                        path_template: "/api/v1/agents/{agent_id}/files".into(),
                        ..Default::default()
                    },
                    inputs: Some(inputs),
                    ..Default::default()
                }],
            },
        )]
        .into();
        let body = br#"{"path":"uploads/input.txt","content_base64":"aGk=","directory":false}"#;
        check_scope_inputs(
            &scopes,
            "connection",
            "catalog",
            "POST",
            "/api/v1/agents/agt_allowed/files",
            None,
            body,
        )
        .unwrap();
        assert!(
            check_scope_inputs(
                &scopes,
                "connection",
                "catalog",
                "POST",
                "/api/v1/agents/agt_other/files",
                None,
                body
            )
            .is_err()
        );
        // A direct catalog grant cannot bypass the same alias-bound limits,
        // even when the connection no longer appears in the live lookup.
        assert!(
            check_scope_inputs(
                &scopes,
                "catalog",
                "catalog",
                "POST",
                "/api/v1/agents/agt_other/files",
                None,
                body
            )
            .is_err()
        );
        let changed = br#"{"path":"config/secret.txt","content_base64":"aGk=","directory":false}"#;
        assert!(
            check_scope_inputs(
                &scopes,
                "connection",
                "catalog",
                "POST",
                "/api/v1/agents/agt_allowed/files",
                None,
                changed
            )
            .is_err()
        );
        let changed =
            br#"{"path":"uploads/input.txt","content_base64":"b3RoZXI=","directory":false}"#;
        assert!(
            check_scope_inputs(
                &scopes,
                "connection",
                "catalog",
                "POST",
                "/api/v1/agents/agt_allowed/files",
                None,
                changed
            )
            .is_err()
        );
    }

    #[test]
    fn resource_pagination_checks_the_actual_cursor() {
        let inputs = serde_json::from_value(
            json!({"query":{"limit":{"rule":{"type":"exact","value":"8"}}}}),
        )
        .unwrap();
        let scopes: OperationScopes = [(
            "catalog".into(),
            AgentOperationScope {
                revision: 1,
                catalog_service_id: None,
                operations: vec![ScopedOperation {
                    rule: ProxyOperationRule {
                        method: "GET".into(),
                        path_template: "/api/v1/agents".into(),
                        ..Default::default()
                    },
                    inputs: Some(inputs),
                    ..Default::default()
                }],
            },
        )]
        .into();
        check_scope_inputs(
            &scopes,
            "catalog",
            "catalog",
            "GET",
            "/api/v1/agents",
            Some("limit=8"),
            &[],
        )
        .unwrap();
        assert!(
            check_scope_inputs(
                &scopes,
                "catalog",
                "catalog",
                "GET",
                "/api/v1/agents",
                Some("cursor=next&limit=8"),
                &[]
            )
            .is_err()
        );
    }

    fn tracked_dto(idx: usize) -> sandboxes::SandboxDto {
        use crate::models::assistant_cma_sandbox::{
            SandboxAdmissionState, SandboxCapacitySource, SandboxObservationState,
        };
        let now = chrono::Utc::now();
        sandboxes::SandboxDto {
            id: uuid::Uuid::new_v4().to_string(),
            label: format!("{}{idx:02}", "T".repeat(118)),
            cma_sandbox_id: Some(format!("sbx_{idx:032x}")),
            generation: 1,
            occupies_account_slot: idx == 0,
            created_via: sandboxes::SandboxOrigin::Nyxid,
            cancel_creation_available: false,
            setup_requirement: None,
            admission_state: SandboxAdmissionState::Associated,
            status: SandboxObservationState::Ready,
            observation_state: SandboxObservationState::Ready,
            resource_state: "running".into(),
            machine_included: Some(true),
            cpu_millis: Some(4000),
            memory_mib: Some(8192),
            capacity: sandboxes::SandboxCapacityDto {
                cpu_millis: Some(4000),
                memory_mib: Some(8192),
                source: Some(SandboxCapacitySource::ProfileRevision),
            },
            last_observed: Some(now),
            last_activity_at: Some(now),
            retire_requested_at: Some(now),
            retired_at: Some(now),
            created_at: now,
            updated_at: now,
            billing: sandboxes::SandboxBillingDto {
                provider: "cma",
                cost_status: "unknown",
                cost: None,
                currency: None,
                note: "Resource charges are managed by CMA. Pausing an environment or deleting an Agent does not confirm that all charges have stopped.",
            },
        }
    }

    #[test]
    fn both_sandbox_questions_use_the_same_personal_inventory() {
        for name in ["cma_guide", "list_cma_resources"] {
            assert!(description(name).contains("adding an Agent"));
        }
        assert!(GUIDE.contains("sandbox_presence"));
        let mut list = sandboxes::SandboxListDto {
            sandboxes: vec![],
            next_cursor: None,
            occupied: 0,
            limit: 1,
            conflict: false,
            inventory_complete: true,
        };
        let answer = |list: &sandboxes::SandboxListDto| {
            resource_list_result(list, &[], None)["sandbox_presence"].clone()
        };
        assert_eq!(answer(&list), "none");
        list.inventory_complete = false;
        assert_eq!(answer(&list), "unknown");
        list.inventory_complete = true;
        list.next_cursor = Some("more".into());
        assert_eq!(answer(&list), "unknown");
        list.next_cursor = None;
        list.sandboxes.push(tracked_dto(1));
        assert_eq!(answer(&list), "none");
        list.sandboxes[0].retired_at = None;
        list.sandboxes[0].created_via = sandboxes::SandboxOrigin::Cma;
        assert_eq!(answer(&list), "present");
        list.sandboxes[0].created_via = sandboxes::SandboxOrigin::Nyxid;
        list.occupied = 1;
        assert_eq!(answer(&list), "present");
        list.sandboxes[0].status =
            crate::models::assistant_cma_sandbox::SandboxObservationState::Unknown;
        assert_eq!(answer(&list), "unknown");
    }

    #[test]
    fn cma_signin_tool_guidance_explains_automatic_resumption() {
        let mut sandbox = tracked_dto(0);
        assert!(tool_sandbox_summary(&sandbox).get("message").is_none());
        sandbox.cma_sandbox_id = None;
        sandbox.admission_state =
            crate::models::assistant_cma_sandbox::SandboxAdmissionState::Creating;
        sandbox.setup_requirement = Some(sandboxes::SandboxSetupRequirement::CmaCredentials {
            login_url: "https://cma.example/base/auth/login".into(),
        });
        assert_eq!(
            tool_sandbox_summary(&sandbox)["message"],
            "Sign in to CMA once at https://cma.example/base/auth/login and your Sandbox will continue automatically."
        );
        sandbox.setup_requirement = Some(sandboxes::SandboxSetupRequirement::CmaConsent {
            sandbox_id: sandbox.id.clone(),
            generation: sandbox.generation,
            login_url: Some("https://cma.example/base/auth/login".into()),
        });
        assert_eq!(
            tool_sandbox_summary(&sandbox)["message"],
            "Review access on the Sandbox card or sign in to CMA at https://cma.example/base/auth/login. Your Sandbox will continue automatically."
        );
        sandbox.setup_requirement = Some(sandboxes::SandboxSetupRequirement::CmaConsent {
            sandbox_id: sandbox.id.clone(),
            generation: sandbox.generation,
            login_url: None,
        });
        assert_eq!(
            tool_sandbox_summary(&sandbox)["message"],
            "Review access on the Sandbox card. Your Sandbox will continue automatically."
        );
    }

    #[test]
    fn list_cma_resources_worst_case_page_fits_within_64_kib_and_marks_truncation() {
        use crate::models::assistant_cma_sandbox::{
            SandboxCapacitySource, SandboxObservationState,
        };
        let now = chrono::Utc::now();
        let long_label = "L".repeat(120);
        let linked_dto = |id: String| {
            let remote = super::super::assistant_cma_gateway::CmaSandbox {
                id,
                owner_id: Some("owner".into()),
                state: SandboxObservationState::Ready,
                resource_state: Some("running".into()),
                name: Some(long_label.clone()),
                machine_included: Some(true),
                cpu_millis: Some(4000),
                memory_mib: Some(8192),
                capacity_source: Some(SandboxCapacitySource::ProfileRevision),
                last_activity_at: Some(now),
                created_at: Some(now),
                updated_at: Some(now),
                retired_at: None,
            };
            sandboxes::SandboxDto::from_linked(&remote, now)
        };
        let make_agent = |idx: usize, id_len: usize| {
            let suffix = format!("{idx:02}");
            let pad = "a".repeat(id_len.saturating_sub(6));
            (
                AssistantCmaAgent {
                    id: uuid::Uuid::new_v4().to_string(),
                    user_id: "owner".into(),
                    cma_service_id: uuid::Uuid::new_v4().to_string(),
                    cma_agent_id: format!("agt_{pad}{suffix}"),
                    cma_sandbox_id: Some(format!("sbx_{pad}{suffix}")),
                    cma_workspace_id: Some(format!("wsp_{pad}{suffix}")),
                    cma_worktree_id: Some(format!("wtr_{pad}{suffix}")),
                    sandbox_generation: None,
                    label: long_label.clone(),
                    profile_snapshot: None,
                    observation_state: Default::default(),
                    resource_state: Some("working".into()),
                    phase: Some("running".into()),
                    last_observed: Some(now),
                    last_observed_revision: Some(42),
                    source_conversation_id: None,
                    source_role: None,
                    source_agent_id: None,
                    source_turn_id: None,
                    source_watch_id: None,
                    source_response_id: Some(format!("rsp_{pad}{suffix}")),
                    callback_url: None,
                    creation_operation_id: None,
                    deletion_operation_id: None,
                    retired_at: None,
                    deleted_at: None,
                    created_at: now,
                    updated_at: now,
                },
                sandboxes::SandboxOrigin::Cma,
            )
        };

        // Worst-case realistic page: 1 tracked Sandbox + 50 linked Sandboxes with
        // 120-byte names and all optional timestamps + 8 full Agents with 120-byte labels.
        let mut sandboxes_in = vec![tracked_dto(0)];
        for idx in 0..50 {
            sandboxes_in.push(linked_dto(format!("sbx_{idx:032x}")));
        }
        let inventory = sandboxes::SandboxListDto {
            sandboxes: sandboxes_in,
            next_cursor: Some("cur_sandbox_next".into()),
            occupied: 1,
            limit: 1,
            conflict: false,
            inventory_complete: true,
        };
        let agents_in: Vec<_> = (0..8).map(|idx| make_agent(idx, 36)).collect();
        let result = resource_list_result(&inventory, &agents_in, Some("cur_agents_next".into()));
        let bytes = result.to_string().len();
        assert!(
            bytes <= MAX_TOOL_PAGE_BYTES,
            "realistic worst-case page must fit in 64 KiB (got {bytes} bytes)"
        );
        assert_eq!(
            result["sandboxes"]["sandboxes"].as_array().unwrap().len(),
            51
        );
        assert_eq!(result["agents"].as_array().unwrap().len(), 8);
        assert_eq!(result["sandboxes"]["inventory_complete"], true);

        // Pathological max-field-length page (20 tracked Sandboxes + 50 max-ID linked
        // Sandboxes + 8 max-ID Agents): truncates trailing linked Sandboxes to stay
        // within 64 KiB and marks inventory_complete = false.
        let mut huge_sandboxes: Vec<_> = (0..20).map(tracked_dto).collect();
        for idx in 0..50 {
            huge_sandboxes.push(linked_dto(format!("sbx_{}{idx:02}", "x".repeat(250))));
        }
        let huge_inventory = sandboxes::SandboxListDto {
            sandboxes: huge_sandboxes,
            next_cursor: Some("cur_sandbox_next".into()),
            occupied: 1,
            limit: 1,
            conflict: false,
            inventory_complete: true,
        };
        let huge_agents: Vec<_> = (0..8).map(|idx| make_agent(idx, 256)).collect();
        let trimmed = resource_list_result(
            &huge_inventory,
            &huge_agents,
            Some("cur_agents_next".into()),
        );
        let trimmed_bytes = trimmed.to_string().len();
        assert!(
            trimmed_bytes <= MAX_TOOL_PAGE_BYTES,
            "oversized page must trim linked Sandboxes to <= 64 KiB (got {trimmed_bytes} bytes)"
        );
        let returned_sandboxes = trimmed["sandboxes"]["sandboxes"].as_array().unwrap();
        assert!(returned_sandboxes.len() >= 20 && returned_sandboxes.len() < 70);
        assert_eq!(trimmed["sandboxes"]["inventory_complete"], false);
    }
}

#[cfg(test)]
mod access_request_action_tests {
    use super::*;
    use crate::models::assistant_settings::AccessMode::{AskEveryTime, Autopilot, Nyxmode};

    #[test]
    fn cma_access_uses_ordinary_owner_action_classes() {
        use acks::OwnerActionClass::{Change, Read, Sensitive};
        for (name, class, asks) in [
            ("list_cma_access_requests", Read, [false, false, false]),
            ("approve_cma_access_request", Sensitive, [true, true, false]),
            ("deny_cma_access_request", Change, [true, false, false]),
        ] {
            let tool = format!("nyxid__{name}");
            assert_eq!(acks::known_action_class(&tool, &json!({})), Some(class));
            assert_eq!(
                [AskEveryTime, Nyxmode, Autopilot]
                    .map(|mode| acks::owner_confirmation_required(mode, class)),
                asks
            );
        }
    }
}

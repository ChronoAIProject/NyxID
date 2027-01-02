//! Closed native MCP inventory. No HTTP loopback and no secret-bearing DTOs.
use crate::{
    config::AppConfig,
    crypto::aes::EncryptionKeys,
    errors::{AppError, AppResult},
    models::{api_key::ApiKey, channel_bot::ChannelBot, channel_conversation::ChannelConversation},
    mw::auth::{AuthMethod, AuthUser},
    services::{
        agent_binding_service, approval_service, assistant_acknowledgement_service as acks,
        assistant_agent_credential_service::ASSISTANT_PLATFORM,
        assistant_team_tools::{ArgumentError, VALIDATION_MESSAGE_CHARS},
        audit_service, channel_adapters, channel_bot_service, channel_routing_service, key_service,
        mcp_service::{McpToolEndpoint, McpToolService, McpToolSource},
        node_dispatch::NodeDispatch,
        node_service, platform_key_service,
        provider_token_exchange_service::TokenExchangeCache,
        unified_key_service, user_service_service,
    },
};
use mongodb::{Database, bson::doc};
use serde_json::{Value, json};
use std::sync::Arc;

pub const TOOL_NAMES: &[&str] = &[
    "list_cma_resources",
    "cma_save_attachment",
    "cma_guide",
    "list_cma_access_requests",
    "approve_cma_access_request",
    "deny_cma_access_request",
    "create_key_request",
    "list_agent_keys",
    "get_agent_key",
    "get_agent_key_operations",
    "request_key_rotation",
    "update_agent_key",
    "delete_agent_key",
    "list_agent_key_bindings",
    "bind_agent_key_credential",
    "unbind_agent_key_credential",
    "list_channel_adapters",
    "list_channel_bots",
    "get_channel_bot",
    "update_channel_bot",
    "delete_channel_bot",
    "list_channel_routes",
    "set_channel_route",
    "delete_channel_route",
    "list_my_services",
    "set_service_enabled",
    "delete_service",
    "list_nodes",
    "delete_node",
    "list_approval_configs",
    "set_approval_mode",
    "list_pending_approvals",
];
const MAX_ITEMS: usize = 100;
const MAX_RESULT_BYTES: usize = 64 * 1024;

/// Read-only tools a subagent may use with an `account_read` grant.
pub fn read_only(name: &str) -> bool {
    matches!(
        name,
        "list_cma_resources"
            | "cma_guide"
            | "list_cma_access_requests"
            | "list_agent_keys"
            | "get_agent_key"
            | "get_agent_key_operations"
            | "list_agent_key_bindings"
            | "list_channel_adapters"
            | "list_channel_bots"
            | "get_channel_bot"
            | "list_channel_routes"
            | "list_my_services"
            | "list_nodes"
            | "list_approval_configs"
            | "list_pending_approvals"
    )
}

pub fn destructive(name: &str) -> bool {
    matches!(
        name,
        "delete_agent_key"
            | "request_key_rotation"
            | "unbind_agent_key_credential"
            | "delete_channel_bot"
            | "delete_channel_route"
            | "delete_service"
            | "delete_node"
    )
}

pub fn schema(name: &str) -> Value {
    if super::assistant_cma_tools::owns(name) {
        return super::assistant_cma_tools::schema(name);
    }
    let string = json!({"type": "string", "minLength": 1, "maxLength": 200});
    let boolean = json!({"type": "boolean"});
    let mut props = serde_json::Map::new();
    let mut required: Vec<&str> = Vec::new();
    let mut add = |key: &'static str, value: Value, mandatory: bool| {
        props.insert(key.into(), value);
        if mandatory {
            required.push(key);
        }
    };
    match name {
        "get_agent_key"
        | "get_agent_key_operations"
        | "request_key_rotation"
        | "update_agent_key"
        | "delete_agent_key"
        | "list_agent_key_bindings"
        | "bind_agent_key_credential"
        | "unbind_agent_key_credential" => add("api_key_id", string.clone(), true),
        "get_channel_bot" | "update_channel_bot" | "delete_channel_bot" => {
            add("bot_id", string.clone(), true)
        }
        "delete_channel_route" => add("route_id", string.clone(), true),
        "set_service_enabled" | "delete_service" | "set_approval_mode" => {
            add("service_id", string.clone(), true)
        }
        "delete_node" => add("node_id", string.clone(), true),
        _ => {}
    }
    match name {
        "list_my_services" => {
            add("for_key", boolean.clone(), false);
            add("service_id", string.clone(), false);
        }
        "create_key_request" => {
            add("name", string.clone(), true);
            add(
                "services",
                json!({
                    "type":"array","minItems":1,"maxItems":super::assistant_key_request::MAX_SERVICES,
                    "items":{"type":"object","required":["id"],"additionalProperties":false,
                        "properties":{"id":string,"all_operations":{"type":"boolean","const":true},"read_only":{"type":"boolean","const":true},
                        "endpoint_ids":{"type":"array","minItems":1,"maxItems":256,"items":{"type":"string","minLength":1,"maxLength":256}}}}
                }),
                false,
            );
            add(
                "allowed_service_ids",
                json!({"type":"array","description":"Legacy all-operations access only. Prefer services.","minItems":1,"maxItems":super::assistant_key_request::MAX_SERVICES,"items":string}),
                false,
            );
        }
        "request_key_rotation" => {
            add(
                "state_version",
                json!({"type":"integer","minimum":0,"maximum":i64::MAX}),
                true,
            );
        }
        "update_agent_key" => {
            add("name", string.clone(), false);
            add(
                "description",
                json!({"type": "string", "maxLength": 2000}),
                false,
            );
            add(
                "platform",
                json!({"type": ["string", "null"], "maxLength": 64}),
                false,
            );
            add(
                "callback_url",
                json!({"type": ["string", "null"], "maxLength": 2048}),
                false,
            );
            for field in ["rate_limit_per_second", "rate_limit_burst"] {
                add(
                    field,
                    json!({"type": ["integer", "null"], "minimum": 1, "maximum": 1000000}),
                    false,
                );
            }
            for field in [
                "allow_all_services",
                "allow_auto_connected_services",
                "allow_all_nodes",
            ] {
                add(field, boolean.clone(), false);
            }
            for field in ["allowed_service_slugs", "allowed_node_ids"] {
                add(
                    field,
                    json!({"type": "array", "maxItems": 100, "items": string}),
                    false,
                );
            }
        }
        "bind_agent_key_credential" => {
            add("user_service_id", string.clone(), true);
            add("user_api_key_id", string.clone(), true);
        }
        "unbind_agent_key_credential" => add("binding_id", string.clone(), true),
        "update_channel_bot" => {
            add("label", string.clone(), false);
            add("app_id", string.clone(), false);
        }
        "list_channel_routes" => add("bot_id", string.clone(), false),
        "set_channel_route" => {
            add("route_id", string.clone(), false);
            add("bot_id", string.clone(), false);
            add("agent_api_key_id", string.clone(), true);
            add("platform_conversation_id", string.clone(), false);
            add(
                "platform_conversation_type",
                json!({"type": "string", "enum": ["private", "group", "channel"]}),
                false,
            );
            add("default_agent", boolean.clone(), false);
            add("allow_agent_initiated", boolean.clone(), false);
        }
        "set_service_enabled" => add("enabled", boolean, true),
        "set_approval_mode" => {
            add("approval_required", boolean, false);
            add(
                "approval_mode",
                json!({"type": "string", "enum": ["per_request", "grant"]}),
                true,
            );
        }
        _ => {}
    }
    if !read_only(name) {
        add("acknowledgement_id", string, false);
    }
    json!({"type": "object", "properties": props, "required": required, "additionalProperties": false})
}

fn description(name: &str) -> String {
    if super::assistant_cma_tools::owns(name) {
        return super::assistant_cma_tools::description(name);
    }
    let purpose = match name {
        "list_agent_keys" => {
            "List the owner's active agent keys without secrets. Excludes managed chat keys. Use the returned IDs for key settings and bindings."
        }
        "create_key_request" => {
            "Prepare a personal 90-day proxy key without nodes. Ask which services if unclear. Use list_my_services with for_key:true. Pass services with 1–8 entries, each with id and exactly one of read_only:true, endpoint_ids or all_operations:true. In endpoint_ids use exact unique operation names, inventory IDs or matching stored IDs. Never broaden read-only access. Give the owner the private link to issue and see the key once."
        }
        "request_key_rotation" => {
            "Prepare a replacement in private NyxBot chat using the exact ID and state_version from get_agent_key. Only when the owner issues it at the returned link does it replace the old key. Access and expiry stay unchanged."
        }
        "get_agent_key_operations" => {
            "Inspect an ordinary agent key's service and operation permissions. Input limits and explicit rules are counted without values."
        }
        "get_agent_key" => "Inspect an agent key's permissions and settings.",
        "update_agent_key" => {
            "Update agent key permissions, bindings scope and non-secret \
                settings. Assistant chat keys cannot be modified."
        }
        "delete_agent_key" => "Delete an agent key and revoke its credentials.",
        "list_agent_key_bindings" => "List an agent key's credential bindings without credentials.",
        "bind_agent_key_credential" => {
            "Bind an existing credential to an agent key and connected \
                service. Never enter a raw credential."
        }
        "unbind_agent_key_credential" => "Delete an agent credential binding.",
        "list_channel_adapters" => {
            "Discover implemented phone, SMS and speech profiles, their limits and credential modes, and the owner setup URL. Setup is an owner action in Settings; no calls or messages are sent."
        }
        "list_channel_bots" => {
            "List the user's channel bots and those of organizations they administer (owner: \
            personal or the org), without credentials or tokens."
        }
        "get_channel_bot" => {
            "Inspect an authorized bot's credential source/connection ID, read-only health, authenticated receive/outbound timestamps and recovery recommendation. Does not Verify, Resubscribe or send. Use channel_setup_guide for the built-in procedure; historical traffic does not prove current automatic replies."
        }
        "update_channel_bot" => {
            "Update a channel bot label or public app ID directly. Only the owner can enter credentials during secure setup."
        }
        "delete_channel_bot" => "Delete a channel bot and its routes.",
        "list_channel_routes" => {
            "List conversation-to-agent channel routes of the user's bots and their \
            administered organizations' bots (or of one bot)."
        }
        "set_channel_route" => {
            "Set a bot conversation's agent route and \
                default/agent-initiated settings. Assistant chat keys cannot be \
                route agents."
        }
        "delete_channel_route" => "Delete a channel conversation's agent route.",
        "list_my_services" => {
            "List connected services, including disabled services and is_active. In private NyxBot chat use for_key:true for eligible personal connections. Add service_id for their published operation IDs."
        }
        "set_service_enabled" => "Enable or disable a connected service without deleting it.",
        "delete_service" => "Delete a connected service and its stored credential.",
        "list_nodes" => "List credential nodes without secrets.",
        "delete_node" => "Delete a credential node and disconnect its session.",
        "list_approval_configs" => "List per-service approval settings.",
        "set_approval_mode" => "Set a connected service's approval requirement and mode.",
        "list_pending_approvals" => {
            "Check pending service requests and, in private owner chat with NyxBot, the owner's pending action card count. Report both scopes. Only the person can decide."
        }
        _ => "Unknown account tool.",
    };
    format!(
        "{purpose} {}",
        if destructive(name) {
            "Destructive: NyxID shows the user a single-use confirmation card unless their \
            access mode is Full access; retry with its acknowledgement_id."
        } else if read_only(name) {
            "Non-destructive. Read-only."
        } else {
            "Non-destructive. Depending on the user's access mode NyxID may first show a \
            single-use confirmation card; retry with its acknowledgement_id."
        }
    )
}

/// The native `nyxid` service for one thread key. NyxBot gets every account
/// tool plus the team tools; specialists get read-only account tools. Every
/// agent gets its memory tools.
pub fn virtual_service(chat: &acks::ChatAuthority) -> McpToolService {
    let mut service = account_service();
    if chat.is_orchestrator() {
        service
            .endpoints
            .extend(super::assistant_team_tools::endpoints());
    } else {
        service
            .endpoints
            .retain(|endpoint| read_only(&endpoint.name));
        service.description = Some(
            "Read the user's NyxID account (specialist: read-only, when granted) and \
            manage your memory."
                .into(),
        );
    }
    let shared = super::assistant_service_execution::is_shared_chat(chat);
    service
        .endpoints
        .extend(super::assistant_team_tools::agent_endpoints_for_chat(
            chat.is_orchestrator(),
            chat.is_orchestrator() || shared,
        ));
    if shared {
        service.endpoints.retain(|e| {
            matches!(
                e.name.as_str(),
                "remember" | "forget" | "get_agent_skills" | "skill_read" | "post_to_chat"
            )
        });
        service.endpoints.extend(
            super::assistant_team_tools::endpoints()
                .into_iter()
                .filter(|e| e.name == "list_channel_chats"),
        );
        service.description = Some("Use your private notes and explicitly allowed chats. Shared agents cannot manage either person's account.".into());
    }
    // Gated authoring is appended only by the actor-aware discovery helper.
    service.endpoints.retain(|e| {
        (super::assistant_key_request::eligible(chat)
            || !matches!(
                e.name.as_str(),
                "create_key_request" | "request_key_rotation"
            ))
            && e.name != super::assistant_skill_authoring::TOOL_NAME
            && e.name != "list_notifications"
            && (!chat.guest || e.name != "task_status")
            && (e.name != "reminder" || super::trigger_schedule::reminder::eligible(chat))
    });
    if chat.collaboration_thread {
        service.endpoints.retain(|e| {
            !chat.guest && matches!(e.name.as_str(), "get_agent_skills" | "skill_read")
        });
        service.description = Some("Read this specialist's pinned skills. Private memory and account tools are unavailable in collaboration groups.".into());
    }
    service
}

#[cfg(test)]
pub async fn virtual_service_for(
    db: &mongodb::Database,
    chat: &acks::ChatAuthority,
) -> McpToolService {
    virtual_service_with_computer(db, chat, false).await
}

pub async fn virtual_service_with_computer(
    db: &mongodb::Database,
    chat: &acks::ChatAuthority,
    computer: bool,
) -> McpToolService {
    let mut service = virtual_service(chat);
    if super::assistant_everyday::visible(db, chat)
        .await
        .unwrap_or(false)
    {
        // Chat search trims the tail at the wire budget. Among equal
        // description matches, keep these compact account schemas ahead
        // of detailed key and team schemas.
        service
            .endpoints
            .splice(..0, super::assistant_everyday::endpoints());
    }
    if super::agent_skillset_service::visible(db, chat)
        .await
        .unwrap_or(false)
    {
        service
            .endpoints
            .extend(super::assistant_team_tools::skillset_endpoint());
    }

    if let Ok((names, answer)) = Box::pin(super::guild::requester::goals::catalog(db, chat)).await {
        if answer {
            service.endpoints.splice(
                ..0,
                super::assistant_team_tools::endpoints_for(&["workspace_answer"]),
            );
        }
        service
            .endpoints
            .extend(super::assistant_team_tools::endpoints_for(&names));
    }
    if Box::pin(super::assistant_workspaces::operations::delegated::visible(
        db, chat,
    ))
    .await
    .unwrap_or(false)
    {
        service
            .endpoints
            .extend(super::assistant_team_tools::endpoints_for(&[
                "workspace_recurring",
            ]));
    }
    if Box::pin(super::assistant_workspaces::setup::visible(db, chat))
        .await
        .unwrap_or(false)
    {
        let sharing = super::guild::registration::can_draft(db, &chat.user_id)
            .await
            .unwrap_or(false);
        let cma = super::assistant_workspaces::setup::cma::visible(db, chat)
            .await
            .unwrap_or(false);
        let visible: Vec<_> = super::assistant_workspaces::setup::TOOLS
            .iter()
            .copied()
            .filter(|name| !matches!(*name, "workspace_recurring" | "workspace_answer"))
            .filter(|name| !super::assistant_workspaces::setup::cma::owns(name) || cma)
            .filter(|name| {
                computer || !matches!(*name, "workspace_computer" | "workspace_add_computer")
            })
            .filter(|name| *name != "draft_workspace_share" || sharing)
            .collect();
        let mut tools = super::assistant_team_tools::endpoints_for(&visible);
        if super::assistant_workspaces::setup::templates::visible(db, &chat.user_id).await {
            for tool in &mut tools {
                if let Some(spec) = &mut tool.request_body_schema {
                    super::assistant_workspaces::setup::templates::extend(&tool.name, spec);
                }
            }
        }
        service.endpoints.extend(tools);
    }
    if super::assistant_group_task::proposal::visible(db, chat)
        .await
        .unwrap_or(false)
    {
        service
            .endpoints
            .extend(super::assistant_team_tools::group_task_proposal_endpoint());
    }
    if super::assistant_group_task::receipt_tool_visible(db, chat)
        .await
        .unwrap_or(false)
    {
        service
            .endpoints
            .extend(super::assistant_team_tools::group_task_endpoint());
    }
    if chat.is_orchestrator()
        && !chat.guest
        && !chat.collaboration_thread
        && !super::assistant_service_execution::is_shared_chat(chat)
        && super::assistant_notification_service::enabled(db, &chat.user_id)
            .await
            .unwrap_or(false)
    {
        service.endpoints.extend(
            super::assistant_team_tools::endpoints()
                .into_iter()
                .filter(|endpoint| endpoint.name == "list_notifications"),
        );
    }
    // Owner chats (NyxBot and specialists, which draft only for themselves)
    // need this rollout lookup. A flag-store failure hides authoring alone,
    // preserving the existing tools for every caller.
    if !chat.guest
        && !chat.collaboration_thread
        && !super::assistant_service_execution::is_shared_chat(chat)
        && super::assistant_skill_authoring::enabled(db, &chat.user_id)
            .await
            .unwrap_or(false)
    {
        service.endpoints.extend(
            super::assistant_team_tools::endpoints()
                .into_iter()
                .filter(|e| e.name == super::assistant_skill_authoring::TOOL_NAME),
        );
    }
    if super::assistant_cma_tools::chat_eligible(db, chat)
        .await
        .unwrap_or(false)
    {
        service
            .endpoints
            .extend(
                super::assistant_cma_tools::NAMES
                    .iter()
                    .map(|name| McpToolEndpoint {
                        endpoint_id: format!("nyxid__{name}"),
                        name: (*name).into(),
                        description: Some(description(name)),
                        method: "POST".into(),
                        request_content_type: Some("application/json".into()),
                        request_body_required: true,
                        request_body_schema: Some(schema(name)),
                        ..Default::default()
                    }),
            );
    }
    // NYX template outlines (`assistant:skill-runs`, default off). A flag-store
    // failure keeps today's skill tools unchanged.
    if !chat.guest
        && Box::pin(super::skill_outline::enabled(db, &chat.user_id))
            .await
            .unwrap_or(false)
    {
        super::skill_outline::extend_tools(&mut service.endpoints);
    }
    service
}

fn account_service() -> McpToolService {
    McpToolService {
        checks_app_access: false,
        workspace_destinations_pending: false,
        service_id: "nyxid".into(),
        service_name: "NyxID account".into(),
        service_slug: "nyxid".into(),
        description: Some("Manage your NyxID account and your NyxBot team.".into()),
        service_category: "internal".into(),
        source: McpToolSource::Internal,
        executable: true,
        is_generic_proxy: false,
        invalid_openapi_contract: false,
        recommended_skills: Vec::new(),
        recommended_skill_refs: None,
        skills_revision: None,
        proxy_operation_policy: None,
        durable_endpoint_metadata: Default::default(),
        endpoints: TOOL_NAMES
            .iter()
            .filter(|name| !super::assistant_cma_tools::owns(name))
            .map(|name| McpToolEndpoint {
                attachment_input: None,
                async_operation: None,
                endpoint_id: format!("nyxid__{name}"),
                name: (*name).into(),
                description: Some(description(name)),
                method: "POST".into(),
                request_content_type: Some("application/json".into()),
                request_body_required: true,
                request_body_schema: Some(schema(name)),
                ..Default::default()
            })
            .collect(),
    }
}

fn matches_schema(value: &Value, schema: &Value) -> bool {
    if schema["type"] == "object" {
        return super::assistant_team_tools::matches_spec(value, schema);
    }
    if let Some(values) = schema["enum"].as_array()
        && !values.contains(value)
    {
        return false;
    }
    let matches_type = |kind: &str| match kind {
        "null" => value.is_null(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.as_u64().is_some(),
        "array" => value.is_array(),
        _ => false,
    };
    let valid_type = schema["type"]
        .as_str()
        .map(matches_type)
        .unwrap_or_else(|| {
            schema["type"]
                .as_array()
                .is_some_and(|types| types.iter().any(|t| t.as_str().is_some_and(matches_type)))
        });
    if !valid_type {
        return false;
    }
    if let Some(text) = value.as_str() {
        let len = text.chars().count() as u64;
        if schema["minLength"].as_u64().is_some_and(|min| len < min)
            || schema["maxLength"].as_u64().is_some_and(|max| len > max)
        {
            return false;
        }
    }
    if let Some(number) = value.as_u64()
        && (schema["minimum"].as_u64().is_some_and(|min| number < min)
            || schema["maximum"].as_u64().is_some_and(|max| number > max))
    {
        return false;
    }
    if let Some(array) = value.as_array() {
        return array.len() <= schema["maxItems"].as_u64().unwrap_or(100) as usize
            && array.iter().all(|v| matches_schema(v, &schema["items"]));
    }
    true
}

pub(crate) fn validate_arguments(name: &str, args: &Value) -> Result<(), ArgumentError> {
    if !TOOL_NAMES.contains(&name) {
        return Err(AppError::NotFound("Account tool not found".into()).into());
    }
    if name == "create_key_request" {
        super::assistant_key_request::validate_choices(args)?;
    }
    if name == "list_my_services" && args.get("service_id").is_some() && args["for_key"] != true {
        return Err(
            AppError::ValidationError("Use for_key:true to list key operations.".into()).into(),
        );
    }
    let schema = schema(name);
    let valid = args.as_object().is_some_and(|args| {
        args.iter().all(|(key, value)| {
            schema["properties"]
                .get(key)
                .is_some_and(|s| matches_schema(value, s))
        }) && schema["required"].as_array().is_some_and(|fields| {
            fields
                .iter()
                .all(|field| args.contains_key(field.as_str().unwrap_or_default()))
        })
    });
    if !valid {
        return Err(ArgumentError::Shape(
            "Invalid account tool arguments".into(),
        ));
    }
    Ok(())
}

pub struct AccountTools<'a> {
    pub db: &'a Database,
    pub keys: &'a EncryptionKeys,
    pub http: &'a reqwest::Client,
    pub config: &'a AppConfig,
    pub jwt_keys: &'a crate::crypto::jwt::JwtKeys,
    pub token_exchange_cache: &'a Arc<TokenExchangeCache>,
    pub node_dispatch: &'a NodeDispatch,
}

pub struct ToolResult {
    pub value: Value,
    pub is_error: bool,
    /// A new permission request routed to the orchestrator, for notification.
    pub permission_request:
        Option<crate::models::assistant_acknowledgement::AssistantAcknowledgement>,
}
impl std::fmt::Debug for ToolResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccountToolResult { [REDACTED] }")
    }
}

pub fn error_result(error: AppError) -> ToolResult {
    error_result_inner(error, None, "")
}

pub fn error_result_for(
    error: AppError,
    chat: Option<&acks::ChatAuthority>,
    frontend: &str,
) -> ToolResult {
    let mut result = error_result_inner(error, chat, frontend);
    result.value = super::assistant_access_policy::with_frontend(result.value, frontend);
    result
}

/// Content-free memory diagnostics without changing the underlying error class.
pub(crate) fn memory_error_result_for(
    error: AppError,
    chat: Option<&acks::ChatAuthority>,
    frontend: &str,
) -> ToolResult {
    let reason = crate::errors::memory_write::MemoryWriteReason::from_error(&error);
    let mut result = error_result_for(error, chat, frontend);
    result.value["message"] = json!(reason.message());
    result.value["details"] = json!({"reason": reason, "category": reason.category()});
    result
}

fn error_result_inner(
    error: AppError,
    chat: Option<&acks::ChatAuthority>,
    frontend: &str,
) -> ToolResult {
    let body = error.response_body();
    let message = match error {
        AppError::AssistantMissingAccess(value) | AppError::AssistantActionRefusal(value) => {
            return ToolResult {
                permission_request: None,
                is_error: true,
                value: *value,
            };
        }
        AppError::MachinePermissionRevoked => {
            let mut value = json!({"error": body.error, "error_code": body.error_code,
                "message": body.message});
            if let Some(chat) = chat {
                value["instructions"] = json!(
                    super::assistant_access_policy::machine_permission_guidance(chat, frontend)
                );
            }
            return ToolResult {
                permission_request: None,
                is_error: true,
                value,
            };
        }
        AppError::SkillPublication(failure) => {
            let instructions = match failure.reason {
                "verify_failed" => {
                    "Report that setup is incomplete. The skill was not attached because NyxID could not verify it. Give the recovery step. Do not draft or publish again."
                }
                "publication_ambiguous" => {
                    "Report that setup is incomplete and the save was not confirmed. Give the recovery step. Do not draft again or guess a cause."
                }
                _ => {
                    "Report that setup is incomplete and the skill was not saved. Give the reported reason and recovery step. Do not guess a cause."
                }
            };
            return ToolResult {
                permission_request: None,
                is_error: true,
                value: json!({"error": body.error, "error_code": body.error_code,
                    "message": body.message, "details": body.details, "instructions": instructions}),
            };
        }
        AppError::OperationScope { .. }
        | AppError::SkillDraftValidation(_)
        | AppError::MemoryWrite(_)
        | AppError::SkillRead(_) => {
            return ToolResult {
                permission_request: None,
                is_error: true,
                value: json!({"error": body.error, "error_code": body.error_code,
                    "message": body.message, "details": body.details}),
            };
        }
        AppError::NotFound(_) | AppError::NodeNotFound(_) | AppError::ChannelBotNotFound(_) => {
            "Resource not found."
        }
        // Validation messages are written for the caller: the agent needs
        // them to fix its request or tell the user what cannot be done.
        AppError::ValidationError(message) => {
            let message: String = message.chars().take(VALIDATION_MESSAGE_CHARS).collect();
            return ToolResult {
                permission_request: None,
                is_error: true,
                value: json!({"error": body.error, "error_code": body.error_code,
                    "message": message}),
            };
        }
        AppError::Forbidden(message) if message.starts_with("access_request_denied:") => {
            return ToolResult {
                permission_request: None,
                is_error: true,
                value: super::assistant_acknowledgement_service::access_request_denied(),
            };
        }

        AppError::ForbiddenWithGuidance { message, guidance }
            if matches!(
                guidance.as_ref(),
                crate::errors::access_denial::AccessDenial::OrganizationAgentChannelUnsupported { .. }
            ) =>
        {
            return ToolResult {
                permission_request: None,
                is_error: true,
                value: if message
                    == crate::errors::access_denial::ORGANIZATION_AGENT_CHANNEL_DISABLED_MESSAGE
                {
                    super::assistant_acknowledgement_service::organization_agent_channel_disabled_refusal()
                } else {
                    super::assistant_acknowledgement_service::organization_agent_channel_refusal()
                },
            };
        }
        // Forbidden messages are authored for this same principal and tell
        // the agent how to correct its request or report the refusal. Guided
        // denials keep their metadata HTTP-only, so guided and plain denials
        // have the same assistant shape.
        AppError::Forbidden(message) | AppError::ForbiddenWithGuidance { message, .. } => {
            let message: String = message.chars().take(300).collect();
            return ToolResult {
                permission_request: None,
                is_error: true,
                value: json!({"error": body.error, "error_code": body.error_code,
                    "message": message}),
            };
        }
        AppError::Unauthorized(_) if chat.is_some_and(|chat| chat.execution_voice_task) => {
            "Authentication failed for this tool call."
        }
        AppError::Conflict(_) if chat.is_some_and(|chat| chat.execution_voice_task) => {
            "The resource state conflicts with this tool call."
        }
        AppError::Unauthorized(_) => {
            "This operation requires a conversation key and human acknowledgement."
        }
        AppError::Conflict(_) => {
            "The resource changed. Inspect it and request a new acknowledgement."
        }
        AppError::AssistantModelUnavailable => {
            "Model unavailable. Choose an available model and grant the specialist its exact connection or platform offering."
        }
        AppError::AssistantAttachmentExpired
        | AppError::ApprovalUnsupported
        | AppError::MachineFileNotFound
        | AppError::SecureBrowserScreenshotRefused => body.message.as_str(),
        _ => {
            "The account operation could not be confirmed. Check the current state with a permitted read before reporting the result. Do not repeat an uncertain change."
        }
    };
    ToolResult {
        permission_request: None,
        is_error: true,
        value: json!({"error": body.error, "error_code": body.error_code, "message": message}),
    }
}

fn text<'a>(args: &'a Value, key: &str) -> &'a str {
    args[key].as_str().unwrap_or_default()
}
fn short(value: &str) -> String {
    value.chars().take(200).collect()
}
fn bounded_list(mut items: Vec<Value>) -> Value {
    let total = items.len();
    items.truncate(MAX_ITEMS);
    while serde_json::to_vec(&items).is_ok_and(|bytes| bytes.len() > MAX_RESULT_BYTES) {
        items.pop();
    }
    json!({"items": items, "total": total, "truncated": total > items.len()})
}
fn key_view(key: &ApiKey) -> Value {
    json!({"id": key.id, "state_version":key.state_version, "expires_at":key.expires_at, "name": short(&key.name), "key_prefix": key.key_prefix,
        "platform": key.platform, "description": key.description.as_deref().map(short),
        "scopes": key.scopes, "allow_all_services": key.allow_all_services,
        "allow_auto_connected_services": key.allow_auto_connected_services,
        "allow_all_nodes": key.allow_all_nodes,
        "allowed_service_ids": key.allowed_service_ids.iter().take(100).collect::<Vec<_>>(),
        "allowed_node_ids": key.allowed_node_ids.iter().take(100).collect::<Vec<_>>(),
        "rate_limit_per_second": key.rate_limit_per_second, "rate_limit_burst": key.rate_limit_burst,
        "has_callback_url": key.callback_url.is_some(), "is_active": key.is_active})
}
fn bot_view(bot: &ChannelBot) -> Value {
    json!({"id": bot.id, "label": short(&bot.label), "platform": bot.platform,
        "is_active": bot.is_active, "status": bot.status, "webhook_registered": bot.webhook_registered})
}
/// A bot with who owns it: `personal`, or the organization's id and name.
fn owned_bot_view(
    bot: &ChannelBot,
    user: &str,
    orgs: &std::collections::HashMap<String, String>,
) -> Value {
    let mut view = bot_view(bot);
    view["owner"] = if bot.user_id == user {
        json!({"type": "personal"})
    } else {
        json!({"type": "org", "org_id": bot.user_id, "org_name": orgs.get(&bot.user_id)})
    };
    view
}
fn route_view(row: &ChannelConversation) -> Value {
    json!({"id": row.id, "channel_bot_id": row.channel_bot_id,
        "platform": row.platform, "platform_conversation_id": short(&row.platform_conversation_id),
        "agent_api_key_id": row.agent_api_key_id, "default_agent": row.default_agent,
        "allow_agent_initiated": row.allow_agent_initiated, "is_active": row.is_active})
}

impl AccountTools<'_> {
    pub async fn execute(&self, auth: &AuthUser, tool_name: &str, args: &Value) -> ToolResult {
        let user = auth.user_id.to_string();
        let chat = if let Some(chat) = auth.assistant_chat.as_deref() {
            Ok(Some(chat.clone()))
        } else if auth.auth_method == AuthMethod::ApiKey {
            Box::pin(acks::chat_for_key_version(
                self.db,
                &user,
                auth.api_key_id.as_deref(),
                auth.thread_key_version(),
                auth.org_agent_access.as_ref(),
            ))
            .await
        } else {
            Ok(None)
        };
        let role = chat
            .as_ref()
            .ok()
            .and_then(|chat| chat.as_ref())
            .map(|chat| chat.role);
        let conversation_id = chat
            .as_ref()
            .ok()
            .and_then(|chat| chat.as_ref())
            .map(|chat| chat.conversation_id.clone());
        let result = match chat {
            Ok(Some(chat)) => Box::pin(self.execute_authorized(&chat, auth, tool_name, args)).await,
            Ok(None) => Ok(ToolResult {
                permission_request: None,
                is_error: true,
                value: json!({
                    "error": "forbidden",
                    "error_code": 1002,
                    "message": "This operation requires a conversation key and human acknowledgement."
                }),
            }),
            Err(error) => Err(error),
        };
        let mut result = result.unwrap_or_else(error_result);
        result.value =
            super::assistant_access_policy::with_frontend(result.value, &self.config.frontend_url);
        // Never audit arguments, output, URLs, names or raw service-layer errors.
        let actor = audit_service::AuditActor::from_auth_user(auth);
        let target = ["api_key_id", "bot_id", "route_id", "service_id", "node_id"]
            .iter()
            .find_map(|field| args[*field].as_str())
            .filter(|id| UuidSafe::valid(id));
        let acknowledgement = args["acknowledgement_id"]
            .as_str()
            .filter(|id| UuidSafe::valid(id));
        let _ = audit_service::log_actor_event(
            self.db.clone(),
            &actor,
            "assistant_account_tool_call",
            Some(
                json!({"api_key_id": auth.api_key_id, "conversation_id": conversation_id,
                "tool_name": if tool_name.strip_prefix("nyxid__")
                    .is_some_and(|name| TOOL_NAMES.contains(&name)) {
                    tool_name
                } else {
                    "unknown"
                },
                "role": role,
                "target_id": target,
                "outcome": if result.is_error {"refused"} else {"success"},
                "acknowledgement_id": acknowledgement}),
            ),
        )
        .await;
        result
    }

    async fn execute_authorized(
        &self,
        chat: &acks::ChatAuthority,
        auth: &AuthUser,
        tool_name: &str,
        args: &Value,
    ) -> AppResult<ToolResult> {
        let name = tool_name.strip_prefix("nyxid__").unwrap_or_default();
        if let Err(error) = validate_arguments(name, args) {
            if let ArgumentError::Specific(error) = error {
                return Err(error);
            }
            if chat.guest || chat.workspace_report() || chat.channel_guest.is_some() {
                return Err(error.explain(args, None));
            }
            let catalog = Box::pin(virtual_service_with_computer(self.db, chat, false)).await;
            let offered = super::assistant_team_tools::offered_schema(catalog, name);
            return Err(error.explain(args, offered.as_ref()));
        }
        super::assistant_nyxagent::require_enabled(self.db, &chat.user_id).await?;
        if super::assistant_cma_tools::owns(name) {
            return super::assistant_cma_tools::execute(self, chat, name, args).await;
        }
        if !chat.is_orchestrator() && !read_only(name) {
            return Ok(ToolResult {
                permission_request: None,
                is_error: true,
                value: json!({
                    "error": "orchestrator_only",
                    "instructions": "Only the orchestrator can change or delete account \
                        resources. Report what should change in your reply instead.",
                }),
            });
        }
        if let Some((refusal, request)) = acks::account_gate(self.db, chat).await? {
            return Ok(ToolResult {
                value: refusal,
                is_error: true,
                permission_request: request,
            });
        }
        if name == "list_my_services"
            && args["for_key"] == true
            && !super::assistant_key_request::eligible(chat)
        {
            return Err(AppError::Forbidden("Use a private NyxBot chat.".into()));
        }
        // One card answers every reason to confirm (webhook policy and the
        // governing access mode) and is consumed exactly once.
        let facts = acks::ActionFacts::of(acks::classify_owner_action(tool_name, args));
        let gate = acks::confirmation_needed(self.db, chat, facts, false).await?;
        let request = Box::pin(super::assistant_key_request::prepare(
            self.db,
            self.node_dispatch.local_manager(),
            chat,
            name,
            args,
            gate,
        ))
        .await?;
        let args = request.as_ref().map_or(args, |p| &p.arguments);
        let mut presentation = None;
        let summary = if let Some(plan) = &request {
            Some(plan.summary.clone())
        } else if gate != acks::Gate::Proceed {
            let card = Box::pin(self.account_card(&chat.user_id, name, args)).await?;
            let summary = super::assistant_card_text::summary(&card);
            presentation = Some(card);
            Some(summary)
        } else {
            None
        };
        if let Some(need) = gate.ask() {
            // Resolve ownership and a human-readable summary before requesting
            // authority, preserving not-found refusals and key restrictions.
            let summary = summary.as_deref().unwrap_or_default();
            let refusal = if let Some(card) = &presentation {
                Box::pin(acks::confirm_presented(
                    self.db, chat, tool_name, args, &need, summary, card,
                ))
                .await?
            } else {
                acks::confirm_action(self.db, chat, tool_name, args, &need, summary).await?
            };
            if let Some(refusal) = refusal {
                return Ok(ToolResult {
                    permission_request: None,
                    value: refusal,
                    is_error: true,
                });
            }
        }
        let mut automatic = gate.auto_allowed();
        if request.is_some()
            && automatic.is_some()
            && let Some(id) = args["acknowledgement_id"].as_str()
        {
            // Explicit approval stays exact across a switch to Full access.
            if !Box::pin(acks::consume_action(self.db, chat, id, tool_name, args)).await? {
                return Ok(ToolResult {
                    permission_request: None,
                    value: json!({"error":"acknowledgement_invalid","message":"No usable confirmation exists for this exact key request."}),
                    is_error: true,
                });
            }
            automatic = None;
        }
        let value = if let Some(plan) = &request {
            Box::pin(plan.reserve(self.db, chat, &self.config.frontend_url)).await?
        } else {
            self.dispatch(chat, auth, name, args).await?
        };
        if let Some(auto) = automatic {
            acks::record_auto_allowed(
                self.db,
                chat,
                tool_name,
                args,
                &auto,
                summary.as_deref().unwrap_or_default(),
            )
            .await;
        }
        Ok(ToolResult {
            permission_request: None,
            value,
            is_error: false,
        })
    }

    async fn mutable_key(&self, user: &str, id: &str) -> AppResult<ApiKey> {
        let key = key_service::get_api_key(self.db, user, id).await?;
        if key.platform.as_deref() == Some(ASSISTANT_PLATFORM)
            || acks::chat_for_authenticated_key(self.db, &key, None)
                .await?
                .is_some()
        {
            return Err(AppError::ValidationError(
                "Assistant chat keys cannot be modified by chat tools".into(),
            ));
        }
        Ok(key)
    }

    async fn own_route(&self, user: &str, id: &str) -> AppResult<ChannelConversation> {
        self.db
            .collection::<ChannelConversation>(crate::models::channel_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id": id, "user_id": user, "is_active": true})
            .await?
            .ok_or_else(|| AppError::NotFound("Channel route not found".into()))
    }

    /// Whether `user` manages resources of `owner`: themselves, or an
    /// organization they administer (the rule for managing org channel bots).
    async fn manages(&self, user: &str, owner: &str) -> AppResult<bool> {
        if user == owner {
            return Ok(true);
        }
        Ok(matches!(
            crate::services::org_service::resolve_owner_access(self.db, user, owner).await?,
            crate::services::org_service::OwnerAccess::AsOrgAdmin { .. }
        ))
    }

    /// A channel bot the user manages: theirs or an administered org's.
    async fn managed_bot(&self, user: &str, id: &str) -> AppResult<ChannelBot> {
        let bot = channel_bot_service::get_bot(self.db, id).await?;
        if self.manages(user, &bot.user_id).await? {
            Ok(bot)
        } else {
            Err(AppError::ChannelBotNotFound(id.to_string()))
        }
    }

    /// An active route the user manages: theirs or an administered org's.
    async fn managed_route(&self, user: &str, id: &str) -> AppResult<ChannelConversation> {
        let route = self
            .db
            .collection::<ChannelConversation>(crate::models::channel_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id": id, "is_active": true})
            .await?
            .ok_or_else(|| AppError::NotFound("Channel route not found".into()))?;
        if self.manages(user, &route.user_id).await? {
            Ok(route)
        } else {
            Err(AppError::NotFound("Channel route not found".into()))
        }
    }

    /// "organization X's " for an org-owned resource, else nothing: a
    /// confirmation card must say when it touches a shared org resource.
    async fn org_prefix(&self, user: &str, owner: &str) -> AppResult<String> {
        if owner == user {
            return Ok(String::new());
        }
        let names = self.org_names(user, [owner.to_owned()]).await?;
        Ok(format!(
            "organization '{}' ",
            names
                .get(owner)
                .map(|s| super::assistant_card_text::label(s))
                .unwrap_or_else(|| "Unavailable".to_owned())
        ))
    }

    /// Names of the organizations among `owner_ids` (other than `user`).
    async fn org_names(
        &self,
        user: &str,
        owner_ids: impl IntoIterator<Item = String>,
    ) -> AppResult<std::collections::HashMap<String, String>> {
        use futures::TryStreamExt;
        let ids: Vec<String> = owner_ids
            .into_iter()
            .filter(|id| id != user)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        if ids.is_empty() {
            return Ok(Default::default());
        }
        let orgs: Vec<crate::models::user::User> = self
            .db
            .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .find(doc! {"_id": {"$in": ids}, "user_type": "org"})
            .await?
            .try_collect()
            .await?;
        Ok(orgs
            .into_iter()
            .map(|org| {
                let name = org
                    .display_name
                    .clone()
                    .or(org.slug.clone())
                    .unwrap_or_else(|| org.id.clone());
                (org.id, short(&name))
            })
            .collect())
    }

    #[cfg(test)]
    pub(crate) async fn action_summary(
        &self,
        user: &str,
        name: &str,
        args: &Value,
    ) -> AppResult<String> {
        Ok(super::assistant_card_text::summary(
            &self.account_card(user, name, args).await?,
        ))
    }

    async fn account_card(
        &self,
        user: &str,
        name: &str,
        args: &Value,
    ) -> AppResult<crate::models::assistant_acknowledgement::CardPresentation> {
        use super::assistant_card_text::{self as display, label, line};
        let mut card = display::identifiers(&format!("nyxid__{name}"), args);
        let names = if args["acknowledgement_id"].is_string() {
            display::Names::default()
        } else {
            Box::pin(display::Names::load(self.db, user, args)).await?
        };
        names.remember(&mut card);
        let mut lines = vec![];
        let title = match name {
            "delete_agent_key"
            | "update_agent_key"
            | "bind_agent_key_credential"
            | "unbind_agent_key_credential" => {
                let key = self.mutable_key(user, text(args, "api_key_id")).await?;
                let title = match name {
                    "delete_agent_key" => "Delete agent key {{name}}",
                    "update_agent_key" => {
                        if let Some(value) = args["name"].as_str() {
                            lines.push(line("Change the name to {{name}}", label(value), ""));
                        }
                        for (field, template) in [
                            ("description", "Change the description"),
                            ("platform", "Change the platform"),
                            ("callback_url", "Change the callback address"),
                            ("rate_limit_per_second", "Change requests per second"),
                            ("rate_limit_burst", "Change the burst limit"),
                            (
                                "allowed_service_slugs",
                                "Replace the list of allowed services",
                            ),
                            ("allowed_node_ids", "Replace the list of allowed machines"),
                        ] {
                            if args.get(field).is_some() {
                                lines.push(line(template, "", ""));
                            }
                        }
                        for (field, yes, no) in [
                            (
                                "allow_all_services",
                                "Allow all services",
                                "Limit service access",
                            ),
                            (
                                "allow_all_nodes",
                                "Allow all machines",
                                "Limit machine access",
                            ),
                            (
                                "allow_auto_connected_services",
                                "Allow automatically connected services",
                                "Block automatically connected services",
                            ),
                        ] {
                            if let Some(v) = args[field].as_bool() {
                                lines.push(line(if v { yes } else { no }, "", ""));
                            }
                        }
                        for (field, kind, template) in [
                            ("allowed_service_slugs", "service", "Service · {{name}}"),
                            ("allowed_node_ids", "machine", "Machine · {{name}}"),
                        ] {
                            for id in args[field]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .take(100)
                            {
                                lines.push(line(
                                    template,
                                    names.get(kind, id).unwrap_or("Unavailable"),
                                    "",
                                ));
                            }
                        }
                        "Change agent key {{name}}"
                    }
                    "bind_agent_key_credential" => {
                        let service = user_service_service::get_user_service(
                            self.db,
                            user,
                            text(args, "user_service_id"),
                        )
                        .await?;
                        lines.push(line(
                            "Credential · {{name}}",
                            names
                                .get("credential", text(args, "user_api_key_id"))
                                .unwrap_or("Unavailable"),
                            "",
                        ));
                        lines.push(line(
                            "Service · {{name}}",
                            names.get("service", &service.id).unwrap_or("Unavailable"),
                            "",
                        ));
                        "Give agent key {{name}} a credential"
                    }
                    _ => {
                        agent_binding_service::get_binding(
                            self.db,
                            user,
                            &key.id,
                            text(args, "binding_id"),
                        )
                        .await?;
                        "Remove a credential from agent key {{name}}"
                    }
                };
                line(title, label(&key.name), "")
            }
            "update_channel_bot" | "delete_channel_bot" => {
                let bot = self.managed_bot(user, text(args, "bot_id")).await?;
                let org = self.org_prefix(user, &bot.user_id).await?;
                if !org.is_empty() {
                    lines.push(line("{{name}}", org.trim(), ""));
                }
                if name == "delete_channel_bot" {
                    if super::channel_adapters::meta::is_meta(&bot.platform)
                        && bot.credential_source != "platform"
                    {
                        lines.push(line("After unsubscribe, NyxID erases this inbox's guest conversations, message records and delivery history.","",""));
                    }
                    line(
                        "Delete channel bot {{name}} and all its routes",
                        label(&bot.label),
                        "",
                    )
                } else {
                    if let Some(value) = args["label"].as_str() {
                        lines.push(line("Change the name to {{name}}", label(value), ""));
                    }
                    if args.get("app_id").is_some() {
                        lines.push(line("Change the linked app", "", ""));
                    }
                    line("Update channel bot {{name}}", label(&bot.label), "")
                }
            }
            "set_channel_route" => {
                let key = self
                    .mutable_key(user, text(args, "agent_api_key_id"))
                    .await?;
                if let Some(id) = args["route_id"].as_str() {
                    let route = self.own_route(user, id).await?;
                    display::add_id(&mut card, &route.platform_conversation_id);
                    line(
                        "Send the selected chat to agent key {{name}}",
                        label(&key.name),
                        "",
                    )
                } else {
                    let bot =
                        channel_bot_service::get_bot_for_user(self.db, text(args, "bot_id"), user)
                            .await?;
                    let template = if args["platform_conversation_id"].is_string() {
                        "Send the selected chat to agent key {{name}}"
                    } else {
                        "Send every chat to agent key {{name}}"
                    };
                    lines.push(line("Bot · {{name}}", label(&bot.label), ""));
                    line(template, label(&key.name), "")
                }
            }
            "delete_channel_route" => {
                let route = self.managed_route(user, text(args, "route_id")).await?;
                display::add_id(&mut card, &route.platform_conversation_id);
                let org = self.org_prefix(user, &route.user_id).await?;
                if !org.is_empty() {
                    lines.push(line("{{name}}", org.trim(), ""));
                }
                line("Stop forwarding the selected chat", "", "")
            }
            "set_service_enabled" | "delete_service" | "set_approval_mode" => {
                let service =
                    user_service_service::get_user_service(self.db, user, text(args, "service_id"))
                        .await?;
                let template = match name {
                    "delete_service" => "Delete connected service {{name}}",
                    "set_service_enabled" if args["enabled"] == false => {
                        "Disable connected service {{name}}"
                    }
                    "set_service_enabled" => "Enable connected service {{name}}",
                    _ => {
                        if let Some(required) = args["approval_required"].as_bool() {
                            lines.push(line(
                                if required {
                                    "Require approval"
                                } else {
                                    "Do not require approval"
                                },
                                "",
                                "",
                            ));
                        }
                        match text(args, "approval_mode") {
                            "grant" => "Approve {{name}} for a period of time",
                            "per_request" => "Ask for each request to {{name}}",
                            _ => "Change approvals for {{name}}",
                        }
                    }
                };
                line(
                    template,
                    names.get("service", &service.id).unwrap_or("Unavailable"),
                    "",
                )
            }
            "delete_node" => {
                let node = node_service::get_node(self.db, user, text(args, "node_id")).await?;
                line("Delete machine {{name}}", label(&node.name), "")
            }
            _ => return Err(AppError::NotFound("Account tool not found".into())),
        };
        card.lines.push(title);
        card.lines.extend(lines);
        Ok(card)
    }

    // Provisioning and channel lifecycle futures must not share a poll frame
    // with every native account tool, even when the dispatcher itself is boxed.
    fn dispatch<'a>(
        &'a self,
        chat: &'a acks::ChatAuthority,
        auth: &'a AuthUser,
        name: &'a str,
        args: &'a Value,
    ) -> futures::future::BoxFuture<'a, AppResult<Value>> {
        let user = chat.user_id.as_str();
        match name {
            "list_agent_keys"
            | "get_agent_key_operations"
            | "get_agent_key"
            | "update_agent_key"
            | "delete_agent_key"
            | "list_agent_key_bindings"
            | "bind_agent_key_credential"
            | "unbind_agent_key_credential" => Box::pin(self.dispatch_keys(user, name, args)),
            "list_channel_adapters"
            | "list_channel_bots"
            | "get_channel_bot"
            | "update_channel_bot"
            | "delete_channel_bot"
            | "list_channel_routes"
            | "set_channel_route"
            | "delete_channel_route" => Box::pin(self.dispatch_channels(user, name, args)),
            "list_my_services" | "set_service_enabled" | "delete_service" => {
                Box::pin(self.dispatch_services(user, auth, name, args))
            }
            "list_nodes" | "delete_node" => Box::pin(self.dispatch_nodes(chat, auth, name, args)),
            "list_approval_configs" | "set_approval_mode" | "list_pending_approvals" => {
                Box::pin(self.dispatch_approvals(chat, auth, name, args))
            }
            _ => Box::pin(async { Err(AppError::NotFound("Account tool not found".into())) }),
        }
    }

    async fn dispatch_keys(&self, user: &str, name: &str, args: &Value) -> AppResult<Value> {
        match name {
            "list_agent_keys" => Ok(bounded_list(
                key_service::list_api_keys(self.db, user)
                    .await?
                    .iter()
                    .filter(|key| key.platform.as_deref() != Some(ASSISTANT_PLATFORM))
                    .map(key_view)
                    .collect(),
            )),
            "get_agent_key_operations" => {
                let key = super::assistant_key_request::ordinary_key(
                    self.db,
                    user,
                    text(args, "api_key_id"),
                )
                .await?;
                let rows = Box::pin(super::agent_operation_scope_service::key_options(
                    self.db, user, &key.id,
                ))
                .await?;
                let permissions = rows.into_iter().map(|row| {
                    json!({
                        "service_id": row.service_id,
                        "service": short(&row.service_slug),
                        "all_operations": row.all_operations,
                        "explicit_rule_count": row.rules.len(),
                        "input_limit_count": row.inputs.len(),
                        "selected_count": row.endpoint_ids.len(),
                        "selected_endpoint_ids": row.endpoint_ids.iter().take(MAX_ITEMS).collect::<Vec<_>>(),
                        "selected_truncated": row.endpoint_ids.len() > MAX_ITEMS,
                    })
                });
                Ok(bounded_list(permissions.collect()))
            }
            "get_agent_key" => Ok(key_view(
                &key_service::get_api_key(self.db, user, text(args, "api_key_id")).await?,
            )),
            "update_agent_key" => {
                let key = self.mutable_key(user, text(args, "api_key_id")).await?;
                // A normal key cannot be relabelled as an assistant key by these tools.
                if args["platform"].as_str() == Some(ASSISTANT_PLATFORM) {
                    return Err(AppError::ValidationError(
                        "Assistant platform is managed by chat".into(),
                    ));
                }
                let mut service_ids = Vec::new();
                if let Some(slugs) = args["allowed_service_slugs"].as_array() {
                    for slug in slugs {
                        let service = user_service_service::find_by_slug(
                            self.db,
                            user,
                            slug.as_str().unwrap_or_default(),
                        )
                        .await?
                        .ok_or_else(|| AppError::NotFound("Connected service not found".into()))?;
                        service_ids.push(service.id);
                    }
                }
                let node_ids: Option<Vec<String>> =
                    args["allowed_node_ids"].as_array().map(|ids| {
                        ids.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    });
                let updated = key_service::update_api_key_scope_with_expected_state_version(
                    self.db,
                    user,
                    Some(user),
                    &key.id,
                    args["name"].as_str(),
                    args["description"].as_str(),
                    None,
                    args.get("allowed_service_slugs")
                        .map(|_| service_ids.as_slice()),
                    node_ids.as_deref(),
                    args["allow_all_services"].as_bool(),
                    args["allow_auto_connected_services"].as_bool(),
                    args["allow_all_nodes"].as_bool(),
                    args.get("rate_limit_per_second")
                        .map(|v| v.as_u64().map(|n| n as u32)),
                    args.get("rate_limit_burst")
                        .map(|v| v.as_u64().map(|n| n as u32)),
                    args.get("platform").map(Value::as_str),
                    args.get("callback_url").map(Value::as_str),
                    None,
                    Some(key.state_version),
                )
                .await?;
                Ok(key_view(&updated))
            }
            "delete_agent_key" => {
                let key = self.mutable_key(user, text(args, "api_key_id")).await?;
                key_service::delete_api_key(self.db, user, &key.id).await?;
                Ok(json!({"deleted": true}))
            }
            "list_agent_key_bindings" => {
                let bindings =
                    agent_binding_service::list_bindings(self.db, user, text(args, "api_key_id"))
                        .await?;
                Ok(bounded_list(
                    bindings
                        .iter()
                        .map(|b| {
                            json!({"id": b.id,
                    "user_service_id": b.user_service_id, "user_api_key_id": b.user_api_key_id})
                        })
                        .collect(),
                ))
            }
            "bind_agent_key_credential" => {
                let key = self.mutable_key(user, text(args, "api_key_id")).await?;
                let binding = agent_binding_service::create_binding_with_scope_authorization(
                    self.db,
                    user,
                    Some(user),
                    &key.id,
                    text(args, "user_service_id"),
                    text(args, "user_api_key_id"),
                )
                .await?;
                Ok(json!({
                    "id": binding.id,
                    "user_service_id": binding.user_service_id,
                    "user_api_key_id": binding.user_api_key_id,
                }))
            }
            "unbind_agent_key_credential" => {
                let key = self.mutable_key(user, text(args, "api_key_id")).await?;
                agent_binding_service::delete_binding_with_scope_authorization(
                    self.db,
                    user,
                    Some(user),
                    &key.id,
                    text(args, "binding_id"),
                )
                .await?;
                Ok(json!({"deleted": true}))
            }
            _ => Err(AppError::NotFound("Account tool not found".into())),
        }
    }

    async fn dispatch_channels(&self, user: &str, name: &str, args: &Value) -> AppResult<Value> {
        match name {
            "list_channel_adapters" => {
                let enabled = super::feature_flag_service::personal_flag_enabled(
                    self.db,
                    user,
                    super::feature_flag_service::NYXBOT_ADAPTERS_FLAG_KEY,
                )
                .await?;
                let adapters: Vec<_> =
                    channel_adapters::registered_interfaces(self.token_exchange_cache)
                        .into_iter()
                        .map(|a| match a {
                            channel_adapters::RegisteredInterface::Messaging(a) => {
                                super::channel_capability::describe(a.as_ref())
                            }
                            channel_adapters::RegisteredInterface::Nyxbot(a) => a.descriptor(),
                        })
                        .collect();
                Ok(
                    json!({"adapters":adapters,"setup_enabled":enabled,"setup_reason":if enabled{None}else{Some("disabled")},"setup_url":super::assistant_links::AssistantPage::NyxBotSettings { section: Some("channels/adapters") }.url(&self.config.frontend_url),"setup_instructions":"After all API replicas are upgraded, an administrator can enable nyxbot:service-adapters. Open NyxBot settings, Chats & channels, Adapter bindings. Select an owner-configured specialist; for a Notion FAQ grant Notion and set Guest access to Read. Public callers never inherit owner authority."}),
                )
            }
            "list_channel_bots" => {
                // The user's own bots and those of organizations they administer.
                let bots = channel_bot_service::list_all_bots(self.db, user).await?;
                let orgs = self
                    .org_names(user, bots.iter().map(|bot| bot.user_id.clone()))
                    .await?;
                Ok(bounded_list(
                    bots.iter()
                        .map(|bot| owned_bot_view(bot, user, &orgs))
                        .collect(),
                ))
            }
            "get_channel_bot" => {
                let bot = self.managed_bot(user, text(args, "bot_id")).await?;
                let orgs = self.org_names(user, [bot.user_id.clone()]).await?;
                let mut view = owned_bot_view(&bot, user, &orgs);
                let gateway = channel_bot_service::gateway_linked(self.db, &bot.id).await?;
                view["health"] =
                    super::channel_bot_health::setup_evidence(self.db, &bot, gateway).await?;
                view["personal_routing_available"] = json!(
                    super::platform_bot_authority::permits_personal_routes(self.db, &bot.id)
                        .await?
                );
                view["setup_url"] = json!(format!(
                    "{}/channel-bots/{}",
                    self.config.frontend_url.trim_end_matches('/'),
                    bot.id
                ));
                Ok(view)
            }
            "update_channel_bot" | "delete_channel_bot" => {
                let bot = self.managed_bot(user, text(args, "bot_id")).await?;
                // Org bots are managed as their org, like in the UI.
                let owner = bot.user_id.as_str();
                let adapter =
                    channel_adapters::resolve_adapter(&bot.platform, self.token_exchange_cache)?;
                if name == "delete_channel_bot" {
                    if super::channel_adapters::meta::is_meta(&bot.platform) {
                        let cleanup = channel_bot_service::delete_meta_bot(
                            self.db,
                            self.config,
                            self.http,
                            self.keys,
                            &bot,
                            user,
                        )
                        .await?;
                        let mut result =
                            json!({"local_delivery_stopped": true, "webhook_cleanup": cleanup});
                        if cleanup == Some("failed") {
                            result["next_step"] = json!(
                                "NyxID has stopped delivery and will retry removing the inbox subscription."
                            );
                        }
                        return Ok(result);
                    }
                    channel_bot_service::delete_bot(
                        self.db,
                        self.config,
                        self.http,
                        self.keys,
                        adapter.as_ref(),
                        &bot.id,
                        owner,
                    )
                    .await?;
                    Ok(json!({"deleted": true}))
                } else {
                    let bot = channel_bot_service::update_bot_as_actor(
                        self.db,
                        self.keys,
                        self.http,
                        adapter.as_ref(),
                        &bot.id,
                        channel_bot_service::UpdateBotAuthority {
                            actor_id: user,
                            owner_id: owner,
                        },
                        channel_bot_service::UpdateBotParams {
                            x_events: None,
                            label: args["label"].as_str(),
                            app_id: args["app_id"].as_str(),
                            bot_token: None,
                            app_secret: None,
                            verification_token: None,
                            encrypt_key: channel_bot_service::SecretPatch::Unchanged,
                        },
                    )
                    .await?;
                    Ok(bot_view(&bot))
                }
            }
            "list_channel_routes" => {
                // One bot's routes (under its owner), or every route the user
                // manages: theirs and their administered orgs'.
                let owners: Vec<String> = match args["bot_id"].as_str() {
                    Some(bot) => vec![self.managed_bot(user, bot).await?.user_id],
                    None => channel_bot_service::managed_owner_ids(self.db, user).await?,
                };
                let mut routes = Vec::new();
                for owner in &owners {
                    routes.extend(
                        channel_routing_service::list_conversations(
                            self.db,
                            owner,
                            args["bot_id"].as_str(),
                        )
                        .await?,
                    );
                }
                Ok(bounded_list(routes.iter().map(route_view).collect()))
            }
            "set_channel_route" => {
                let key = self
                    .mutable_key(user, text(args, "agent_api_key_id"))
                    .await?;
                let row = if let Some(id) = args["route_id"].as_str() {
                    self.own_route(user, id).await?;
                    channel_routing_service::update_conversation(
                        self.db,
                        id,
                        user,
                        Some(&key.id),
                        args["default_agent"].as_bool(),
                        None,
                        args["allow_agent_initiated"].as_bool(),
                    )
                    .await?
                } else {
                    let bot =
                        channel_bot_service::get_bot_for_user(self.db, text(args, "bot_id"), user)
                            .await?;
                    let default = args["default_agent"].as_bool().unwrap_or(false);
                    let conversation = args["platform_conversation_id"]
                        .as_str()
                        .or(default.then_some("*"))
                        .ok_or_else(|| {
                            AppError::ValidationError("A bot conversation is required".into())
                        })?;
                    channel_routing_service::create_conversation(
                        self.db,
                        user,
                        Some(&bot.id),
                        &bot.platform,
                        conversation,
                        args["platform_conversation_type"]
                            .as_str()
                            .unwrap_or("private"),
                        None,
                        &key.id,
                        default,
                        args["allow_agent_initiated"].as_bool().unwrap_or(false),
                    )
                    .await?
                };
                Ok(route_view(&row))
            }
            "delete_channel_route" => {
                let route = self.managed_route(user, text(args, "route_id")).await?;
                channel_routing_service::delete_conversation(self.db, &route.id, &route.user_id)
                    .await?;
                Ok(json!({"deleted": true}))
            }
            _ => Err(AppError::NotFound("Account tool not found".into())),
        }
    }

    async fn dispatch_services(
        &self,
        user: &str,
        auth: &AuthUser,
        name: &str,
        args: &Value,
    ) -> AppResult<Value> {
        match name {
            "list_my_services" if args["for_key"] == true => {
                let rows = Box::pin(super::assistant_key_request::inventory(
                    self.db,
                    self.node_dispatch.local_manager(),
                    user,
                    args["service_id"].as_str(),
                ))
                .await?;
                Ok(bounded_list(rows))
            }
            "list_my_services" => {
                let providers = platform_key_service::load_providers(self.db).await?;
                let services =
                    unified_key_service::list_keys(self.db, self.keys, user, &providers).await?;
                use futures::TryStreamExt;
                let connections: Vec<crate::models::user_service::UserService> = self
                    .db
                    .collection("user_services")
                    .find(doc! {"_id":{"$in":services.iter().map(|s| s.id.as_str()).collect::<Vec<_>>()}})
                    .await?
                    .try_collect()
                    .await?;
                // Facts are advisory; a lookup failure never fails the listing.
                let facts =
                    super::assistant_connection_service::facts_for(self.db, user, &connections)
                        .await
                        .unwrap_or_else(|error| {
                            tracing::warn!(%error, "connection facts unavailable");
                            Default::default()
                        });
                let rows: Vec<Value> = services
                    .iter()
                    .map(|service| {
                        json!({"id":service.id,"slug":service.slug,"label":short(&service.label),"is_active":service.is_active,
                        "status":service.status,"api_key_id":service.api_key_id,"auto_connected":service.auto_connected,
                        "connection":facts.get(&service.id).cloned().unwrap_or(Value::Null)})
                    })
                    .collect();
                Ok(bounded_list(rows))
            }

            "set_service_enabled" => {
                user_service_service::update_user_service(
                    self.db,
                    user,
                    user,
                    text(args, "service_id"),
                    None,
                    None,
                    None,
                    None,
                    args["enabled"].as_bool(),
                    None,
                    None,
                    None,
                    None,
                    None,
                )
                .await?;
                Ok(json!({"id": args["service_id"], "is_active": args["enabled"]}))
            }
            "delete_service" => {
                let view = unified_key_service::get_key(
                    self.db,
                    self.keys,
                    user,
                    text(args, "service_id"),
                )
                .await?;
                if view.auto_connected {
                    return Err(AppError::Forbidden(
                        "Auto-connected services cannot be deleted".into(),
                    ));
                }
                let actor = audit_service::AuditActor::from_auth_user(auth);
                unified_key_service::disconnect_credentials(
                    self.db,
                    self.keys,
                    user,
                    &actor,
                    unified_key_service::DisconnectTarget::UserService(&view.id),
                    unified_key_service::DisconnectOptions {
                        cascade_grant: false,
                        grant_scope: None,
                    },
                )
                .await?;
                Ok(json!({"deleted": true}))
            }
            _ => Err(AppError::NotFound("Account tool not found".into())),
        }
    }

    async fn dispatch_nodes(
        &self,
        chat: &acks::ChatAuthority,
        auth: &AuthUser,
        name: &str,
        args: &Value,
    ) -> AppResult<Value> {
        let user = chat.user_id.as_str();
        match name {
            "list_nodes" => {
                let nodes = node_service::list_user_nodes(self.db, user).await?;
                Ok(bounded_list(
                    nodes
                        .iter()
                        .filter(|row| row.node.user_id == user)
                        .map(|row| {
                            json!({
                                "id": row.node.id,
                                "name": short(&row.node.name),
                                "status": row.node.status,
                            })
                        })
                        .collect(),
                ))
            }
            "delete_node" => {
                let node_id = text(args, "node_id");
                let mut actor = audit_service::AuditActor::from_auth_user(auth);
                if actor.api_key_id.is_none() {
                    actor.api_key_id = Some(chat.api_key_id.clone());
                }
                node_service::delete_node_with_audit(
                    self.db,
                    user,
                    node_id,
                    node_service::DeleteNodeAudit::Assistant { actor },
                )
                .await?;
                if let Err(error) = self
                    .node_dispatch
                    .disconnect(node_id, 4006, "node deleted")
                    .await
                {
                    tracing::warn!(node_id = %node_id, %error, "Failed to close deleted node connection");
                }
                Ok(json!({"deleted": true}))
            }
            _ => Err(AppError::NotFound("Account tool not found".into())),
        }
    }

    async fn dispatch_approvals(
        &self,
        chat: &acks::ChatAuthority,
        auth: &AuthUser,
        name: &str,
        args: &Value,
    ) -> AppResult<Value> {
        let user = chat.user_id.as_str();
        match name {
            "list_approval_configs" => {
                let rows = approval_service::list_service_approval_configs(self.db, user).await?;
                Ok(bounded_list(
                    rows.iter()
                        .map(|row| {
                            json!({
                                "service_id": row.service_id,
                                "service_name": short(&row.service_name),
                                "approval_required": row.approval_required,
                                "approval_mode": row.approval_mode,
                            })
                        })
                        .collect(),
                ))
            }
            "set_approval_mode" => {
                let service =
                    user_service_service::get_user_service(self.db, user, text(args, "service_id"))
                        .await?;
                let mode = serde_json::from_value(args["approval_mode"].clone())
                    .map_err(|_| AppError::ValidationError("Invalid approval mode".into()))?;
                let id = service.catalog_service_id.as_deref().unwrap_or(&service.id);
                let row = approval_service::set_config(
                    self.db,
                    user,
                    id,
                    &service.slug,
                    args["approval_required"].as_bool(),
                    Some(&mode),
                    None,
                    None,
                    approval_service::ConfigAudit {
                        actor: audit_service::AuditActor::from_auth_user(auth),
                        user_service_id: Some(service.id.clone()),
                    },
                )
                .await?;
                Ok(json!({
                    "service_id": row.service_id,
                    "approval_required": row.approval_required,
                    "approval_mode": row.approval_mode,
                }))
            }
            "list_pending_approvals" => {
                let (rows, total) =
                    approval_service::list_requests(self.db, user, &[], &["pending"], 1, 100)
                        .await?;
                let mut result = json!({"total": total, "items": rows.iter().map(|row| json!({"id": row.id,
                    "service_id": row.service_id, "service_name": short(&row.service_name),
                    "status": row.status, "created_at": row.created_at.to_rfc3339()})).collect::<Vec<_>>()});
                result["action_cards"] = Box::pin(self.pending_cards(chat)).await?;
                Ok(result)
            }
            _ => Err(AppError::NotFound("Account tool not found".into())),
        }
    }

    async fn pending_cards(&self, chat: &acks::ChatAuthority) -> AppResult<Value> {
        use super::{assistant_action_cards as cards, assistant_nyxagent as engine};
        use crate::models::assistant_conversation::TurnOrigin;

        let excluded = || json!({"included":false,"note":"Only service requests were checked. The owner can check action cards in a private NyxBot chat with list_pending_approvals."});
        if !chat.is_orchestrator()
            || chat.guest
            || chat.guild.is_some()
            || chat.invocation_controlled
        {
            return Ok(excluded());
        }
        let thread = engine::get(self.db, &chat.user_id, &chat.conversation_id).await?;
        if thread.guest_turn
            || thread.channel.is_some()
            || thread.group_id.is_some()
            || thread.collaboration.is_some()
            || thread.platform_thread.is_some()
            || thread.credential_api_key_id != chat.api_key_id
            || engine::live_turn(&thread, chrono::Utc::now()).is_none_or(|turn| {
                turn.stop_requested
                    || turn.origin != TurnOrigin::User
                    || turn.voice_request_id.is_some()
                    || Some(&turn.turn_id) != chat.turn_id.as_ref()
            })
        {
            return Ok(excluded());
        }
        let (pending, next) =
            cards::list(self.db, &chat.user_id, cards::Tab::Pending, 100, None).await?;
        Ok(
            json!({"included":true, "count":pending.len(), "truncated":next.is_some(),
            "earliest_expiry":pending.first().map(|card| card.expires_at.to_rfc3339()),
            "note":"total and items cover service requests only. Report action cards separately. A truncated count is a lower bound, even when zero. Decisions belong to the owner."}),
        )
    }
}

struct UuidSafe;
impl UuidSafe {
    fn valid(id: &str) -> bool {
        uuid::Uuid::parse_str(id).is_ok()
    }
}

#[cfg(test)]
mod search_tests {
    use super::*;

    /// NyxBot finds its own tools through search. A request to create an
    /// agent for a connected service must surface agent creation first,
    /// ahead of that service's many operations (the native service is listed
    /// last, as in production).
    #[test]
    fn asking_for_an_agent_finds_agent_creation_first() {
        let mut nyxid = account_service();
        nyxid
            .endpoints
            .extend(super::super::assistant_team_tools::endpoints());
        let mut home = account_service();
        home.service_id = "home".into();
        home.service_slug = "home-assistant-office".into();
        home.service_name = "Home Assistant at office".into();
        home.endpoints = (0..40)
            .map(|i| McpToolEndpoint {
                attachment_input: None,
                async_operation: None,
                endpoint_id: format!("home{i}"),
                name: format!("get_states_{i}"),
                description: Some("Home Assistant REST API: read entity states".into()),
                ..Default::default()
            })
            .collect();
        let services = vec![home, nyxid];
        for query in [
            "create agent home assistant",
            "create an agent",
            "create agent only allowed to use one service",
        ] {
            let found = crate::services::mcp_service::search_all_tools(&services, query);
            assert_eq!(found.matches[0].name, "nyxid__spawn_subagent", "{query}");
        }
        for query in ["create an agent key", "create key", "create_key_request"] {
            let found = crate::services::mcp_service::search_all_tools(&services, query);
            assert_eq!(
                found.matches[0].name, "nyxid__create_key_request",
                "{query}"
            );
        }
    }

    #[test]
    fn forbidden_messages_are_bounded_and_guidance_stays_http_only() {
        use crate::errors::access_denial::CredentialType;
        for message in ["Missing scope".to_owned(), "界".repeat(301)] {
            let plain = error_result(AppError::Forbidden(message.clone()));
            assert!(plain.is_error);
            assert!(plain.permission_request.is_none());
            assert_eq!(
                plain.value,
                json!({"error": "forbidden", "error_code": 1002,
                "message": message.chars().take(300).collect::<String>()})
            );
            let mut guided = vec![AppError::insufficient_scope(message.clone())];
            for kind in [
                CredentialType::ApiKey,
                CredentialType::Delegated,
                CredentialType::Relay,
                CredentialType::ServiceAccount,
                CredentialType::OauthClient,
            ] {
                guided.push(AppError::unsupported_credential(&message, kind));
            }
            for error in guided {
                let result = error_result(error);
                assert!(result.is_error);
                assert!(result.permission_request.is_none());
                assert_eq!(result.value, plain.value);
            }
        }
    }

    #[test]
    fn unauthorized_keeps_fixed_conversation_key_copy() {
        let result = error_result(AppError::Unauthorized(
            "private authentication detail".into(),
        ));
        assert!(result.is_error);
        assert_eq!(
            result.value,
            json!({"error": "unauthorized", "error_code": 1001,
                "message": "This operation requires a conversation key and human acknowledgement."})
        );
        assert!(
            !result
                .value
                .to_string()
                .contains("private authentication detail")
        );
        assert!(result.permission_request.is_none());
    }

    #[tokio::test]
    async fn account_tool_without_conversation_key_keeps_fixed_refusal_and_audits_it() {
        let db = crate::test_utils::connect_transaction_test_database("account_tool_no_key").await;
        let state = crate::test_utils::test_app_state(db);
        let owner = uuid::Uuid::new_v4().to_string();
        let tools = AccountTools {
            db: &state.db,
            keys: &state.encryption_keys,
            http: &state.http_client,
            config: &state.config,
            jwt_keys: &state.jwt_keys,
            token_exchange_cache: &state.token_exchange_cache,
            node_dispatch: &state.node_dispatch,
        };
        for method in [AuthMethod::Session, AuthMethod::ApiKey] {
            let mut auth = crate::test_utils::test_auth_user(&owner);
            auth.auth_method = method;
            if auth.auth_method == AuthMethod::ApiKey {
                auth.api_key_id = Some(uuid::Uuid::new_v4().to_string());
            }
            let result = tools.execute(&auth, "nyxid__list_nodes", &json!({})).await;
            assert!(result.is_error);
            assert!(result.permission_request.is_none());
            assert_eq!(
                result.value,
                json!({"error": "forbidden", "error_code": 1002,
            "message": "This operation requires a conversation key and human acknowledgement."})
            );
            let audit = state
                .db
                .collection::<crate::models::audit_log::AuditLog>(
                    crate::models::audit_log::COLLECTION_NAME,
                )
                .find_one(doc! {
                    "user_id": &owner,
                    "event_type": "assistant_account_tool_call",
                    "api_key_id": &auth.api_key_id,
                })
                .await
                .unwrap()
                .unwrap();
            let data = audit.event_data.unwrap();
            assert_eq!(data["outcome"], "refused");
            assert_eq!(data["tool_name"], "nyxid__list_nodes");
            assert!(data["conversation_id"].is_null());
        }
        assert_eq!(
            state
                .db
                .collection::<mongodb::bson::Document>(
                    crate::models::assistant_acknowledgement::COLLECTION_NAME
                )
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        state.db.drop().await.unwrap();
    }

    #[test]
    fn post_to_chat_description_matches_caller_chat_listing_authority() {
        let base_chat =
            |role: crate::models::assistant_conversation::AgentRole| acks::ChatAuthority {
                turn_usage: None,
                key_version: 0,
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
                guild: None,
                channel_adapter_origin: None,
                invocation_controlled: false,
                invocation_id: None,
                platform_thread: false,
                platform_origin: None,
                org_agent_access: None,
                turn_id: Some("turn-1".into()),
                turn_stopped: false,
                turn_live: true,
                machine_node_ids: vec![],
                saved_login_ids: vec![],
                conversation_id: "conv-1".into(),
                user_id: "owner-1".into(),
                api_key_id: "key-1".into(),
                role,
                agent_id: "agent-1".into(),
                agent_name: "Camera Specialist".into(),
                guest: false,
                confirmation_policy: None,
                report_to: None,
                with_nyxbot: false,
            };

        let specialist = virtual_service(&base_chat(
            crate::models::assistant_conversation::AgentRole::Subagent,
        ));
        assert!(
            !specialist
                .endpoints
                .iter()
                .any(|e| e.name == "list_channel_chats"),
            "specialists are deliberately denied nyxid__list_channel_chats"
        );
        let specialist_post = specialist
            .endpoints
            .iter()
            .find(|e| e.name == "post_to_chat")
            .expect("specialists still see post_to_chat");
        let spec_desc = specialist_post.description.as_deref().unwrap_or_default();
        let spec_chat_id_desc = specialist_post
            .request_body_schema
            .as_ref()
            .and_then(|s| s["properties"]["chat_id"]["description"].as_str())
            .unwrap_or_default();
        assert!(
            !spec_chat_id_desc.contains("nyxid__list_channel_chats"),
            "specialist post_to_chat chat_id must not tell it to call unavailable nyxid__list_channel_chats: {spec_chat_id_desc}"
        );
        assert!(
            !spec_chat_id_desc.contains("NyxID named in your instructions"),
            "specialist post_to_chat chat_id must not falsely claim NyxID names a chat id in instructions: {spec_chat_id_desc}"
        );
        assert!(
            !spec_desc.contains("nyxid__list_channel_chats"),
            "specialist post_to_chat description must not refer to nyxid__list_channel_chats as callable: {spec_desc}"
        );

        let nyxbot = virtual_service(&base_chat(
            crate::models::assistant_conversation::AgentRole::Orchestrator,
        ));
        assert!(
            nyxbot
                .endpoints
                .iter()
                .any(|e| e.name == "list_channel_chats"),
            "NyxBot sees nyxid__list_channel_chats"
        );
        let nyxbot_post = nyxbot
            .endpoints
            .iter()
            .find(|e| e.name == "post_to_chat")
            .expect("NyxBot sees post_to_chat");
        let nyxbot_chat_id_desc = nyxbot_post
            .request_body_schema
            .as_ref()
            .and_then(|s| s["properties"]["chat_id"]["description"].as_str())
            .unwrap_or_default();
        assert!(
            nyxbot_chat_id_desc.contains("nyxid__list_channel_chats"),
            "NyxBot post_to_chat chat_id should still reference nyxid__list_channel_chats: {nyxbot_chat_id_desc}"
        );
        assert!(
            !nyxbot_chat_id_desc.contains("NyxID named in your instructions"),
            "NyxBot post_to_chat chat_id must not falsely claim NyxID names a chat id in instructions: {nyxbot_chat_id_desc}"
        );
    }
}

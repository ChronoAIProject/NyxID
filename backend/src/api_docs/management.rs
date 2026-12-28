//! Security schemes describe transport. Several principals share Bearer.
use crate::errors::AppError;
use serde_json::json;
use utoipa::openapi::{
    ContentBuilder, OpenApi, Ref, RefOr, Schema,
    path::Operation,
    response::Response,
    security::{ApiKey, ApiKeyValue, SecurityRequirement, SecurityScheme},
};

pub(super) struct Management;

const PERSON: &[&str] = &["user_session"];
const ACCOUNT: &[&str] = &["user_session", "oauth_client"];
const INVENTORY: &[&str] = &["user_session", "oauth_client", "api_key"];
const ALL: &[&str] = &["user_session", "oauth_client", "api_key", "service_account"];

struct Policy {
    callers: &'static [&'static str],
    conditions: &'static [&'static str],
}

impl Policy {
    const fn new(callers: &'static [&'static str], conditions: &'static [&'static str]) -> Self {
        Self {
            callers,
            conditions,
        }
    }
}
const MANAGEMENT: Policy = Policy::new(ACCOUNT, &["oauth_management_rollout"]);

fn policy(path: &str, method: &str) -> Option<Policy> {
    let group = path.split('/').next()?;
    Some(match (path, method) {
        ("channel-platforms", _) => Policy::new(ALL, &[]),
        ("channel-bots/{id}", "patch") => Policy::new(
            ACCOUNT,
            &["oauth_management_rollout", "forward_url_requires_session"],
        ),
        ("channel-bots", "get") => Policy::new(
            ACCOUNT,
            &["oauth_management_rollout", "member_bots_require_session"],
        ),
        ("channel-conversations", "post") | ("channel-conversations/{id}", "put") => Policy::new(
            ACCOUNT,
            &[
                "oauth_management_rollout",
                "route_authority_requires_session",
            ],
        ),
        _ if matches!(group, "channel-bots" | "channel-conversations") => MANAGEMENT,
        ("channel-relay/conversations", _) => Policy::new(&["api_key"], &["assigned_agent"]),
        ("channel-relay/send", _) => Policy::new(
            &["user_session", "api_key"],
            &["agent_initiation_enabled", "assigned_agent_or_owner_write"],
        ),
        (
            "channel-relay/reply"
            | "channel-relay/reply/update"
            | "channel-relay/messages/{message_id}/attachments/{index}",
            _,
        ) => Policy::new(
            &["api_key", "reply_token"],
            &["assigned_agent_or_bound_reply"],
        ),
        ("nodes/register-token", _) => {
            Policy::new(INVENTORY, &["api_key_write", "api_key_all_nodes"])
        }
        ("nodes/{node_id}/machine-settings", _) => Policy::new(PERSON, &[]),
        _ if group == "nodes" => MANAGEMENT,
        (
            "triggers/preview"
            | "triggers/setup/{id}"
            | "triggers/{id}/runs"
            | "triggers/{id}/runs/{run_id}"
            | "triggers/{id}/runs/{run_id}/cancel"
            | "triggers/{id}/run"
            | "triggers/{id}/deliveries/replay",
            _,
        ) => Policy::new(PERSON, &[]),
        ("triggers", "get") => Policy::new(INVENTORY, &["automations_filtered"]),
        _ if group == "triggers" && method == "get" => {
            Policy::new(INVENTORY, &["automation_requires_session"])
        }
        _ if group == "triggers" => {
            Policy::new(INVENTORY, &["api_key_write", "automation_requires_session"])
        }
        (
            "keys/{key_id}/verify"
            | "user-services/consent-disclosure"
            | "api-keys/{key_id}/machine-grant",
            _,
        ) => Policy::new(PERSON, &[]),
        (
            "user-services"
            | "keys/{key_id}/authorization"
            | "api-keys/external"
            | "api-keys/external/{key_id}/authorization",
            "get",
        ) => Policy::new(INVENTORY, &[]),
        ("keys" | "keys/{key_id}", "get") => Policy::new(ALL, &["service_account_key_metadata"]),
        ("keys/{key_id}", "put") => Policy::new(
            &["user_session", "oauth_client", "service_account"],
            &[
                "oauth_management_rollout",
                "service_account_catalog_editor_only",
            ],
        ),
        ("providers/{provider_id}/connect/oauth", "get") => {
            Policy::new(ALL, &["api_key_all_services"])
        }
        ("llm/status", "get") => Policy::new(ALL, &["llm_proxy_scope"]),
        ("connect-links/preview", "post") => Policy::new(
            &["anonymous", "user_session"],
            &["chat_reference_requires_session"],
        ),
        ("connect-links/complete" | "connect-links/cancel", "post") => Policy::new(
            ACCOUNT,
            &["oauth_management_rollout", "bound_link_requires_session"],
        ),
        ("connect-links", "post") => Policy::new(
            INVENTORY,
            &["api_key_write", "assistant_personal_requires_session"],
        ),
        ("connect-links/{id}/cancel", "post") => Policy::new(INVENTORY, &["api_key_write"]),
        ("connect-links/{id}", "get") => Policy::new(INVENTORY, &[]),
        _ if group == "catalog" => Policy::new(INVENTORY, &[]),
        _ if group == "keys" && path.contains("/monitoring") => Policy::new(PERSON, &[]),
        _ if matches!(group, "api-keys" | "keys" | "user-services") => MANAGEMENT,
        _ => return None,
    })
}

impl utoipa::Modify for Management {
    fn modify(&self, doc: &mut OpenApi) {
        let components = doc.components.get_or_insert_default();
        components.add_security_scheme(
            "session_cookie",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new(
                crate::mw::auth::SESSION_COOKIE_NAME,
            ))),
        );
        components.add_security_scheme(
            "agent_key",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-API-Key"))),
        );
        // An empty list matches both caller-dependent representations.
        if let Some(RefOr::T(schema)) = components.schemas.get_mut("KeyListReadResponse")
            && let Schema::OneOf(union) = schema
        {
            let mut alternatives = utoipa::openapi::schema::AnyOf::new();
            alternatives.items = std::mem::take(&mut union.items);
            *schema = Schema::AnyOf(alternatives);
        }
        for (path, item) in &mut doc.paths.paths {
            let Some(path) = path.strip_prefix("/api/v1/") else {
                continue;
            };
            for (method, op) in [
                ("get", &mut item.get),
                ("post", &mut item.post),
                ("put", &mut item.put),
                ("patch", &mut item.patch),
                ("delete", &mut item.delete),
            ] {
                if let Some(op) = op
                    && let Some(access) = policy(path, method)
                {
                    describe(op, path, method, access);
                }
            }
        }
        // Serde flattens both connection state and a string map. With allOf,
        // the map would reject non-string connection fields as extra keys.
        // Declare the known fields together before applying additionalProperties.
        if let Some(RefOr::T(Schema::Object(state))) =
            components.schemas.get("ChannelConnectionState").cloned()
            && let Some(RefOr::T(detail)) = components.schemas.get_mut("ChannelBotDetailResponse")
            && let Schema::AllOf(parts) = detail
            && let Some(RefOr::T(Schema::Object(mut object))) = parts
                .items
                .iter()
                .find(|item| matches!(item, RefOr::T(Schema::Object(_))))
                .cloned()
        {
            object.required.extend(state.required);
            object.properties.extend(state.properties);
            *detail = Schema::Object(object);
        }
        // Onboarding accepts a platform-defined set of top-level strings.
        // Treat the entire request as sensitive, including future fields.
        if let Some(RefOr::T(Schema::Object(request))) =
            components.schemas.get_mut("ChannelManagedCompleteRequest")
        {
            request
                .extensions
                .get_or_insert_default()
                .insert("x-nyxid-secret".into(), json!(true));
        }
        mark_fields(components);
    }
}

fn describe(op: &mut Operation, path: &str, method: &str, policy: Policy) {
    let mut security = Vec::new();
    if policy.callers.contains(&"anonymous") {
        security.push(SecurityRequirement::default());
    }
    for (scheme, enabled) in [
        ("bearer_auth", true),
        ("session_cookie", policy.callers.contains(&"user_session")),
        ("agent_key", policy.callers.contains(&"api_key")),
    ] {
        if enabled {
            security.push(SecurityRequirement::new(scheme, Vec::<String>::new()));
        }
    }
    op.security = Some(security);
    let extensions = op.extensions.get_or_insert_default();
    extensions.insert("x-nyxid-credentials".into(), json!(policy.callers));
    // Clients retain unknown response enum values and tagged variants, even
    // when a request and a response share a schema with a finite vocabulary.
    extensions.insert("x-nyxid-open-response-values".into(), json!(true));
    if !policy.conditions.is_empty() {
        extensions.insert("x-nyxid-conditions".into(), json!(policy.conditions));
    }
    for (status, message) in [
        ("400", "Invalid request"),
        ("401", "Authentication failed"),
        ("403", "Credential, scope or access denied"),
        ("429", "Rate limited"),
        ("500", "Internal error"),
        ("default", "Other application error"),
    ] {
        if !policy.callers.contains(&"anonymous") || !matches!(status, "401" | "403") {
            op.responses
                .responses
                .entry(status.to_owned())
                .or_insert_with(|| Response::new(message).into());
        }
    }
    if path.contains('{') {
        op.responses
            .responses
            .entry("404".into())
            .or_insert_with(|| Response::new("Resource not found").into());
    }
    if path == "channel-bots/managed-onboarding/{platform}/complete"
        && let Some(RefOr::T(response)) = op.responses.responses.get_mut("200")
    {
        response.extensions.get_or_insert_default().insert(
            "x-nyxid-event-schema".into(),
            json!({"$ref":"#/components/schemas/ChannelManagedEvent"}),
        );
    }
    if path == "channel-relay/messages/{message_id}/attachments/{index}"
        && let Some(RefOr::T(response)) = op.responses.responses.get_mut("200")
        && let Some(content) = response.content.get_mut("*/*")
    {
        use utoipa::openapi::schema::{KnownFormat, ObjectBuilder, SchemaFormat, Type};
        content.schema = Some(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .format(Some(SchemaFormat::KnownFormat(KnownFormat::Binary)))
                .into(),
        );
    }
    specific_errors(op, path, method);
    for (status, response) in &mut op.responses.responses {
        if !status.starts_with('2')
            && let RefOr::T(response) = response
        {
            if matches!(status.as_str(), "422" | "415" | "413")
                && response.content.is_empty()
                && response.extensions.is_none()
            {
                response.content.insert(
                    "text/plain".into(),
                    ContentBuilder::new()
                        .schema(Some(utoipa::openapi::Object::with_type(
                            utoipa::openapi::Type::String,
                        )))
                        .build(),
                );
            } else {
                response
                    .content
                    .entry("application/json".into())
                    .or_insert_with(|| {
                        ContentBuilder::new()
                            .schema(Some(Ref::from_schema_name("ErrorResponse")))
                            .build()
                    });
            }
        }
    }
}

fn specific_errors(op: &mut Operation, path: &str, method: &str) {
    use AppError::*;
    let mut add = |err: AppError| {
        let status = err.status_code().as_u16().to_string();
        let response = op
            .responses
            .responses
            .entry(status)
            .or_insert_with(|| Response::new(err.error_key()).into());
        if let RefOr::T(response) = response {
            let keys = response
                .extensions
                .get_or_insert_default()
                .entry("x-nyxid-errors".to_owned())
                .or_insert_with(|| json!({}));
            keys[err.error_key()] = json!(err.error_code());
        }
    };
    if method == "post"
        && matches!(
            path,
            "api-keys" | "keys" | "triggers" | "nodes/register-token"
        )
    {
        add(Conflict(String::new()));
        add(ValidationError(String::new()));
        op.extensions.get_or_insert_default().insert(
            "x-nyxid-idempotency".into(),
            json!({
                "windowSeconds": crate::services::idempotency_service::WINDOW_SECONDS,
                "conflictDetails": {"$ref": "#/components/schemas/CreationConflict"}
            }),
        );
    }
    match (path, method) {
        ("nodes/register-token", _) => {
            add(ApiKeyScopeForbidden(String::new()));
            add(NodeRegistrationFailed(String::new()));
        }
        _ if path.starts_with("nodes/") => {
            add(NodeNotFound(String::new()));
            if path.contains("/credentials/") {
                if path.contains("/push") {
                    add(PendingCredentialQueueFull(String::new()));
                }
                if path.ends_with("/ciphertext") || path.ends_with("/ciphertexts") {
                    add(PendingCredentialCiphertextTooLarge(0));
                    add(PendingCredentialVersionUnsupported(String::new()));
                }
                if path.ends_with("/{pending_id}") && method == "get" {
                    add(PendingCredentialPubkeyAwaiting(String::new()));
                }
                if path.ends_with("/remote-crypto") || path.ends_with("/pubkeys") {
                    add(NodeOffline(String::new()));
                }
            }
        }
        _ if path.starts_with("triggers/") && path != "triggers/preview" => {
            add(TriggerNotFound);
            if path.ends_with("/replay") || path.ends_with("/redeliver") {
                add(TriggerDeliveryRecordNotFound);
                add(TriggerDeliveryUnsupported);
                add(Conflict(String::new()));
            }
            if path.ends_with("/run") {
                add(TriggerOverlapSkip {
                    blocking_run_id: String::new(),
                });
            }
        }
        ("channel-bots", "post")
        | ("channel-bots/managed-onboarding/{platform}/complete", "post") => {
            add(ChannelBotLimitReached(String::new()));
            add(ChannelPlatformError(String::new()));
        }
        _ if path.starts_with("channel-bots/{id}") => add(ChannelBotNotFound(String::new())),
        ("channel-relay/send" | "channel-relay/reply" | "channel-relay/reply/update", _) => {
            add(ChannelBotInactive(String::new()));
            if !path.ends_with("/send") {
                add(TokenExpired);
            }
            if path.ends_with("/reply") {
                add(RequestBodyTooLarge {
                    max_bytes: crate::services::channel_reply_delivery::MAX_REPLY_REQUEST_BYTES,
                    context: String::new(),
                });
            }
            add(ChannelConversationNotAddressable);
            add(DeviceChannelReplyNotAllowed);
            add(ChannelPlatformError(String::new()));
            if path.ends_with("/update") {
                add(ChannelPlatformEditUnsupported);
            } else {
                add(ChannelMediaTooLarge);
                add(ChannelMediaUnsupported);
                add(ChannelMediaFetchFailed(String::new()));
            }
            if path.ends_with("/send") {
                add(ChannelAgentInitiateNotAllowed);
                add(ChannelPlatformSendUnsupported);
                add(Conflict(String::new()));
            }
        }
        ("channel-relay/messages/{message_id}/attachments/{index}", _) => {
            add(TokenExpired);
            add(ChannelAttachmentNotFound);
            add(ChannelMediaTooLarge);
            add(ChannelMediaFetchFailed(String::new()));
            add(DeviceChannelReplyNotAllowed);
        }
        ("api-keys", "get") => add(OrgRoleInsufficient(String::new())),
        ("connect-links", _) => {
            add(Conflict(String::new()));
            add(ConnectLinkRateLimited);
        }
        ("connect-links/{id}", _) => add(ConnectLinkNotFound),
        (
            "connect-links/{id}/cancel"
            | "connect-links/cancel"
            | "connect-links/preview"
            | "connect-links/complete",
            _,
        ) => {
            add(ConnectLinkNotFound);
            add(ConnectLinkExpired);
            add(ConnectLinkAlreadyCompleted);
            if !path.ends_with("/cancel") {
                add(ConnectLinkCancelled);
            }
            if !path.contains("{id}") {
                add(ConnectLinkRateLimited);
            }
            if path.ends_with("/complete") {
                add(ConnectLinkCompletionInProgress);
            }
        }
        ("api-keys/{key_id}/credentials/{credential_id}", _) => add(AgentKeyCredentialNotFound),
        (
            "api-keys/scope-plan" | "api-keys" | "api-keys/{key_id}/durable-grants/reauthorize",
            "post",
        ) => {
            add(ApiKeyScopePlanDenied(String::new()));
            add(ApiKeyScopePlanNotFound(String::new()));
            add(ApiKeyScopePlanOwnerUnsupported(String::new()));
            add(ApiKeyScopePlanRouteUnresolved(String::new()));
            if path != "api-keys/scope-plan" {
                add(ApiKeyScopePlanStale(String::new()));
            }
        }
        ("api-keys/{key_id}/machine-grant", "put" | "delete") => add(Conflict(String::new())),
        ("api-keys/{key_id}", "put") => {
            add(ApiKeyScopePlanDenied(String::new()));
            add(ApiKeyScopePlanStale(String::new()));
        }
        ("providers/{provider_id}/connect/oauth", _) => add(ApiKeyScopeForbidden(String::new())),
        ("keys/{key_id}" | "api-keys/external/{key_id}", "delete") => {
            add(GrantCascadeConfirmationRequired(Box::new(
                crate::errors::GrantCascadePayload {
                    provider_slug: String::new(),
                    provider_name: String::new(),
                    revokes_grant: false,
                    siblings: vec![],
                    unaffected_other_app: vec![],
                    token_scope_available: false,
                },
            )));
        }
        _ if path.contains("/monitoring") => {
            add(MonitoringNotConfigured);
            add(MonitoringUnavailable);
        }
        _ => {}
    }
}

fn mark_fields(components: &mut utoipa::openapi::Components) {
    for (name, fields) in [
        ("CreateRegistrationTokenResponse", "token"),
        ("NodeRotateTokenResponse", "auth_token signing_secret"),
        ("PendingCredentialCiphertextRequest", "nonce ciphertext"),
        (
            "PendingCredentialFanOutCiphertextItemRequest",
            "nonce ciphertext",
        ),
        ("CreateTriggerResponse", "secret delivery_signing_secret"),
        ("UpdateTriggerResponse", "delivery_signing_secret"),
        ("RotateTriggerSecretResponse", "secret"),
        (
            "RotateTriggerDeliverySecretResponse",
            "delivery_signing_secret",
        ),
        ("TriggerResponse", "inbound_url"),
        ("TransferSetup", "handover_invitation"),
        ("TriggerDelivery", "url instruction"),
        ("TriggerDeliveryOutput", "url instruction"),
        ("TriggerSetupResponse", "instruction"),
        (
            "CreateChannelBotRequest",
            "bot_token app_secret verification_token encrypt_key",
        ),
        (
            "UpdateChannelBotRequest",
            "bot_token app_secret verification_token encrypt_key forward_url",
        ),
        ("TelegramBotProfileRequest", "bot_token"),
        (
            "CreateChannelBotResponse",
            "webhook_secret webhook_url permission_setup_url",
        ),
        (
            "ChannelBotDetailResponse",
            "webhook_url forward_url permission_setup_url",
        ),
        (
            "ChannelManagedStartResponse",
            "authorization_url attempt_nonce",
        ),
        ("ChannelManagedBootstrapResponse", "authorize_start_url"),
        ("AsyncReplyBody", "text metadata attachments"),
        ("OutboundMediaSource", "url data"),
        ("OutboundAttachment", "caption filename"),
        ("ErrorResponse", "session_token consent_url approve_url"),
        (
            "CatalogEntryResponse",
            "oauth_request_headers extra_auth_params",
        ),
        ("DefaultRequestHeader", "value"),
        ("CreateApiKeyResponse", "full_key"),
        ("CreateApiKeyRequest", "callback_url"),
        ("UpdateApiKeyRequest", "callback_url"),
        ("ApiKeyResponse", "callback_url"),
        ("CreateKeyRequest", "credential oauth_client_secret"),
        ("UpdateKeyRequest", "credential oauth_client_secret"),
        ("UpdateExternalApiKeyRequest", "credential"),
        ("CreateGcpServiceAccountRequest", "key_json"),
        ("OAuthInitiateResponse", "authorization_url attempt_nonce"),
        ("CreateConnectLinkResponse", "connect_url"),
        ("PreviewConnectLinkRequest", "token"),
        ("CancelHostedConnectLinkRequest", "token"),
        (
            "CompleteConnectLinkRequest",
            "token credential oauth_client_secret device_state",
        ),
        (
            "CompleteConnectLinkResponse",
            "handover_invitation authorization_url device_user_code device_verification_uri device_state callback_url",
        ),
        (
            "ConnectLinkStatusResponse",
            "handover_invitation callback_url",
        ),
        ("CreateConnectLinkRequest", "callback_url"),
        ("CreateCustomLinkRequest", "callback_url"),
        ("PreviewConnectLinkResponse", "callback_url"),
    ] {
        if let Some(schema) = components.schemas.get_mut(name) {
            for field in fields.split_whitespace() {
                mark_secret(schema, field);
            }
        }
    }
}

// References are marked on the owning component. Tagged variants and
// flattened structs can have more than one inline object at the same level.
fn mark_secret(schema: &mut RefOr<Schema>, field: &str) {
    let RefOr::T(schema) = schema else { return };
    let alternatives = match schema {
        Schema::OneOf(s) => &mut s.items,
        Schema::AnyOf(s) => &mut s.items,
        Schema::AllOf(s) => &mut s.items,
        Schema::Object(s) => {
            if let Some(RefOr::T(property)) = s.properties.get_mut(field) {
                let extensions = match property {
                    Schema::Object(s) => &mut s.extensions,
                    Schema::Array(s) => &mut s.extensions,
                    Schema::OneOf(s) => &mut s.extensions,
                    Schema::AnyOf(s) => &mut s.extensions,
                    Schema::AllOf(s) => &mut s.extensions,
                    _ => return,
                };
                extensions
                    .get_or_insert_default()
                    .insert("x-nyxid-secret".into(), json!(true));
            }
            return;
        }
        _ => return,
    };
    for alternative in alternatives {
        mark_secret(alternative, field);
    }
}

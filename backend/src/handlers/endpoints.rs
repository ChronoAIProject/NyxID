use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::service_endpoint::{EndpointRisk, OperationResponseContract};
use crate::mw::auth::AuthUser;
use crate::services::service_endpoint_service::{
    EndpointInput, EndpointUpdate, validate_request_content_type, validate_response_contract,
};
use crate::services::{openapi_parser, service_endpoint_service};

use super::services_helpers::{fetch_service, require_http_service};

// --- Request / Response types ---

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateEndpointRequest {
    pub data_scope: Option<crate::models::service_endpoint::DataScope>,
    pub cost_class: Option<crate::models::service_endpoint::CostClass>,
    pub execution: Option<crate::models::service_endpoint::ExecutionKind>,

    pub target_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub method: String,
    pub path: String,
    pub parameters: Option<serde_json::Value>,
    pub request_body_schema: Option<serde_json::Value>,
    pub request_content_type: Option<String>,
    pub request_body_required: Option<bool>,
    pub response_description: Option<String>,
    pub response: Option<OperationResponseContract>,
    pub risk: Option<EndpointRisk>,
    pub supports_idempotency_key: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateEndpointRequest {
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub data_scope: Option<Option<crate::models::service_endpoint::DataScope>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub cost_class: Option<Option<crate::models::service_endpoint::CostClass>>,
    pub execution: Option<crate::models::service_endpoint::ExecutionKind>,

    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub target_id: Option<Option<String>>,
    pub name: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub description: Option<Option<String>>,
    pub method: Option<String>,
    pub path: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub parameters: Option<Option<serde_json::Value>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub request_body_schema: Option<Option<serde_json::Value>>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub request_content_type: Option<Option<String>>,
    pub request_body_required: Option<bool>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub response_description: Option<Option<String>>,
    pub response: Option<OperationResponseContract>,
    #[serde(
        default,
        deserialize_with = "crate::models::nullable_field::deserialize"
    )]
    pub risk: Option<Option<EndpointRisk>>,
    pub supports_idempotency_key: Option<bool>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct EndpointResponse {
    pub publication: crate::models::service_endpoint::PublicationState,
    pub data_scope: Option<crate::models::service_endpoint::DataScope>,
    pub cost_class: Option<crate::models::service_endpoint::CostClass>,
    pub execution: crate::models::service_endpoint::ExecutionKind,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub id: String,
    pub service_id: String,
    pub name: String,
    pub description: Option<String>,
    pub method: String,
    pub path: String,
    pub parameters: Option<serde_json::Value>,
    pub request_body_schema: Option<serde_json::Value>,
    pub request_content_type: Option<String>,
    pub request_body_required: bool,
    pub response_description: Option<String>,
    pub response: OperationResponseContract,
    pub risk: Option<EndpointRisk>,
    pub supports_idempotency_key: bool,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Serialize)]
pub struct EndpointListResponse {
    pub endpoints: Vec<EndpointResponse>,
}

#[derive(Debug, Serialize)]
pub struct DeleteEndpointResponse {
    pub message: String,
}

#[derive(Debug, Serialize)]
pub struct DiscoverEndpointsResponse {
    pub withdrawn: Vec<String>,
    pub endpoints: Vec<EndpointResponse>,
    pub message: String,
}

// --- Validation helpers ---

const VALID_METHODS: &[&str] = &["GET", "POST", "PUT", "DELETE", "PATCH"];

fn validate_endpoint_name(name: &str) -> AppResult<()> {
    if name.is_empty() || name.len() > 100 {
        return Err(AppError::ValidationError(
            "name must be between 1 and 100 characters".to_string(),
        ));
    }

    let valid = name.chars().enumerate().all(|(i, c)| {
        if i == 0 {
            c.is_ascii_lowercase()
        } else {
            c.is_ascii_alphanumeric() || c == '_'
        }
    });

    if !valid {
        return Err(AppError::ValidationError(
            "name must match ^[a-z][a-zA-Z0-9_]*$ (case-sensitive MCP tool name)".to_string(),
        ));
    }

    Ok(())
}

fn validate_method(method: &str) -> AppResult<()> {
    let upper = method.to_uppercase();
    if !VALID_METHODS.contains(&upper.as_str()) {
        return Err(AppError::ValidationError(format!(
            "method must be one of: {}",
            VALID_METHODS.join(", ")
        )));
    }
    Ok(())
}

fn validate_path(path: &str) -> AppResult<()> {
    if !path.starts_with('/') {
        return Err(AppError::ValidationError(
            "path must start with /".to_string(),
        ));
    }
    if path.len() > 2048 {
        return Err(AppError::ValidationError(
            "path must not exceed 2048 characters".to_string(),
        ));
    }
    Ok(())
}

fn endpoint_to_response(e: crate::models::service_endpoint::ServiceEndpoint) -> EndpointResponse {
    let request_body_required = e.effective_request_body_required();

    EndpointResponse {
        publication: e.publication,
        data_scope: e.data_scope,
        cost_class: e.cost_class,
        execution: e.execution,
        target_id: e.target_id,
        id: e.id,
        service_id: e.service_id,
        name: e.name,
        description: e.description,
        method: e.method,
        path: e.path,
        parameters: e.parameters,
        request_body_schema: e.request_body_schema,
        request_content_type: e.request_content_type,
        request_body_required,
        response_description: e.response_description,
        response: e.response,
        risk: e.risk,
        supports_idempotency_key: e.supports_idempotency_key,
        is_active: e.is_active,
        created_at: e.created_at.to_rfc3339(),
        updated_at: e.updated_at.to_rfc3339(),
    }
}

// --- Handlers ---

/// GET /api/v1/services/{service_id}/endpoints
///
/// List the active endpoints of a service the caller may read (catalog read
/// policy); row writers also see inactive endpoints.
pub async fn list_endpoints(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Json<EndpointListResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    crate::services::platform_key_service::require_ordinary_use(&service)?;
    let may_write =
        super::services_helpers::may_write_catalog_row(&state, &auth_user, &service).await?;
    if !may_write {
        super::services_helpers::require_catalog_read_policy(&state, &auth_user, &service).await?;
    }
    // Type errors only after authorization, so unreadable rows stay 404.
    require_http_service(&service)?;
    let endpoints = if may_write {
        service_endpoint_service::list_all_endpoints(&state.db, &service_id).await?
    } else {
        service_endpoint_service::list_endpoints(&state.db, &service_id).await?
    };
    let items: Vec<EndpointResponse> = endpoints
        .into_iter()
        .filter(|endpoint| {
            crate::services::agent_operation_scope_service::service_endpoint_visible(
                &auth_user.assistant_operation_scopes,
                &service_id,
                &endpoint.id,
                &endpoint.method,
                &endpoint.path,
            )
        })
        .map(endpoint_to_response)
        .collect();

    Ok(Json(EndpointListResponse { endpoints: items }))
}

/// POST /api/v1/services/{service_id}/endpoints
///
/// Create a new endpoint. Admin or service creator.
pub async fn create_endpoint(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
    Json(body): Json<CreateEndpointRequest>,
) -> AppResult<Json<EndpointResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    require_http_service(&service)?;
    let mutation_authority = crate::services::catalog_mutation_service::Authority {
        catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
        catalog_base_url: state.config.base_url.clone(),
        actor: crate::services::audit_service::AuditActor::from_auth_user(&auth_user),
        first_party_human: super::login_client_context::require_first_party_human(&auth_user)
            .is_ok(),
        privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
        admin_required: super::services_helpers::is_admin(&state, &auth_user).await?,
    };
    let _manager = if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool
    {
        super::catalog_authority::require_tool_writer(&state, &auth_user, Some(&service)).await?
            == super::catalog_authority::CatalogAuthority::ToolsManager
    } else {
        super::catalog_authority::require_catalog_row_writer(&state, &auth_user, &service).await?;
        false
    };

    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool
        && body.target_id.is_some()
    {
        super::services_helpers::require_admin(&state, &auth_user).await?;
    }
    validate_endpoint_name(&body.name)?;
    validate_method(&body.method)?;
    validate_path(&body.path)?;
    if let Some(content_type) = body.request_content_type.as_deref() {
        validate_request_content_type(content_type)?;
    }
    if let Some(response) = body.response.as_ref() {
        validate_response_contract(response)?;
    }

    let input = EndpointInput {
        data_scope: body.data_scope,
        cost_class: body.cost_class,
        execution: body.execution.unwrap_or_default(),
        async_operation: None,
        target_id: body.target_id,
        request_body_required: body
            .request_body_required
            .unwrap_or(body.request_body_schema.is_some() || body.request_content_type.is_some()),
        name: body.name,
        description: body.description,
        method: body.method,
        path: body.path,
        parameters: body.parameters,
        request_body_schema: body.request_body_schema,
        request_content_type: body.request_content_type,
        response_description: body.response_description,
        response: body.response.unwrap_or_default(),
        risk: body.risk,
        supports_idempotency_key: body.supports_idempotency_key.unwrap_or(false),
    };

    let name = input.name.clone();
    let (rows, _) = service_endpoint_service::commit_mutation(
        &state.db,
        &service,
        Some(&mutation_authority),
        service_endpoint_service::Mutation::Create(input),
        state.audit_chain_hmac_key.as_ref().as_ref(),
    )
    .await?;
    let endpoint = rows
        .into_iter()
        .find(|row| row.name == name)
        .ok_or_else(|| AppError::Internal("Created operation missing".into()))?;

    tracing::info!(
        endpoint_id = %endpoint.id,
        service_id = %service_id,
        created_by = %auth_user.user_id,
        "Endpoint created"
    );

    Ok(Json(endpoint_to_response(endpoint)))
}

/// PUT /api/v1/services/{service_id}/endpoints/{endpoint_id}
///
/// Update an existing endpoint. Admin or service creator.
pub async fn update_endpoint(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((service_id, endpoint_id)): Path<(String, String)>,
    Json(body): Json<UpdateEndpointRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let service = fetch_service(&state, &service_id).await?;
    require_http_service(&service)?;
    let mutation_authority = crate::services::catalog_mutation_service::Authority {
        catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
        catalog_base_url: state.config.base_url.clone(),
        actor: crate::services::audit_service::AuditActor::from_auth_user(&auth_user),
        first_party_human: super::login_client_context::require_first_party_human(&auth_user)
            .is_ok(),
        privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
        admin_required: super::services_helpers::is_admin(&state, &auth_user).await?,
    };
    let _manager = if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool
    {
        super::catalog_authority::require_tool_writer(&state, &auth_user, Some(&service)).await?
            == super::catalog_authority::CatalogAuthority::ToolsManager
    } else {
        super::catalog_authority::require_catalog_row_writer(&state, &auth_user, &service).await?;
        false
    };

    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool
        && body.is_active.is_some()
    {
        return Err(AppError::ValidationError(
            "Use the publication route to enable or pause tool operations".into(),
        ));
    }
    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool
        && body.target_id.is_some()
    {
        super::services_helpers::require_admin(&state, &auth_user).await?;
    }
    if let Some(ref name) = body.name {
        validate_endpoint_name(name)?;
    }
    if let Some(ref method) = body.method {
        validate_method(method)?;
    }
    if let Some(ref path) = body.path {
        validate_path(path)?;
    }
    if let Some(Some(content_type)) = body.request_content_type.as_ref() {
        validate_request_content_type(content_type)?;
    }
    if let Some(response) = body.response.as_ref() {
        validate_response_contract(response)?;
    }

    let updates = EndpointUpdate {
        data_scope: body.data_scope,
        cost_class: body.cost_class,
        execution: body.execution,
        target_id: body.target_id,
        name: body.name,
        description: body.description,
        method: body.method,
        path: body.path,
        parameters: body.parameters,
        request_body_schema: body.request_body_schema,
        request_content_type: body.request_content_type,
        request_body_required: body.request_body_required,
        response_description: body.response_description,
        response: body.response,
        risk: body.risk,
        supports_idempotency_key: body.supports_idempotency_key,
        is_active: body.is_active,
    };

    service_endpoint_service::commit_mutation(
        &state.db,
        &service,
        Some(&mutation_authority),
        service_endpoint_service::Mutation::Update(endpoint_id.clone(), updates),
        state.audit_chain_hmac_key.as_ref().as_ref(),
    )
    .await?;

    tracing::info!(
        endpoint_id = %endpoint_id,
        service_id = %service_id,
        updated_by = %auth_user.user_id,
        "Endpoint updated"
    );

    Ok(Json(serde_json::json!({ "message": "Endpoint updated" })))
}

/// DELETE /api/v1/services/{service_id}/endpoints/{endpoint_id}
///
/// Delete an endpoint. Admin or service creator.
pub async fn delete_endpoint(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((service_id, endpoint_id)): Path<(String, String)>,
) -> AppResult<Json<DeleteEndpointResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    require_http_service(&service)?;
    let mutation_authority = crate::services::catalog_mutation_service::Authority {
        catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
        catalog_base_url: state.config.base_url.clone(),
        actor: crate::services::audit_service::AuditActor::from_auth_user(&auth_user),
        first_party_human: super::login_client_context::require_first_party_human(&auth_user)
            .is_ok(),
        privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
        admin_required: super::services_helpers::is_admin(&state, &auth_user).await?,
    };
    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
        super::login_client_context::require_first_party_human(&auth_user)?;
        super::services_helpers::require_admin(&state, &auth_user).await?;
    } else {
        super::catalog_authority::require_catalog_row_writer(&state, &auth_user, &service).await?;
    }

    service_endpoint_service::commit_mutation(
        &state.db,
        &service,
        Some(&mutation_authority),
        service_endpoint_service::Mutation::Delete(endpoint_id.clone()),
        state.audit_chain_hmac_key.as_ref().as_ref(),
    )
    .await?;

    tracing::info!(
        endpoint_id = %endpoint_id,
        service_id = %service_id,
        deleted_by = %auth_user.user_id,
        "Endpoint deleted"
    );

    Ok(Json(DeleteEndpointResponse {
        message: "Endpoint deleted".to_string(),
    }))
}

/// POST /api/v1/services/{service_id}/discover-endpoints
///
/// Fetch the service's OpenAPI spec URL, parse the OpenAPI/Swagger spec,
/// and bulk upsert discovered endpoints. Admin or service creator.
pub async fn discover_endpoints(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Json<DiscoverEndpointsResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    require_http_service(&service)?;
    let mutation_authority = crate::services::catalog_mutation_service::Authority {
        catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
        catalog_base_url: state.config.base_url.clone(),
        actor: crate::services::audit_service::AuditActor::from_auth_user(&auth_user),
        first_party_human: super::login_client_context::require_first_party_human(&auth_user)
            .is_ok(),
        privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
        admin_required: super::services_helpers::is_admin(&state, &auth_user).await?,
    };
    let tool = service.offering_kind == crate::models::downstream_service::OfferingKind::Tool;
    if tool {
        super::catalog_authority::require_tool_writer(&state, &auth_user, Some(&service)).await?;
    } else {
        super::catalog_authority::require_catalog_row_writer(&state, &auth_user, &service).await?;
    }

    let api_spec_url = service
        .openapi_spec_url
        .as_ref()
        .ok_or_else(|| AppError::BadRequest("Service has no openapi_spec_url configured".into()))?;
    let parsed = openapi_parser::parse_openapi_spec(
        service.approved_private_base_url.as_deref(),
        &service.base_url,
        api_spec_url,
    )
    .await?;

    for endpoint in &parsed {
        if let Some(content_type) = endpoint.request_content_type.as_deref() {
            validate_request_content_type(content_type)?;
        }
        validate_response_contract(&endpoint.response)?;
    }

    let mut inputs: Vec<EndpointInput> = parsed
        .into_iter()
        .map(|p| EndpointInput {
            data_scope: None,
            cost_class: None,
            execution: Default::default(),
            async_operation: None,
            target_id: None,
            name: p.name,
            description: p.description,
            method: p.method,
            path: p.path,
            parameters: p.parameters,
            request_body_schema: p.request_body_schema,
            request_content_type: p.request_content_type,
            request_body_required: p.request_body_required,
            response_description: None,
            response: p.response,
            risk: p.risk,
            supports_idempotency_key: p.supports_idempotency_key,
        })
        .collect();
    crate::services::catalog_spec_sync::annotate_hosted_async_inputs(api_spec_url, &mut inputs)?;

    let count = inputs.len();
    let (endpoints, withdrawn) = service_endpoint_service::commit_mutation(
        &state.db,
        &service,
        Some(&mutation_authority),
        service_endpoint_service::Mutation::Reconcile {
            inputs,
            authoritative: true,
        },
        state.audit_chain_hmac_key.as_ref().as_ref(),
    )
    .await?;

    tracing::info!(
        service_id = %service_id,
        endpoint_count = count,
        discovered_by = %auth_user.user_id,
        "Endpoints discovered from OpenAPI spec"
    );

    let items: Vec<EndpointResponse> = endpoints.into_iter().map(endpoint_to_response).collect();

    Ok(Json(DiscoverEndpointsResponse {
        withdrawn,
        message: format!("{count} endpoints discovered and synced"),
        endpoints: items,
    }))
}

#[cfg(test)]
mod tests {
    use chrono::Utc;

    use super::*;
    use crate::errors::AppError;
    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, test_helpers::dummy_service,
    };
    use crate::models::service_endpoint::ServiceEndpoint;
    use crate::test_utils::{connect_test_database, test_app_state, test_auth_user};

    #[test]
    fn endpoint_update_distinguishes_omitted_and_cleared_fields() {
        let unchanged: UpdateEndpointRequest =
            serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(unchanged.description.is_none());
        assert!(unchanged.parameters.is_none());
        let cleared: UpdateEndpointRequest = serde_json::from_value(serde_json::json!({
            "description": null, "parameters": null, "request_body_schema": null,
            "request_content_type": null, "response_description": null, "risk": null
        }))
        .unwrap();
        assert_eq!(cleared.description, Some(None));
        assert_eq!(cleared.parameters, Some(None));
        assert_eq!(cleared.request_body_schema, Some(None));
        assert_eq!(cleared.request_content_type, Some(None));
        assert_eq!(cleared.response_description, Some(None));
        assert!(matches!(cleared.risk, Some(None)));
    }

    #[test]
    fn manual_endpoint_names_preserve_protocol_case() {
        for name in [
            "replyToEvent",
            "updateMessage",
            "sendTyping",
            "readEventContext",
            "legacy_name_1",
        ] {
            super::validate_endpoint_name(name).expect("valid case-sensitive protocol name");
        }
        for name in [
            "",
            "1tool",
            "Tool",
            "tool/name",
            "tool name",
            "tool\nname",
            "töol",
        ] {
            assert!(super::validate_endpoint_name(name).is_err());
        }
        assert!(super::validate_endpoint_name(&"a".repeat(100)).is_ok());
        assert!(super::validate_endpoint_name(&"a".repeat(101)).is_err());
    }

    #[test]
    fn validate_request_content_type_accepts_valid_values() {
        validate_request_content_type("application/zip").expect("zip should be valid");
        validate_request_content_type("application/json; charset=utf-8")
            .expect("parameterized content type should be valid");
        validate_request_content_type("*/*").expect("wildcard content type should be valid");
    }

    #[test]
    fn validate_request_content_type_rejects_invalid_values() {
        let empty = validate_request_content_type("   ")
            .expect_err("empty content types should be rejected");
        assert!(
            matches!(empty, AppError::ValidationError(message) if message.contains("must not be empty"))
        );

        let invalid = validate_request_content_type("application/json\nx-bad: nope")
            .expect_err("invalid header values should be rejected");
        assert!(
            matches!(invalid, AppError::ValidationError(message) if message.contains("valid HTTP content type"))
        );
    }

    #[test]
    fn validate_response_contract_rejects_invalid_media_types() {
        let response = crate::models::service_endpoint::OperationResponseContract {
            content_types: vec!["application/json\nx-invalid: true".to_string()],
            binary_artifact: Some(false),
        };
        assert!(validate_response_contract(&response).is_err());
    }

    #[test]
    fn endpoint_to_response_uses_effective_request_body_required() {
        let endpoint = ServiceEndpoint {
            data_scope: None,
            cost_class: None,
            execution: Default::default(),
            publication: Default::default(),
            async_operation: None,
            target_id: None,
            id: uuid::Uuid::new_v4().to_string(),
            service_id: uuid::Uuid::new_v4().to_string(),
            name: "list_users".to_string(),
            description: Some("List users".to_string()),
            method: "GET".to_string(),
            path: "/users".to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: None,
            request_body_required: true,
            response_description: None,
            response: Default::default(),
            risk: None,
            supports_idempotency_key: false,
            is_active: true,
            operation_generation: 1,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let response = endpoint_to_response(endpoint);
        assert!(!response.request_body_required);
    }

    #[tokio::test]
    async fn lark_base_write_rollback_admin_deletes_seeded_attachment_operations_for_all_four_slugs()
     {
        use crate::models::user::{User, UserType};
        use crate::test_utils::{connect_transaction_test_database, test_user};

        let db = connect_transaction_test_database("lark_rollback_endpoint_delete").await;
        crate::test_utils::init_test_audit_chain_hmac_key();
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        let admin_id = uuid::Uuid::new_v4().to_string();
        let mut admin = test_user(&admin_id, UserType::Person);
        admin.is_admin = true;
        // Platform authority comes from the seeded Admin role, not the legacy flag.
        admin.role_ids.push(
            crate::services::role_service::get_platform_role_ids(&db)
                .await
                .unwrap()
                .admin,
        );
        db.collection::<User>(crate::models::user::COLLECTION_NAME)
            .insert_one(admin)
            .await
            .unwrap();
        let mut services = Vec::new();
        for slug in ["api-lark", "api-lark-bot", "api-feishu", "api-feishu-bot"] {
            let mut service = dummy_service();
            service.id = uuid::Uuid::new_v4().to_string();
            service.slug = slug.into();
            service.created_by = "system".into();
            db.collection::<crate::models::downstream_service::DownstreamService>(
                DOWNSTREAM_SERVICES,
            )
            .insert_one(&service)
            .await
            .unwrap();
            services.push(service);
        }
        crate::services::catalog_spec_sync::sync_seeded_service_endpoints(&db)
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        for service in &services {
            let before = list_endpoints(
                State(state.clone()),
                test_auth_user(&admin_id),
                Path(service.id.clone()),
            )
            .await
            .unwrap()
            .0
            .endpoints;
            let mut deleted = Vec::new();
            for endpoint in &before {
                if matches!(
                    endpoint.name.as_str(),
                    "bitable_media_upload" | "bitable_record_create_with_attachments"
                ) {
                    let response = delete_endpoint(
                        State(state.clone()),
                        test_auth_user(&admin_id),
                        Path((service.id.clone(), endpoint.id.clone())),
                    )
                    .await
                    .unwrap();
                    assert_eq!(response.0.message, "Endpoint deleted");
                    deleted.push(endpoint.id.clone());
                }
            }
            assert_eq!(deleted.len(), 2, "{}", service.slug);
            let after = list_endpoints(
                State(state.clone()),
                test_auth_user(&admin_id),
                Path(service.id.clone()),
            )
            .await
            .unwrap()
            .0
            .endpoints;
            let expected: Vec<_> = before
                .iter()
                .filter(|endpoint| !deleted.contains(&endpoint.id))
                .map(|endpoint| serde_json::to_value(endpoint).unwrap())
                .collect();
            assert_eq!(
                serde_json::to_value(&after).unwrap(),
                serde_json::json!(expected)
            );
            for name in ["bitable_fields_list", "bitable_record_create"] {
                assert!(after.iter().any(|endpoint| endpoint.name == name));
            }
            for id in deleted {
                assert!(
                    db.collection::<ServiceEndpoint>(
                        crate::models::service_endpoint::COLLECTION_NAME
                    )
                    .find_one(mongodb::bson::doc! {"_id": id})
                    .await
                    .unwrap()
                    .is_none()
                );
            }
        }
        // A new-release startup restores the operations, so rollback must perform
        // its final absence check after the last new-release startup or resync.
        crate::services::catalog_spec_sync::sync_seeded_service_endpoints(&db)
            .await
            .unwrap();
        for service in services {
            assert_eq!(
                db.collection::<ServiceEndpoint>(crate::models::service_endpoint::COLLECTION_NAME)
                    .count_documents(mongodb::bson::doc! {
                        "service_id": service.id,
                        "name": {"$in": ["bitable_media_upload", "bitable_record_create_with_attachments"]}
                    })
                    .await
                    .unwrap(),
                2
            );
        }
    }

    #[tokio::test]
    async fn route_service_id_cannot_mutate_or_delete_another_services_endpoint() {
        let Some(db) = connect_test_database("endpoint_handler_owner_scope").await else {
            return;
        };
        let owner_id = uuid::Uuid::new_v4().to_string();
        let mut route_service = dummy_service();
        route_service.id = uuid::Uuid::new_v4().to_string();
        route_service.created_by = owner_id.clone();
        db.collection::<crate::models::downstream_service::DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&route_service)
            .await
            .unwrap();

        let other_service_id = uuid::Uuid::new_v4().to_string();
        let endpoint = service_endpoint_service::test_support::create_endpoint(
            &db,
            &other_service_id,
            EndpointInput {
                data_scope: None,
                cost_class: None,
                execution: Default::default(),
                async_operation: None,
                target_id: None,
                name: "other_endpoint".to_string(),
                description: None,
                method: "GET".to_string(),
                path: "/original".to_string(),
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: false,
                response_description: None,
                response: OperationResponseContract::default(),
                risk: None,
                supports_idempotency_key: false,
            },
        )
        .await
        .unwrap();
        let state = test_app_state(db.clone());

        let update_error = update_endpoint(
            State(state.clone()),
            test_auth_user(&owner_id),
            Path((route_service.id.clone(), endpoint.id.clone())),
            Json(UpdateEndpointRequest {
                data_scope: None,
                cost_class: None,
                execution: None,
                target_id: None,
                name: None,
                description: None,
                method: None,
                path: Some("/unauthorized".to_string()),
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: None,
                response_description: None,
                response: None,
                risk: None,
                supports_idempotency_key: None,
                is_active: None,
            }),
        )
        .await
        .expect_err("route service ownership must not authorize another endpoint");
        assert!(matches!(update_error, AppError::NotFound(_)));

        let delete_error = delete_endpoint(
            State(state),
            test_auth_user(&owner_id),
            Path((route_service.id, endpoint.id.clone())),
        )
        .await
        .expect_err("route service ownership must not authorize deleting another endpoint");
        assert!(matches!(delete_error, AppError::NotFound(_)));

        let persisted = db
            .collection::<ServiceEndpoint>(crate::models::service_endpoint::COLLECTION_NAME)
            .find_one(mongodb::bson::doc! { "_id": &endpoint.id })
            .await
            .unwrap()
            .expect("other service endpoint remains intact");
        assert_eq!(persisted.path, "/original");
        assert_eq!(persisted.operation_generation, 1);
    }

    #[tokio::test]
    async fn list_endpoints_reveals_templated_endpoint_for_literal_scope_rule() {
        use crate::models::{
            agent_operation_scope::{AgentOperationScope, OperationScopes, ScopedOperation},
            downstream_service::ProxyOperationRule,
        };
        let Some(db) = connect_test_database("endpoint_list_literal_scope_rule").await else {
            return;
        };
        let owner_id = uuid::Uuid::new_v4().to_string();
        let mut service = dummy_service();
        service.id = uuid::Uuid::new_v4().to_string();
        service.created_by = owner_id.clone();
        db.collection::<crate::models::downstream_service::DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .unwrap();

        for (name, method, path) in [
            ("camera_snapshot", "GET", "/api/{camera}/latest.jpg"),
            ("camera_reboot", "POST", "/api/{camera}/reboot"),
        ] {
            service_endpoint_service::test_support::create_endpoint(
                &db,
                &service.id,
                EndpointInput {
                    data_scope: None,
                    cost_class: None,
                    execution: Default::default(),
                    async_operation: None,
                    target_id: None,
                    name: name.into(),
                    description: None,
                    method: method.into(),
                    path: path.into(),
                    parameters: None,
                    request_body_schema: None,
                    request_content_type: None,
                    request_body_required: false,
                    response_description: None,
                    response: OperationResponseContract::default(),
                    risk: None,
                    supports_idempotency_key: false,
                },
            )
            .await
            .unwrap();
        }

        let state = test_app_state(db.clone());
        let mut auth = test_auth_user(&owner_id);
        auth.assistant_operation_scopes = OperationScopes::from([(
            service.id.clone(),
            AgentOperationScope {
                revision: 1,
                catalog_service_id: None,
                operations: vec![ScopedOperation {
                    endpoint_id: None,
                    rule: ProxyOperationRule {
                        method: "GET".into(),
                        path_template: "/api/front_door/latest.jpg".into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }],
            },
        )]);

        let listed = list_endpoints(State(state), auth, Path(service.id.clone()))
            .await
            .unwrap()
            .0
            .endpoints;
        assert_eq!(listed.len(), 1, "literal scope rule should reveal snapshot");
        assert_eq!(listed[0].name, "camera_snapshot");
        assert_eq!(listed[0].path, "/api/{camera}/latest.jpg");
    }
}

#[derive(Deserialize)]
pub struct PublicationRequest {
    pub state: crate::models::service_endpoint::PublicationState,
}

#[derive(Deserialize)]
pub struct BulkPublicationRequest {
    pub state: crate::models::service_endpoint::PublicationState,
    pub endpoint_names: Vec<String>,
}

/// Tool operations stay Admin-only. Other catalog operations may be paused or
/// published by anyone with catalog authority over the row.
async fn require_publication_writer(
    state: &AppState,
    auth_user: &AuthUser,
    service: &crate::models::downstream_service::DownstreamService,
) -> AppResult<()> {
    if service.offering_kind != crate::models::downstream_service::OfferingKind::Tool
        && super::catalog_authority::require_catalog_row_writer(state, auth_user, service)
            .await?
            .is_some()
    {
        return Ok(());
    }
    super::services_helpers::require_admin(state, auth_user).await
}

pub async fn change_publication(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path((service_id, endpoint_id)): Path<(String, String)>,
    Json(body): Json<PublicationRequest>,
) -> AppResult<Json<EndpointResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
        let authority =
            super::catalog_authority::require_tool_writer(&state, &auth_user, Some(&service))
                .await?;
        if authority == super::catalog_authority::CatalogAuthority::ToolsManager
            && body.state == crate::models::service_endpoint::PublicationState::Published
        {
            return Err(AppError::Forbidden(
                "Only an Admin may publish Tool operations".into(),
            ));
        }
    } else {
        require_publication_writer(&state, &auth_user, &service).await?;
    }
    require_http_service(&service)?;
    let mut rows = crate::services::tool_publication_service::change_publication(
        &state.db,
        &service,
        &crate::services::catalog_mutation_service::Authority {
            catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
            catalog_base_url: state.config.base_url.clone(),
            actor: crate::services::audit_service::AuditActor::from_auth_user(&auth_user),
            first_party_human: super::login_client_context::require_first_party_human(&auth_user)
                .is_ok(),
            privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
            admin_required: super::services_helpers::is_admin(&state, &auth_user).await?,
        },
        &[endpoint_id],
        body.state,
        state.audit_chain_hmac_key.as_ref().as_ref(),
    )
    .await?;
    Ok(Json(endpoint_to_response(rows.remove(0))))
}

pub async fn change_publication_bulk(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
    Json(body): Json<BulkPublicationRequest>,
) -> AppResult<Json<EndpointListResponse>> {
    let service = fetch_service(&state, &service_id).await?;
    if service.offering_kind == crate::models::downstream_service::OfferingKind::Tool {
        let authority =
            super::catalog_authority::require_tool_writer(&state, &auth_user, Some(&service))
                .await?;
        if authority == super::catalog_authority::CatalogAuthority::ToolsManager
            && body.state == crate::models::service_endpoint::PublicationState::Published
        {
            return Err(AppError::Forbidden(
                "Only an Admin may publish Tool operations".into(),
            ));
        }
    } else {
        require_publication_writer(&state, &auth_user, &service).await?;
    }
    require_http_service(&service)?;
    let ids = crate::services::tool_publication_service::ids_by_name(
        &state.db,
        &service_id,
        &body.endpoint_names,
    )
    .await?;
    let rows = crate::services::tool_publication_service::change_publication(
        &state.db,
        &service,
        &crate::services::catalog_mutation_service::Authority {
            catalog_base_aliases: state.config.domain_aliases.base_urls.clone(),
            catalog_base_url: state.config.base_url.clone(),
            actor: crate::services::audit_service::AuditActor::from_auth_user(&auth_user),
            first_party_human: super::login_client_context::require_first_party_human(&auth_user)
                .is_ok(),
            privileged_mfa_denied: super::admin_helpers::privileged_mfa_denied(&state, &auth_user),
            admin_required: super::services_helpers::is_admin(&state, &auth_user).await?,
        },
        &ids,
        body.state,
        state.audit_chain_hmac_key.as_ref().as_ref(),
    )
    .await?;
    Ok(Json(EndpointListResponse {
        endpoints: rows.into_iter().map(endpoint_to_response).collect(),
    }))
}

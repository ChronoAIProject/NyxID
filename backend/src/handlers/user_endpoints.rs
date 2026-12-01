use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use mongodb::bson::{self, doc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::user_endpoint::{COLLECTION_NAME as USER_ENDPOINTS, UserEndpoint};
use crate::models::user_service::COLLECTION_NAME as USER_SERVICES;
use crate::mw::auth::AuthUser;
use crate::services::{
    api_docs_service, openapi_parser, org_service, user_endpoint_service, user_service_service,
};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};

/// Load an endpoint the actor may read. Unauthorized access is
/// not-found-shaped so existence is not leaked.
///
/// `OrgMembership.allowed_service_ids` is keyed by `UserService.id`, not
/// by endpoint id. We translate by looking up every UserService that
/// references this endpoint and gating on `allows_any_resource`. An
/// orphan endpoint (referenced by zero services) is treated as a
/// scope-less resource: only Direct owners or unscoped admins can touch
/// it, since a scoped admin has no concrete claim to it.
async fn load_readable_endpoint(
    state: &AppState,
    actor: &str,
    endpoint_id: &str,
    api_key_scope: Option<&[String]>,
) -> AppResult<UserEndpoint> {
    let endpoint =
        crate::services::service_history::collection::<UserEndpoint>(&state.db, USER_ENDPOINTS)
            .find_one(doc! { "_id": endpoint_id })
            .await?
            .ok_or_else(|| AppError::NotFound("Endpoint not found".to_string()))?;

    let access = org_service::resolve_owner_access(&state.db, actor, &endpoint.user_id).await?;
    if !access.can_read() {
        return Err(AppError::NotFound("Endpoint not found".to_string()));
    }
    let mut backing_service_ids = user_service_service::user_service_ids_for_endpoint(
        &state.db,
        &endpoint.user_id,
        &endpoint.id,
    )
    .await?;
    if !access.allows_any_resource(&backing_service_ids) {
        return Err(AppError::NotFound("Endpoint not found".to_string()));
    }
    // Both authorities must cover the same backing service; separate matches
    // on a shared endpoint/credential must not combine disjoint scopes.
    if api_key_scope.is_some() {
        backing_service_ids.retain(|id| access.allows_resource(id));
    }
    crate::services::key_service::ensure_api_key_service_scope(
        api_key_scope,
        &backing_service_ids,
    )?;
    Ok(endpoint)
}

/// Resolve which user_id owns this endpoint and whether the actor may
/// modify it. Returns the effective owner_id (may be an org user id) for
/// downstream service calls. Errors out as Forbidden / NotFound otherwise.
async fn resolve_endpoint_write_owner(
    state: &AppState,
    actor: &str,
    endpoint_id: &str,
) -> AppResult<String> {
    let endpoint = load_readable_endpoint(state, actor, endpoint_id, None).await?;
    let access = org_service::resolve_owner_access(&state.db, actor, &endpoint.user_id).await?;
    if !access.can_write() {
        return Err(AppError::OrgRoleInsufficient(
            "you do not have permission to modify this endpoint".to_string(),
        ));
    }
    Ok(endpoint.user_id)
}

async fn endpoint_is_only_node_routed(
    state: &AppState,
    owner_id: &str,
    endpoint_id: &str,
) -> AppResult<bool> {
    let services = crate::services::service_history::collection::<mongodb::bson::Document>(
        &state.db,
        USER_SERVICES,
    );
    let total_count = services
        .count_documents(doc! { "user_id": owner_id, "endpoint_id": endpoint_id })
        .await?;
    if total_count == 0 {
        return Ok(false);
    }

    let direct_count = services
        .count_documents(doc! {
            "user_id": owner_id,
            "endpoint_id": endpoint_id,
            "$or": [
                { "node_id": { "$exists": false } },
                { "node_id": bson::Bson::Null },
                { "node_id": "" },
            ],
        })
        .await?;

    Ok(direct_count == 0)
}

#[derive(Deserialize, ToSchema)]
pub struct UpdateEndpointRequest {
    pub url: Option<String>,
    pub label: Option<String>,
    /// Optional OpenAPI spec URL for endpoint discovery. Sending `""`
    /// clears the field; omitting leaves the current value untouched.
    pub openapi_spec_url: Option<String>,
    /// Absent = leave unchanged; [] = clear; non-empty = replace.
    pub recommended_skills: Option<Vec<String>>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EndpointResponse {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub node_target_sync: Vec<crate::services::node_target_service::TargetSync>,
    pub id: String,
    pub label: String,
    /// Omitted when the endpoint belongs to an auto-connected service.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub auto_connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_service_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openapi_spec_url: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Authorization evidence for one user endpoint — the minimal projection of
/// [`EndpointResponse`] that an assistant-action postcondition reader consumes.
///
/// The full detail response carries user-controlled free text (`label`) and a
/// user-typed `url`. Either can match the reader's secret-shape scan
/// (`Bearer\s+\S+`, `nyxid_` prefixes), so a legitimately labelled endpoint
/// would become permanently unverifiable. This projection keeps only ids,
/// booleans, and RFC 3339 timestamps.
///
/// Every property is serialized unconditionally. Readers distinguish an
/// explicit `null` from a missing property, so `catalog_service_id` is never
/// `skip_serializing_if`.
#[derive(Debug, Serialize, ToSchema)]
pub struct EndpointAuthorizationEvidenceResponse {
    pub id: String,
    pub auto_connected: bool,
    pub catalog_service_id: Option<String>,
    pub updated_at: String,
}

impl EndpointAuthorizationEvidenceResponse {
    /// Project the full detail response down to authorization evidence.
    ///
    /// Derived from [`EndpointResponse`] so the two representations cannot
    /// drift on shared properties.
    pub fn from_endpoint_response(response: EndpointResponse) -> Self {
        Self {
            id: response.id,
            auto_connected: response.auto_connected,
            catalog_service_id: response.catalog_service_id,
            updated_at: response.updated_at,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct EndpointListResponse {
    pub endpoints: Vec<EndpointResponse>,
}

#[derive(Debug, Deserialize, IntoParams)]
pub struct EndpointListQuery {
    /// When set, list endpoints owned by the given org instead of the
    /// caller's personal endpoints. Caller must be an admin of the org
    /// (admin role required so orphan endpoints blocking org deletion
    /// can be cleaned up, matching the `?org_id=` contract on other
    /// org-scoped list endpoints).
    pub org_id: Option<String>,
}

#[utoipa::path(
    get,
    path = "/api/v1/endpoints",
    params(EndpointListQuery),
    responses(
        (status = 200, description = "List of user endpoints", body = EndpointListResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 403, description = "Not an admin of the target org", body = crate::errors::ErrorResponse),
        (status = 404, description = "Org not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Endpoints"
)]
/// GET /api/v1/endpoints
///
/// API-key readable, filtered to allowed backing services for restricted keys.
/// Org-owned keys act as the org. Defaults to the actor's own endpoints. Pass
/// `?org_id=<id>` to list endpoints owned by an org (the caller must be
/// an admin of that org). This is how admins discover orphan endpoints
/// that block org deletion (issue #365).
pub async fn list_endpoints(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Query(query): Query<EndpointListQuery>,
) -> AppResult<Json<EndpointListResponse>> {
    let actor = auth_user.user_id.to_string();
    let (user_id_str, access) = if let Some(target_org_id) = query.org_id.as_deref() {
        let access = org_service::resolve_owner_access(&state.db, &actor, target_org_id).await?;
        if !access.can_write() {
            return Err(AppError::OrgRoleInsufficient(
                "admin access to the target org is required to list its endpoints".to_string(),
            ));
        }
        (target_org_id.to_string(), access)
    } else {
        (actor, org_service::OwnerAccess::Direct)
    };
    let mut endpoints = user_endpoint_service::list_endpoints(&state.db, &user_id_str).await?;
    if let Some(scope) = auth_user.api_key_service_scope().or(access.service_scope()) {
        let scope: Vec<String> = scope
            .iter()
            .filter(|id| access.allows_resource(id))
            .cloned()
            .collect();
        let references = user_service_service::inventory_references_for_services(
            &state.db,
            &user_id_str,
            &scope,
        )
        .await?;
        endpoints.retain(|endpoint| references.endpoint_ids.contains(&endpoint.id));
    }
    let auto_connected_ids =
        user_service_service::auto_connected_endpoint_ids(&state.db, &user_id_str).await?;
    let items = endpoints
        .into_iter()
        .map(|endpoint| {
            let auto_connected = auto_connected_ids.contains(&endpoint.id);
            endpoint_response(endpoint, auto_connected)
        })
        .collect();
    Ok(Json(EndpointListResponse { endpoints: items }))
}

#[utoipa::path(
    put,
    path = "/api/v1/endpoints/{endpoint_id}",
    params(
        ("endpoint_id" = String, Path, description = "User endpoint ID")
    ),
    request_body = UpdateEndpointRequest,
    responses(
        (status = 200, description = "Updated endpoint", body = EndpointResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 403, description = "Auto-connected endpoint is platform managed", body = crate::errors::ErrorResponse),
        (status = 404, description = "Endpoint not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Endpoints"
)]
/// PUT /api/v1/endpoints/{endpoint_id}
pub async fn update_endpoint(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(endpoint_id): Path<String>,
    Json(mut body): Json<UpdateEndpointRequest>,
) -> AppResult<Json<EndpointResponse>> {
    let actor = auth_user.user_id.to_string();
    let owner_id = resolve_endpoint_write_owner(&state, &actor, &endpoint_id).await?;
    user_service_service::ensure_user_managed_endpoint(&state.db, &owner_id, &endpoint_id).await?;

    if let Some(raw_url) = body.url.take() {
        body.url = Some(
            user_endpoint_service::normalize_endpoint_url_for_update(
                &state.db,
                &owner_id,
                &endpoint_id,
                &raw_url,
            )
            .await?,
        );
    }

    if let Some(url) = body.url.as_deref()
        && !endpoint_is_only_node_routed(&state, &owner_id, &endpoint_id).await?
    {
        crate::services::url_validation::validate_user_endpoint_url(
            url,
            state.config.is_production(),
            "endpoint_url",
        )
        .await?;
    }

    let spec_update = match body.openapi_spec_url.as_deref() {
        None => user_endpoint_service::OpenApiSpecUrlUpdate::Leave,
        Some(s) if s.trim().is_empty() => user_endpoint_service::OpenApiSpecUrlUpdate::Clear,
        Some(s) => user_endpoint_service::OpenApiSpecUrlUpdate::Set(s),
    };
    // Three-state like openapi_spec_url: absent = leave, [] = clear,
    // non-empty list = set.
    let skills_update = match body.recommended_skills.clone() {
        None => user_endpoint_service::RecommendedSkillsUpdate::Leave,
        Some(skills) if skills.is_empty() => user_endpoint_service::RecommendedSkillsUpdate::Clear,
        Some(skills) => user_endpoint_service::RecommendedSkillsUpdate::Set(skills),
    };
    // Validate all fields before a strict clear can touch local metadata.
    user_endpoint_service::build_endpoint_update(
        body.url.as_deref(),
        body.label.as_deref(),
        spec_update,
        skills_update.clone(),
    )?;
    let migration = if let Some(url) = body.url.as_deref() {
        let migration = crate::services::node_target_service::Migration::prepare(
            &state.db,
            &actor,
            &owner_id,
            &endpoint_id,
            url,
        )
        .await?;
        migration.before_commit(&state.node_ws_manager).await?;
        Some(migration)
    } else {
        None
    };
    if let Some(migration) = &migration {
        migration
            .commit(&state.db, body.label.as_deref(), spec_update, skills_update)
            .await?;
    } else {
        user_endpoint_service::update_endpoint(
            &state.db,
            &owner_id,
            &endpoint_id,
            body.url.as_deref(),
            body.label.as_deref(),
            spec_update,
            skills_update,
        )
        .await?;
    }

    let ep = user_endpoint_service::get_endpoint(&state.db, &owner_id, &endpoint_id).await?;

    // Telemetry: endpoint.updated. `endpoint_type` is "catalog" when this
    // endpoint was auto-provisioned from a catalog template (i.e. has a
    // `catalog_service_id`), else "custom" for user-defined URLs.
    let endpoint_type = if ep.catalog_service_id.is_some() {
        "catalog"
    } else {
        "custom"
    };
    emit_event(
        state.telemetry.as_deref(),
        &actor,
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::EndpointUpdated {
            endpoint_type: endpoint_type.to_string(),
        },
    )
    .await;

    let mut response = endpoint_response(ep, false);
    if let Some(migration) = migration {
        response.node_target_sync = migration
            .after_commit(
                &state.db,
                &state.node_ws_manager,
                crate::services::audit_service::AuditActor::from_auth_user(&auth_user),
            )
            .await;
    }
    Ok(Json(response))
}

#[utoipa::path(
    delete,
    path = "/api/v1/endpoints/{endpoint_id}",
    params(
        ("endpoint_id" = String, Path, description = "User endpoint ID")
    ),
    responses(
        (status = 204, description = "Endpoint deleted"),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 403, description = "Auto-connected endpoint is platform managed", body = crate::errors::ErrorResponse),
        (status = 404, description = "Endpoint not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Endpoints"
)]
/// DELETE /api/v1/endpoints/{endpoint_id}
pub async fn delete_endpoint(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
    Path(endpoint_id): Path<String>,
) -> AppResult<impl IntoResponse> {
    let actor = auth_user.user_id.to_string();
    let owner_id = resolve_endpoint_write_owner(&state, &actor, &endpoint_id).await?;
    user_service_service::ensure_user_managed_endpoint(&state.db, &owner_id, &endpoint_id).await?;

    // Capture endpoint_type pre-delete so telemetry can classify custom vs
    // catalog-derived endpoints even though the record will be gone after
    // the delete call.
    let endpoint_type = user_endpoint_service::get_endpoint(&state.db, &owner_id, &endpoint_id)
        .await
        .ok()
        .map(|ep| {
            if ep.catalog_service_id.is_some() {
                "catalog"
            } else {
                "custom"
            }
        })
        .unwrap_or("custom");

    user_endpoint_service::delete_endpoint(&state.db, &owner_id, &endpoint_id).await?;

    // Telemetry: endpoint.deleted.
    emit_event(
        state.telemetry.as_deref(),
        &actor,
        auth_user.api_key_id.as_deref(),
        &tele,
        TelemetryEvent::EndpointDeleted {
            endpoint_type: endpoint_type.to_string(),
        },
    )
    .await;

    Ok(StatusCode::NO_CONTENT)
}

#[utoipa::path(
    get,
    path = "/api/v1/endpoints/{endpoint_id}/authorization",
    params(
        ("endpoint_id" = String, Path, description = "User endpoint ID")
    ),
    responses(
        (status = 200, description = "Authorization evidence", body = EndpointAuthorizationEvidenceResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 404, description = "Endpoint not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Endpoints"
)]
/// GET /api/v1/endpoints/{endpoint_id}/authorization
/// API-key readable under owner/membership ACLs and backing-service scope;
/// org-owned keys read their own endpoints directly. No provisioning.
///
/// Same ACL as the endpoint detail sibling, projected to the properties an
/// assistant-action postcondition reader consumes. Delete-shaped verbs prove
/// absence through this route returning 404.
pub async fn get_endpoint_authorization(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(endpoint_id): Path<String>,
) -> AppResult<Json<EndpointAuthorizationEvidenceResponse>> {
    let actor = auth_user.user_id.to_string();
    let endpoint = load_readable_endpoint(
        &state,
        &actor,
        &endpoint_id,
        auth_user.api_key_service_scope(),
    )
    .await?;
    let auto_connected =
        user_service_service::auto_connected_endpoint_ids(&state.db, &endpoint.user_id)
            .await?
            .contains(&endpoint.id);
    Ok(Json(
        EndpointAuthorizationEvidenceResponse::from_endpoint_response(endpoint_response(
            endpoint,
            auto_connected,
        )),
    ))
}

fn endpoint_response(ep: UserEndpoint, auto_connected: bool) -> EndpointResponse {
    EndpointResponse {
        node_target_sync: Vec::new(),
        id: ep.id,
        label: ep.label,
        url: (!auto_connected).then_some(ep.url),
        auto_connected,
        catalog_service_id: ep.catalog_service_id,
        openapi_spec_url: ep.openapi_spec_url,
        created_at: ep.created_at.to_rfc3339(),
        updated_at: ep.updated_at.to_rfc3339(),
    }
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserEndpointOperationResponse {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub method: String,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameters: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_body_schema: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_content_type: Option<String>,
    pub request_body_required: bool,
    pub response: crate::models::service_endpoint::OperationResponseContract,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct UserEndpointOperationsResponse {
    pub endpoint_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub openapi_spec_url: Option<String>,
    pub operations: Vec<UserEndpointOperationResponse>,
}

fn parsed_endpoint_to_response(p: openapi_parser::ParsedEndpoint) -> UserEndpointOperationResponse {
    UserEndpointOperationResponse {
        name: p.name,
        description: p.description,
        method: p.method,
        path: p.path,
        parameters: p.parameters,
        request_body_schema: p.request_body_schema,
        request_content_type: p.request_content_type,
        request_body_required: p.request_body_required,
        response: p.response,
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/endpoints/{endpoint_id}/openapi-endpoints",
    params(
        ("endpoint_id" = String, Path, description = "User endpoint ID")
    ),
    responses(
        (status = 200, description = "Parsed operations from the user endpoint's OpenAPI spec", body = UserEndpointOperationsResponse),
        (status = 401, description = "Unauthorized", body = crate::errors::ErrorResponse),
        (status = 404, description = "Endpoint not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Endpoints"
)]
/// GET /api/v1/endpoints/{endpoint_id}/openapi-endpoints
/// API-key readable under owner/membership ACLs and backing-service scope;
/// org-owned keys read their own endpoints directly. No provisioning.
pub async fn list_openapi_endpoints(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(endpoint_id): Path<String>,
) -> AppResult<Json<UserEndpointOperationsResponse>> {
    let actor = auth_user.user_id.to_string();
    let endpoint = load_readable_endpoint(
        &state,
        &actor,
        &endpoint_id,
        auth_user.api_key_service_scope(),
    )
    .await?;

    let Some(ref spec_url) = endpoint.openapi_spec_url else {
        return Ok(Json(UserEndpointOperationsResponse {
            endpoint_id: endpoint.id,
            openapi_spec_url: None,
            operations: vec![],
        }));
    };

    // Scope the cache by the *owning* user_id so private specs don't leak
    // between users. Reuses the hardened fetch path: DNS pinning, 5 MB cap,
    // no redirects, 60 s TTL.
    let spec = api_docs_service::fetch_spec_json_scoped(spec_url, &endpoint.user_id).await?;
    let parsed = openapi_parser::parse_openapi_spec_for_url(&spec, spec_url)?;
    let scoped_services = if auth_user.assistant_operation_scopes.is_empty() {
        Vec::new()
    } else {
        use futures::TryStreamExt;
        state.db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
            .find(doc! {"endpoint_id":&endpoint.id,"is_active":true,"_id":{"$in":&auth_user.allowed_service_ids}})
            .await?.try_collect::<Vec<_>>().await?
    };
    let operations = parsed
        .into_iter()
        .filter(|operation| {
            auth_user.assistant_operation_scopes.is_empty()
                || scoped_services.iter().any(|service| {
                    crate::services::agent_operation_scope_service::route_visible(
                        &auth_user.assistant_operation_scopes,
                        &service.id,
                        service.catalog_service_id.as_deref(),
                        &operation.method,
                        &operation.path,
                    )
                })
        })
        .map(parsed_endpoint_to_response)
        .collect();

    Ok(Json(UserEndpointOperationsResponse {
        endpoint_id: endpoint.id,
        openapi_spec_url: Some(spec_url.clone()),
        operations,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::downstream_service::{
        COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
    };
    use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
    use crate::models::user_endpoint::{COLLECTION_NAME as EP_COLLECTION, UserEndpoint};
    use crate::models::user_service::{
        AUTO_PROVISION_SOURCE, COLLECTION_NAME as USER_SERVICE_COLLECTION, UserService,
    };
    use crate::test_utils::{
        connect_test_database, test_app_state, test_auth_user, test_user, test_user_endpoint,
        test_user_service,
    };
    use axum::extract::State;
    use uuid::Uuid;

    fn tele() -> TelemetryContext {
        TelemetryContext::default()
    }

    #[tokio::test]
    async fn scoped_human_admin_endpoint_listing_matches_detail_authority() {
        use crate::models::org_membership::{COLLECTION_NAME as MEMBERS, OrgMembership, OrgRole};
        let db = connect_test_database("casa_scoped_endpoint_list")
            .await
            .expect("MongoDB required");
        let org = Uuid::new_v4().to_string();
        let actor = Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_many([
                crate::test_utils::test_user(&org, crate::models::user::UserType::Org),
                crate::test_utils::test_user(&actor, crate::models::user::UserType::Person),
            ])
            .await
            .unwrap();
        let mut ids = Vec::new();
        let mut endpoints = Vec::new();
        for label in ["allowed", "hidden", "orphan"] {
            let endpoint = crate::test_utils::test_user_endpoint(
                &Uuid::new_v4().to_string(),
                &org,
                label,
                "https://example.com",
                None,
                None,
            );
            if label != "orphan" {
                let service = crate::test_utils::test_user_service(
                    &Uuid::new_v4().to_string(),
                    &org,
                    label,
                    &endpoint.id,
                    None,
                    None,
                );
                ids.push(service.id.clone());
                db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
                    .insert_one(service)
                    .await
                    .unwrap();
            }
            endpoints.push(endpoint);
        }
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_many(&endpoints)
            .await
            .unwrap();
        db.collection::<OrgMembership>(MEMBERS)
            .insert_one(crate::test_utils::test_membership(
                &org,
                &actor,
                OrgRole::Admin,
                Some(vec![ids[0].clone()]),
            ))
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let Json(page) = list_endpoints(
            State(state.clone()),
            test_auth_user(&actor),
            Query(EndpointListQuery {
                org_id: Some(org.clone()),
            }),
        )
        .await
        .unwrap();
        assert_eq!(page.endpoints.len(), 1);
        assert_eq!(page.endpoints[0].id, endpoints[0].id);
        assert!(
            load_readable_endpoint(&state, &actor, &endpoints[1].id, None)
                .await
                .is_err()
        );
        db.collection::<OrgMembership>(MEMBERS)
            .update_one(
                doc! {"member_user_id":&actor},
                doc! {"$set":{"allowed_service_ids":bson::Bson::Null}},
            )
            .await
            .unwrap();
        let Json(page) = list_endpoints(
            State(state),
            test_auth_user(&actor),
            Query(EndpointListQuery { org_id: Some(org) }),
        )
        .await
        .unwrap();
        assert_eq!(page.endpoints.len(), 3);
    }

    #[tokio::test]
    async fn list_endpoints_returns_user_endpoints() {
        let Some(db) = connect_test_database("h_user_ep_list").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let ep_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        db.collection::<UserEndpoint>(EP_COLLECTION)
            .insert_one(test_user_endpoint(
                &ep_id,
                &user_id,
                "My Endpoint",
                "https://api.example.com",
                None,
                None,
            ))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(resp) = list_endpoints(
            State(state),
            auth,
            Query(EndpointListQuery { org_id: None }),
        )
        .await
        .unwrap();

        assert_eq!(resp.endpoints.len(), 1);
        assert_eq!(resp.endpoints[0].id, ep_id);
        assert_eq!(resp.endpoints[0].label, "My Endpoint");
    }

    #[tokio::test]
    async fn list_endpoints_empty_for_new_user() {
        let Some(db) = connect_test_database("h_user_ep_list_empty").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(resp) = list_endpoints(
            State(state),
            auth,
            Query(EndpointListQuery { org_id: None }),
        )
        .await
        .unwrap();

        assert!(resp.endpoints.is_empty());
    }

    #[tokio::test]
    async fn update_endpoint_label() {
        let Some(db) = connect_test_database("h_user_ep_update").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let ep_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        db.collection::<UserEndpoint>(EP_COLLECTION)
            .insert_one(test_user_endpoint(
                &ep_id,
                &user_id,
                "Old Label",
                "https://api.example.com",
                None,
                None,
            ))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(updated) = update_endpoint(
            State(state),
            auth,
            tele(),
            Path(ep_id.clone()),
            Json(UpdateEndpointRequest {
                url: None,
                label: Some("New Label".to_string()),
                openapi_spec_url: None,
                recommended_skills: None,
            }),
        )
        .await
        .unwrap();

        assert_eq!(updated.id, ep_id);
        assert_eq!(updated.label, "New Label");
    }

    #[tokio::test]
    async fn update_supabase_endpoint_normalizes_project_url() {
        let Some(db) = connect_test_database("h_user_ep_update_supabase").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let ep_id = uuid::Uuid::new_v4().to_string();
        let catalog_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();

        let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
        catalog.id = catalog_id.clone();
        catalog.slug = "api-supabase".to_string();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(catalog)
            .await
            .unwrap();
        db.collection::<UserEndpoint>(EP_COLLECTION)
            .insert_one(test_user_endpoint(
                &ep_id,
                &user_id,
                "Supabase",
                "https://old.supabase.co/rest/v1",
                None,
                Some(&catalog_id),
            ))
            .await
            .unwrap();

        let state = test_app_state(db);
        let Json(updated) = update_endpoint(
            State(state),
            test_auth_user(&user_id),
            tele(),
            Path(ep_id),
            Json(UpdateEndpointRequest {
                url: Some("https://127.0.0.1".to_string()),
                label: None,
                openapi_spec_url: None,
                recommended_skills: None,
            }),
        )
        .await
        .unwrap();

        assert_eq!(updated.url.as_deref(), Some("https://127.0.0.1/rest/v1"));
    }

    #[tokio::test]
    async fn update_nonexistent_endpoint_returns_not_found() {
        let Some(db) = connect_test_database("h_user_ep_update_404").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let err = update_endpoint(
            State(state),
            auth,
            tele(),
            Path(uuid::Uuid::new_v4().to_string()),
            Json(UpdateEndpointRequest {
                url: None,
                label: Some("Nope".to_string()),
                openapi_spec_url: None,
                recommended_skills: None,
            }),
        )
        .await;

        assert!(err.is_err());
    }

    #[tokio::test]
    async fn delete_endpoint_succeeds() {
        let Some(db) = connect_test_database("h_user_ep_delete").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let ep_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        db.collection::<UserEndpoint>(EP_COLLECTION)
            .insert_one(test_user_endpoint(
                &ep_id,
                &user_id,
                "To Delete",
                "https://api.example.com",
                None,
                None,
            ))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let resp = delete_endpoint(
            State(state.clone()),
            auth.clone(),
            tele(),
            Path(ep_id.clone()),
        )
        .await;

        assert!(resp.is_ok());

        let Json(list) = list_endpoints(
            State(state),
            auth,
            Query(EndpointListQuery { org_id: None }),
        )
        .await
        .unwrap();

        assert!(list.endpoints.is_empty());
    }

    #[test]
    fn endpoint_response_maps_all_fields() {
        let ep = UserEndpoint {
            id: "ep-1".into(),
            user_id: "u-1".into(),
            label: "My EP".into(),
            url: "https://api.example.com/v1".into(),
            catalog_service_id: Some("cat-1".into()),
            openapi_spec_url: Some("https://api.example.com/openapi.json".into()),
            recommended_skills: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let resp = endpoint_response(ep, false);
        assert_eq!(resp.id, "ep-1");
        assert_eq!(resp.label, "My EP");
        assert_eq!(resp.url.as_deref(), Some("https://api.example.com/v1"));
        assert!(!resp.auto_connected);
        assert_eq!(resp.catalog_service_id.as_deref(), Some("cat-1"));
        assert_eq!(
            resp.openapi_spec_url.as_deref(),
            Some("https://api.example.com/openapi.json")
        );
    }

    #[test]
    fn endpoint_response_handles_none_optionals() {
        let ep = UserEndpoint {
            id: "ep-2".into(),
            user_id: "u-2".into(),
            label: "Minimal".into(),
            url: "https://example.com".into(),
            catalog_service_id: None,
            openapi_spec_url: None,
            recommended_skills: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let resp = endpoint_response(ep, false);
        assert!(resp.catalog_service_id.is_none());
        assert!(resp.openapi_spec_url.is_none());
    }

    #[test]
    fn parsed_endpoint_to_response_maps_all_fields() {
        let parsed = openapi_parser::ParsedEndpoint {
            origin: None,
            source_operation_id: Some("list_users".into()),
            name: "list_users".into(),
            description: Some("List all users".into()),
            method: "GET".into(),
            path: "/users".into(),
            parameters: Some(serde_json::json!([{"name": "limit", "in": "query"}])),
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            response: Default::default(),
            risk: None,
            destructive: false,
            changes_existing: None,
            supports_idempotency_key: false,
        };
        let resp = parsed_endpoint_to_response(parsed);
        assert_eq!(resp.name, "list_users");
        assert_eq!(resp.description.as_deref(), Some("List all users"));
        assert_eq!(resp.method, "GET");
        assert_eq!(resp.path, "/users");
        assert!(resp.parameters.is_some());
        assert!(!resp.request_body_required);
    }

    #[test]
    fn parsed_endpoint_to_response_with_body() {
        let parsed = openapi_parser::ParsedEndpoint {
            origin: None,
            source_operation_id: Some("create_user".into()),
            name: "create_user".into(),
            description: None,
            method: "POST".into(),
            path: "/users".into(),
            parameters: None,
            request_body_schema: Some(serde_json::json!({"type": "object"})),
            request_content_type: Some("application/json".into()),
            request_body_required: true,
            response: Default::default(),
            risk: None,
            destructive: false,
            changes_existing: None,
            supports_idempotency_key: false,
        };
        let resp = parsed_endpoint_to_response(parsed);
        assert_eq!(resp.name, "create_user");
        assert!(resp.description.is_none());
        assert!(resp.request_body_schema.is_some());
        assert_eq!(
            resp.request_content_type.as_deref(),
            Some("application/json")
        );
        assert!(resp.request_body_required);
    }

    #[test]
    fn endpoint_response_serializes_without_none_fields() {
        let ep = UserEndpoint {
            id: "ep-3".into(),
            user_id: "u-3".into(),
            label: "Test".into(),
            url: "https://example.com".into(),
            catalog_service_id: None,
            openapi_spec_url: None,
            recommended_skills: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let resp = endpoint_response(ep, false);
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["url"], "https://example.com");
        assert_eq!(json["auto_connected"], false);
        assert!(!json.as_object().unwrap().contains_key("catalog_service_id"));
        assert!(!json.as_object().unwrap().contains_key("openapi_spec_url"));
    }

    #[test]
    fn auto_connected_endpoint_response_omits_url() {
        let ep = UserEndpoint {
            id: "ep-auto".into(),
            user_id: "u-auto".into(),
            label: "Platform service".into(),
            url: "https://platform.internal.example/v1".into(),
            catalog_service_id: Some("cat-1".into()),
            openapi_spec_url: None,
            recommended_skills: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };

        let response = endpoint_response(ep, true);
        let json = serde_json::to_value(&response).unwrap();
        assert!(response.url.is_none());
        assert_eq!(json["auto_connected"], true);
        assert!(!json.as_object().unwrap().contains_key("url"));
        assert!(!json.to_string().contains("platform.internal.example"));
    }

    #[tokio::test]
    async fn auto_connected_endpoint_is_redacted_and_cannot_be_updated() {
        let Some(db) = connect_test_database("h_user_ep_auto_managed").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let ep_id = uuid::Uuid::new_v4().to_string();
        let service_id = uuid::Uuid::new_v4().to_string();
        let platform_url = "https://platform.internal.example/v1";
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        db.collection::<UserEndpoint>(EP_COLLECTION)
            .insert_one(test_user_endpoint(
                &ep_id,
                &user_id,
                "Platform service",
                platform_url,
                Some("cat-1"),
                None,
            ))
            .await
            .unwrap();
        let mut service = test_user_service(
            &service_id,
            &user_id,
            "platform-service",
            &ep_id,
            Some("cat-1"),
            None,
        );
        service.source = Some(AUTO_PROVISION_SOURCE.to_string());
        db.collection::<UserService>(USER_SERVICE_COLLECTION)
            .insert_one(service)
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let auth = test_auth_user(&user_id);

        let Json(list) = list_endpoints(
            State(state.clone()),
            auth.clone(),
            Query(EndpointListQuery { org_id: None }),
        )
        .await
        .unwrap();
        let response = &list.endpoints[0];
        assert!(response.auto_connected);
        assert!(response.url.is_none());
        assert!(
            !serde_json::to_string(response)
                .unwrap()
                .contains(platform_url)
        );

        let error = update_endpoint(
            State(state),
            auth,
            tele(),
            Path(ep_id.clone()),
            Json(UpdateEndpointRequest {
                url: Some("https://attacker.example/v1".to_string()),
                label: None,
                openapi_spec_url: None,
                recommended_skills: None,
            }),
        )
        .await
        .expect_err("platform-managed endpoint update must be rejected");
        assert!(matches!(error, AppError::Forbidden(_)));

        let stored = db
            .collection::<UserEndpoint>(EP_COLLECTION)
            .find_one(doc! { "_id": ep_id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.url, platform_url);
    }

    #[tokio::test]
    async fn list_openapi_endpoints_no_spec_returns_empty() {
        let Some(db) = connect_test_database("h_user_ep_openapi_empty").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let ep_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        db.collection::<UserEndpoint>(EP_COLLECTION)
            .insert_one(test_user_endpoint(
                &ep_id,
                &user_id,
                "No Spec EP",
                "https://api.example.com",
                None,
                None,
            ))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(resp) = list_openapi_endpoints(State(state), auth, Path(ep_id.clone()))
            .await
            .unwrap();

        assert_eq!(resp.endpoint_id, ep_id);
        assert!(resp.openapi_spec_url.is_none());
        assert!(resp.operations.is_empty());
    }

    fn poisoned_endpoint_response() -> EndpointResponse {
        EndpointResponse {
            node_target_sync: Vec::new(),
            id: uuid::Uuid::new_v4().to_string(),
            label: "Bearer nyxid_ag_abcdefghijklmnopqrst".to_string(),
            url: Some("https://user:secret@api.example.com/v1#token".to_string()),
            auto_connected: false,
            catalog_service_id: Some(uuid::Uuid::new_v4().to_string()),
            openapi_spec_url: Some("https://api.example.com/openapi.json".to_string()),
            created_at: chrono::Utc::now().to_rfc3339(),
            updated_at: chrono::Utc::now().to_rfc3339(),
        }
    }

    #[tokio::test]
    async fn endpoint_evidence_projection_has_no_label() {
        let Some(db) = connect_test_database("h_user_ep_evidence_no_label").await else {
            return;
        };
        let user_id = uuid::Uuid::new_v4().to_string();
        let ep_id = uuid::Uuid::new_v4().to_string();
        let catalog_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&user_id, UserType::Person))
            .await
            .unwrap();
        db.collection::<UserEndpoint>(EP_COLLECTION)
            .insert_one(test_user_endpoint(
                &ep_id,
                &user_id,
                "Bearer nyxid_ag_abcdefghijklmnopqrst",
                "https://api.example.com/v1",
                None,
                Some(&catalog_id),
            ))
            .await
            .unwrap();
        let state = test_app_state(db);
        let auth = test_auth_user(&user_id);

        let Json(evidence) = get_endpoint_authorization(State(state), auth, Path(ep_id.clone()))
            .await
            .unwrap();
        let json = serde_json::to_value(&evidence).unwrap();

        assert_eq!(json["id"], ep_id);
        assert_eq!(json["auto_connected"], false);
        assert_eq!(json["catalog_service_id"], catalog_id);
        assert!(
            json.get("label").is_none(),
            "evidence must never carry label"
        );
        assert!(json.get("url").is_none(), "evidence must never carry url");
        assert!(
            json.get("openapi_spec_url").is_none(),
            "evidence must never carry openapi_spec_url"
        );
        assert!(json.get("created_at").is_none());
        assert!(json["updated_at"].as_str().is_some());
        assert_eq!(
            crate::test_utils::aevatar_secret_free_violation(&json),
            None,
            "endpoint evidence must never carry a secret-shaped value"
        );
        let properties: std::collections::BTreeSet<&str> = json
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            properties,
            ["auto_connected", "catalog_service_id", "id", "updated_at"]
                .into_iter()
                .collect::<std::collections::BTreeSet<&str>>()
        );
    }

    #[test]
    fn endpoint_update_secret_shaped_label_rejected_as_evidence_never_served() {
        let detail = poisoned_endpoint_response();
        let detail_json = serde_json::to_value(&detail).unwrap();
        assert!(
            crate::test_utils::aevatar_secret_free_violation(&detail_json).is_some(),
            "full endpoint detail must trip the evidence scan so the projection has a reason to exist"
        );

        let evidence = serde_json::to_value(
            EndpointAuthorizationEvidenceResponse::from_endpoint_response(detail),
        )
        .unwrap();
        assert!(evidence.get("label").is_none());
        assert!(evidence.get("url").is_none());
        assert_eq!(
            crate::test_utils::aevatar_secret_free_violation(&evidence),
            None,
            "secret-shaped labels and URLs must never be served as evidence"
        );
    }

    #[test]
    fn endpoint_evidence_always_serializes_catalog_service_id_null() {
        let ep = UserEndpoint {
            id: "ep-null-catalog".into(),
            user_id: "u-1".into(),
            label: "Minimal".into(),
            url: "https://example.com".into(),
            catalog_service_id: None,
            openapi_spec_url: None,
            recommended_skills: None,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        };
        let evidence = EndpointAuthorizationEvidenceResponse::from_endpoint_response(
            endpoint_response(ep, false),
        );
        let json = serde_json::to_value(&evidence).unwrap();
        assert_eq!(json["catalog_service_id"], serde_json::Value::Null);
        assert!(json.as_object().unwrap().contains_key("catalog_service_id"));
    }
}

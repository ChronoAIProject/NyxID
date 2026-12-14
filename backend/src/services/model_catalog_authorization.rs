//! The proxy's live metadata resolver, without provider effects or credential recovery.
use crate::{
    errors::{AppError, AppResult},
    models::{downstream_service::OfferingKind, user_api_key::UserApiKey},
    mw::auth::{AuthMethod, AuthUser},
    services::{
        approval_service, key_service, operation_descriptor, proxy_authorization, proxy_service,
    },
};
use chrono::{DateTime, Utc};
use mongodb::{
    Database,
    bson::doc,
    options::{CollectionOptions, ReadConcern, ReadPreference, SelectionCriteria},
};

#[derive(Clone, Copy, serde::Serialize, utoipa::ToSchema, PartialEq)]
#[schema(as=ModelCatalogAuthorizationStatus)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStatus {
    Allow,
    Deny,
    Unknown,
}

pub struct Decision {
    pub status: DecisionStatus,
    pub reason: &'static str,
    pub credential_expires_at: Option<DateTime<Utc>>,
    pub service_id: Option<String>,
    pub service_credential_id: Option<String>,
    pub service_credential_epoch: Option<i64>,
    pub service_credential_expires_at: Option<DateTime<Utc>>,
}

pub async fn observe(
    db: &Database,
    auth: &AuthUser,
    connection: &str,
    jwt_expiration: Option<DateTime<Utc>>,
) -> AppResult<Decision> {
    let mut decision = Decision {
        status: DecisionStatus::Unknown,
        reason: "authority_unavailable",
        credential_expires_at: None,
        service_id: None,
        service_credential_id: None,
        service_credential_epoch: None,
        service_credential_expires_at: None,
    };
    evaluate(db, auth, connection, jwt_expiration, &mut decision).await?;
    Ok(decision)
}

#[derive(serde::Deserialize)]
struct Expiration {
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    expires_at: Option<DateTime<Utc>>,
}

async fn expiration(
    db: &Database,
    collection: &str,
    filter: mongodb::bson::Document,
) -> AppResult<Option<DateTime<Utc>>> {
    db.collection_with_options::<Expiration>(
        collection,
        CollectionOptions::builder()
            .read_concern(ReadConcern::linearizable())
            .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
            .build(),
    )
    .find_one(filter)
    .max_time(std::time::Duration::from_secs(1))
    .await?
    .map(|r| r.expires_at)
    .ok_or_else(|| AppError::CredentialUnavailable("Caller authority unavailable".into()))
}

async fn caller_expiration(
    db: &Database,
    auth: &AuthUser,
    jwt_expiration: Option<DateTime<Utc>>,
) -> AppResult<Option<DateTime<Utc>>> {
    match auth.auth_method {
        AuthMethod::ApiKey => {
            let id = auth
                .api_key_id
                .as_deref()
                .ok_or_else(|| AppError::Forbidden("Credential binding unavailable".into()))?;
            let parent = expiration(
                db,
                crate::models::api_key::COLLECTION_NAME,
                doc! {"_id":id,"user_id":auth.user_id.to_string(),"is_active":true},
            )
            .await?;
            if let Some(child) = &auth.api_key_credential_id {
                let child = expiration(
                    db,
                    crate::models::api_key_credential::COLLECTION_NAME,
                    doc! {"_id":child,"api_key_id":id,"is_active":true,"revoked_at":null},
                )
                .await?;
                Ok(parent.into_iter().chain(child).min())
            } else {
                Ok(parent)
            }
        }
        AuthMethod::Session => {
            let id = auth
                .session_id
                .ok_or_else(|| AppError::Forbidden("Session binding unavailable".into()))?;
            expiration(
                db,
                crate::models::session::COLLECTION_NAME,
                doc! {"_id":id.to_string(),"user_id":auth.user_id.to_string(),"revoked":false},
            )
            .await
        }
        _ => Ok(jwt_expiration),
    }
}

async fn evaluate(
    db: &Database,
    auth: &AuthUser,
    connection: &str,
    jwt_expiration: Option<DateTime<Utc>>,
    response: &mut Decision,
) -> AppResult<()> {
    if matches!(
        auth.auth_method,
        AuthMethod::Relay | AuthMethod::ServiceAccount
    ) || auth.assistant_chat.is_some()
        || auth.org_agent_access.is_some()
        || auth.execution_permission.is_some()
    {
        response.reason = "credential_route_unsupported";
        return Ok(());
    }
    let actor = auth.user_id.to_string();
    key_service::require_ordinary_purpose(auth.api_key_purpose)?;
    let db = db.client().database_with_options(
        db.name(),
        mongodb::options::DatabaseOptions::builder()
            .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
            .build(),
    );
    if auth.ensure_llm_proxy_access().is_err() {
        response.status = DecisionStatus::Deny;
        response.reason = "insufficient_scope";
        return Ok(());
    }
    response.credential_expires_at = caller_expiration(&db, auth, jwt_expiration).await?;
    if !crate::services::coordination_service::RateWindowStore::admit(
        &db,
        "model_catalog_authorization",
        &actor,
        60,
        std::time::Duration::from_secs(60),
    )
    .await?
    .allowed
    {
        response.reason = "observation_rate_limited";
        return Ok(());
    }
    let authority = read(&db, &actor, connection).await?;
    let resolved = &authority.resolution;
    key_service::ensure_api_key_service_scope(
        (!auth.allow_all_services).then_some(auth.allowed_service_ids.as_slice()),
        &[
            resolved.user_service_id.clone(),
            authority.catalog_id.clone(),
        ],
    )?;
    let operation = crate::services::agent_operation_scope_service::resolve_llm_operation_scope(
        &db,
        auth,
        Some(&resolved.user_service_id),
        &authority.catalog_id,
        "GET",
        "models",
        crate::services::agent_operation_scope_service::GuestHttpContext::default(),
        false,
    )
    .await?;
    if operation.identity.is_some() {
        crate::services::agent_operation_scope_service::validate_target_metadata(
            &resolved.target.auth_method,
            &resolved.target.auth_key_name,
            &resolved.target.base_url,
            resolved.default_header_names.iter().map(String::as_str),
            "GET",
        )?;
    }
    operation.check_outbound(auth, "GET", "models", None, &[], None)?;
    let (_, destination) = crate::services::destination_routing::select_target(
        &resolved.target.service,
        "GET",
        &proxy_authorization::CanonicalPath::from_mcp_built("models")?,
    )?;
    if destination.is_some() {
        response.reason = "route_unsupported";
        return Ok(());
    }
    if let Some(key) = &auth.api_key_id
        && crate::services::proxy_service::read_agent_credential_override_identity(
            &db,
            &actor,
            key,
            &resolved.user_service_id,
            &resolved.target,
        )
        .await?
        .is_some()
    {
        response.reason = "credential_route_unsupported";
        return Ok(());
    }
    let descriptor = operation_descriptor::build_llm_descriptor("GET", "models", None);
    let policy = approval_service::resolve_org_aware_approval(
        &db,
        &actor,
        &authority.owner,
        &authority.catalog_id,
        &descriptor,
        resolved.is_auto_connected,
        auth.api_key_id.as_deref(),
    )
    .await?;
    if policy.effect == crate::models::service_approval_config::ApprovalEffect::Deny {
        response.status = DecisionStatus::Deny;
        response.reason = "operation_denied";
        return Ok(());
    }
    response.service_id = Some(authority.catalog_id);
    response.service_credential_id = authority.credential_id;
    response.service_credential_epoch = authority.credential_epoch;
    response.service_credential_expires_at = authority.credential_expires_at;
    if policy.required && auth.auth_method != AuthMethod::Session {
        response.reason = "approval_required";
    } else if authority.needs_refresh {
        response.reason = "credential_refresh_required";
    } else if response
        .service_credential_expires_at
        .is_some_and(|e| e <= Utc::now())
    {
        response.status = DecisionStatus::Deny;
        response.reason = "credential_expired";
    } else {
        response.status = DecisionStatus::Allow;
        response.reason = "authorized";
    }
    Ok(())
}

struct ReadAuthority {
    resolution: proxy_service::UserServiceResolution,
    owner: String,
    catalog_id: String,
    credential_id: Option<String>,
    credential_epoch: Option<i64>,
    credential_expires_at: Option<DateTime<Utc>>,
    needs_refresh: bool,
}

async fn read(db: &Database, actor: &str, connection: &str) -> AppResult<ReadAuthority> {
    let resolution = proxy_service::read_connection_authority(db, actor, connection)
        .await?
        .ok_or_else(|| AppError::NotFound("Service unavailable".into()))?;
    read_resolved(db, actor, resolution).await
}

async fn read_resolved(
    db: &Database,
    actor: &str,
    resolution: proxy_service::UserServiceResolution,
) -> AppResult<ReadAuthority> {
    // The resolver already binds the canonical catalog, policy and owner. A
    // second connection lookup could mix a concurrent retarget with old policy.
    if resolution.target.catalog_slug.is_none() {
        return Err(AppError::BadRequest("Unsupported catalogue route".into()));
    }
    let catalog = &resolution.target.service;
    let catalog_id = catalog.id.clone();
    let owner = resolution
        .org_routing
        .as_ref()
        .map_or_else(|| actor.to_owned(), |route| route.org_user_id.clone());
    // The proxy projection synthesizes is_active; check actual catalog withdrawal
    // without replacing the resolver's already-authorized identity and policy.
    if db
        .collection::<mongodb::bson::Document>(crate::models::downstream_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&catalog_id,"is_active":true})
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Err(AppError::NotFound("Service unavailable".into()));
    }
    if catalog.offering_kind != OfferingKind::AiService
        || catalog.inference.as_ref().is_none_or(|i| !i.model_list)
        || resolution.node_id.is_some()
        || resolution.pool_selection.is_some()
        || resolution.target.target_id.is_some()
        || resolution.target.apex_binding.is_some()
        || resolution.target.auth_method == "token_exchange"
    {
        return Err(AppError::BadRequest("Unsupported catalogue route".into()));
    }
    let mut result = ReadAuthority {
        owner,
        catalog_id,
        credential_id: None,
        credential_epoch: None,
        credential_expires_at: None,
        needs_refresh: false,
        resolution,
    };
    if let Some(id) = &result.resolution.api_key_id {
        let key = db
            .collection::<UserApiKey>(crate::models::user_api_key::COLLECTION_NAME)
            .find_one(doc! {"_id":id,"user_id":&result.owner,"status":"active"})
            .await?
            .ok_or_else(|| AppError::CredentialUnavailable("Credential unavailable".into()))?;
        if key.credential_epoch != result.resolution.credential_epoch {
            return Err(AppError::Conflict("Credential authority changed".into()));
        }
        result.credential_id = Some(key.id);
        result.credential_epoch = Some(key.credential_epoch);
        result.credential_expires_at = key.expires_at;
        if matches!(
            key.credential_type.as_str(),
            "oauth2" | "gcp_service_account"
        ) {
            result.needs_refresh = key.expires_at.is_none_or(|e| e <= Utc::now())
                || key
                    .access_token_encrypted
                    .as_ref()
                    .is_none_or(Vec::is_empty);
        }
    } else if result.resolution.master_credential {
        result.credential_id = Some(result.catalog_id.clone());
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{
        downstream_service::{DownstreamService, InferenceWireProtocol, ServiceInference},
        user::{User, UserType},
        user_endpoint::UserEndpoint,
        user_service::UserService,
    };
    use crate::test_utils::{
        connect_test_database, test_user, test_user_endpoint, test_user_service,
    };
    use uuid::Uuid;

    #[tokio::test]
    async fn concurrent_retarget_keeps_the_admitted_catalog_binding() {
        let db = connect_test_database("catalog_authority_retarget")
            .await
            .unwrap();
        let actor = Uuid::new_v4().to_string();
        db.collection::<User>("users")
            .insert_one(test_user(&actor, UserType::Person))
            .await
            .unwrap();
        let mut original = crate::models::downstream_service::test_helpers::dummy_service();
        original.id = Uuid::new_v4().to_string();
        original.slug = "original-models".into();
        original.inference = Some(ServiceInference {
            wire_protocol: InferenceWireProtocol::OpenaiCompletions,
            model_list: true,
            realtime: false,
            voice: None,
        });
        let mut replacement = original.clone();
        replacement.id = Uuid::new_v4().to_string();
        replacement.slug = "replacement-models".into();
        db.collection::<DownstreamService>("downstream_services")
            .insert_many([&original, &replacement])
            .await
            .unwrap();
        let endpoint = Uuid::new_v4().to_string();
        let connection = Uuid::new_v4().to_string();
        db.collection::<UserEndpoint>("user_endpoints")
            .insert_one(test_user_endpoint(
                &endpoint,
                &actor,
                "Models",
                &original.base_url,
                None,
                Some(&original.id),
            ))
            .await
            .unwrap();
        db.collection::<UserService>("user_services")
            .insert_one(test_user_service(
                &connection,
                &actor,
                "models",
                &endpoint,
                Some(&original.id),
                None,
            ))
            .await
            .unwrap();
        let admitted = proxy_service::read_connection_authority(&db, &actor, &connection)
            .await
            .unwrap()
            .unwrap();
        // Retarget after admission and before observation metadata is assembled.
        db.collection::<mongodb::bson::Document>("user_services")
            .update_one(
                doc! {"_id":&connection},
                doc! {"$set":{"catalog_service_id":&replacement.id}},
            )
            .await
            .unwrap();
        db.collection::<mongodb::bson::Document>("user_endpoints")
            .update_one(
                doc! {"_id":&endpoint},
                doc! {"$set":{"catalog_service_id":&replacement.id}},
            )
            .await
            .unwrap();
        let observation = read_resolved(&db, &actor, admitted).await.unwrap();
        assert_eq!(observation.owner, actor);
        assert_eq!(observation.catalog_id, original.id);
        assert_eq!(
            observation.resolution.target.service.id,
            observation.catalog_id
        );
        let fresh = read(&db, &actor, &connection).await.unwrap();
        assert_eq!(fresh.catalog_id, replacement.id);
        db.drop().await.unwrap();
    }
}

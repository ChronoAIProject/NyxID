//! The proxy's live metadata resolver, without provider effects or credential recovery.
use crate::{
    errors::{AppError, AppResult},
    models::{downstream_service::OfferingKind, user_api_key::UserApiKey},
    services::proxy_service,
};
use chrono::{DateTime, Utc};
use mongodb::{Database, bson::doc};

pub struct ReadAuthority {
    pub resolution: proxy_service::UserServiceResolution,
    pub owner: String,
    pub catalog_id: String,
    pub credential_id: Option<String>,
    pub credential_epoch: Option<i64>,
    pub credential_expires_at: Option<DateTime<Utc>>,
    pub needs_refresh: bool,
}

pub async fn read(db: &Database, actor: &str, connection: &str) -> AppResult<ReadAuthority> {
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

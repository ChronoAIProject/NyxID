//! The proxy's live metadata resolver, without provider effects or credential recovery.
use crate::{
    errors::{AppError, AppResult},
    models::{
        downstream_service::{DownstreamService, OfferingKind},
        user_api_key::UserApiKey,
        user_service::UserService,
    },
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
    let row = db
        .collection::<UserService>(crate::models::user_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&resolution.user_service_id,"is_active":true,"deleted_at":null})
        .await?
        .ok_or_else(|| AppError::NotFound("Service unavailable".into()))?;
    let Some(catalog_id) = row.catalog_service_id else {
        return Err(AppError::BadRequest("Unsupported catalogue route".into()));
    };
    let catalog = db
        .collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&catalog_id,"is_active":true})
        .await?
        .ok_or_else(|| AppError::NotFound("Service unavailable".into()))?;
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
        owner: row.user_id,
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

use std::collections::{HashMap, HashSet};

use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{Document, doc},
};

use crate::{
    errors::{AppError, AppResult},
    models::{
        consent::{COLLECTION_NAME as CONSENTS, Consent},
        downstream_service::{AppAccess, COLLECTION_NAME as CATALOG, DownstreamService},
        oauth_client::{COLLECTION_NAME as CLIENTS, OauthClient},
    },
    mw::auth::AuthMethod,
};

pub(crate) const READINESS: &str = "oauth:catalog-service-answers-v1";

pub(crate) fn calling_app<'a>(
    method: &AuthMethod,
    oauth: Option<&'a str>,
    acting: Option<&'a str>,
    key_client: Option<&'a str>,
) -> Option<&'a str> {
    match method {
        AuthMethod::Delegated => Some(acting.unwrap_or_default()),
        AuthMethod::AccessToken => oauth,
        AuthMethod::ApiKey => key_client,
        _ => None,
    }
}

pub(crate) fn validate(
    visibility: &str,
    service_type: &str,
    slug: &str,
    provider_config_id: Option<&str>,
    has_platform_key: bool,
) -> AppResult<()> {
    if has_platform_key {
        return Err(AppError::ValidationError(
            "Neither app_access nor refused_app_ids can be combined with platform_key".into(),
        ));
    }
    if visibility != "private"
        || service_type != "http"
        || super::llm_gateway_service::gateway_provider(slug, provider_config_id).is_some()
    {
        return Err(AppError::ValidationError(
            "app_access and refused_app_ids require a private HTTP service outside the LLM gateway"
                .into(),
        ));
    }
    Ok(())
}

pub(crate) fn validate_with_provider(
    service: &DownstreamService,
    provider_config_id: Option<&str>,
) -> AppResult<()> {
    if service.app_access.is_none() && service.refused_app_ids.is_empty() {
        return Ok(());
    }
    validate(
        &service.visibility,
        &service.service_type,
        &service.slug,
        provider_config_id,
        service.platform_key.is_some(),
    )
}

pub(crate) async fn require_ready(db: &Database) -> AppResult<()> {
    use super::{feature_flag_service as flags, security_readiness_service};
    if !flags::app_token_management_enforced(db).await? {
        return Err(AppError::ValidationError(format!(
            "Enable {} globally before configuring app access",
            flags::APP_TOKEN_MANAGEMENT_FLAG_KEY
        )));
    }
    security_readiness_service::require_serving(db, READINESS)
        .await
        .map_err(|error| match error {
            AppError::SecurityReadinessUnavailable => AppError::ValidationError(format!(
                "Wait for all servers to support {READINESS} before configuring app access"
            )),
            other => other,
        })
}

#[derive(Default)]
pub(crate) struct AppConsents(HashMap<String, Consent>);

impl AppConsents {
    pub(crate) async fn for_person<'a>(
        db: &Database,
        user: &str,
        services: impl IntoIterator<Item = &'a DownstreamService>,
    ) -> AppResult<Self> {
        let mut listed = Vec::new();
        let mut configured = Vec::new();
        for service in services {
            if let Some(ids) = &service.developer_app_ids {
                listed.extend(ids.iter().map(String::as_str));
            }
            if service.app_access.is_some() {
                configured.push(service.id.as_str());
            }
        }
        if listed.is_empty() && configured.is_empty() {
            return Ok(Self::default());
        }
        let filter = if configured.is_empty() {
            doc! {"client_id":{"$in":listed}}
        } else {
            doc! {"$or": [
                {"client_id": {"$in": listed}},
                {"service_answers": {"$elemMatch": {
                    "catalog_service_id": {"$in": configured}, "allowed": true,
                }}},
            ]}
        };
        Self::load(db, user, filter).await
    }

    async fn load(db: &Database, user: &str, selector: Document) -> AppResult<Self> {
        let filter = doc! {
            "user_id": user,
            "$and": [selector, {"$or": [
                {"expires_at": null},
                {"expires_at": {"$gt": mongodb::bson::DateTime::now()}},
            ]}],
        };
        let consents: Vec<Consent> = db
            .collection::<Consent>(CONSENTS)
            .find(filter)
            .await?
            .try_collect()
            .await?;
        if consents.is_empty() {
            return Ok(Self::default());
        }
        let ids: Vec<_> = consents
            .iter()
            .map(|grant| grant.client_id.as_str())
            .collect();
        let active: Vec<OauthClient> = db
            .collection::<OauthClient>(CLIENTS)
            .find(doc! {"_id":{"$in":ids},"is_active":true})
            .await?
            .try_collect()
            .await?;
        let active: HashSet<_> = active.into_iter().map(|client| client.id).collect();
        Ok(Self(
            consents
                .into_iter()
                .filter(|grant| active.contains(&grant.client_id))
                .map(|grant| (grant.client_id.clone(), grant))
                .collect(),
        ))
    }

    pub(crate) fn person(&self, service: &DownstreamService) -> Option<&str> {
        if let Some(listed) = &service.developer_app_ids {
            for id in listed {
                if let Some(grant) = self.0.get(id) {
                    return Some(&grant.client_id);
                }
            }
        }
        service.app_access?;
        self.0
            .values()
            .filter(|grant| has_yes(grant, service))
            .map(|grant| grant.client_id.as_str())
            .min()
    }

    pub(crate) async fn for_calls<'a>(
        db: &Database,
        user: &str,
        app: Option<&str>,
        services: impl IntoIterator<Item = &'a DownstreamService>,
    ) -> AppResult<Self> {
        let Some(app) = app else {
            return Ok(Self::default());
        };
        if !services.into_iter().any(|row| {
            row.app_access == Some(AppAccess::PeopleChoose)
                && !listed(row, app)
                && !refused(row, app)
        }) {
            return Ok(Self::default());
        }
        Self::load(db, user, doc! {"client_id":app}).await
    }

    pub(crate) fn permits_call(&self, row: &DownstreamService, app: Option<&str>) -> bool {
        let (Some(mode), Some(app)) = (row.app_access, app) else {
            return true;
        };
        !app.is_empty()
            && !refused(row, app)
            && (listed(row, app)
                || (mode == AppAccess::PeopleChoose
                    && self.0.get(app).is_some_and(|grant| has_yes(grant, row))))
    }
}

fn listed(row: &DownstreamService, app: &str) -> bool {
    row.developer_app_ids
        .as_ref()
        .is_some_and(|ids| ids.iter().any(|id| id == app))
}

fn refused(row: &DownstreamService, app: &str) -> bool {
    row.refused_app_ids.iter().any(|id| id == app)
}

fn has_yes(grant: &Consent, row: &DownstreamService) -> bool {
    !refused(row, &grant.client_id)
        && grant
            .service_answers
            .iter()
            .any(|answer| answer.catalog_service_id == row.id && answer.allowed)
}

pub(crate) async fn require_call(
    db: &Database,
    user: &str,
    row: &DownstreamService,
    app: Option<&str>,
) -> AppResult<()> {
    let grants = AppConsents::for_calls(db, user, app, [row]).await?;
    if !grants.permits_call(row, app) {
        return Err(AppError::NotFound("Service not found".into()));
    }
    Ok(())
}

pub(crate) async fn recheck_after_approval(
    db: &Database,
    user: &str,
    catalog_id: &str,
    app: Option<&str>,
) -> AppResult<()> {
    if app.is_some()
        && let Some(row) = db
            .collection::<DownstreamService>(CATALOG)
            .find_one(doc! {"_id":catalog_id,"app_access":{"$ne":null}})
            .await?
    {
        require_call(db, user, &row, app).await?;
    }
    Ok(())
}

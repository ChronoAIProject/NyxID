use super::*;
use crate::services::platform_key_service;

/// Provision an authenticated owner-bound platform connection using the same
/// endpoint/service storage and uniqueness checks as every unified connection.
#[allow(clippy::too_many_arguments)]
pub async fn create_platform_key(
    db: &mongodb::Database,
    owner_id: &str,
    actor_id: &str,
    slug: &str,
    label: &str,
    slug_override: Option<&str>,
    admin_only: bool,
    reserved_id: Option<&str>,
) -> AppResult<CreateKeyResult> {
    let catalog = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "slug": slug, "is_active": true })
        .await?
        .ok_or_else(|| AppError::NotFound("Service is no longer available".to_string()))?;
    if crate::services::retired_service_service::is_retired(&catalog) {
        return Err(AppError::NotFound(
            "Service is no longer available".to_string(),
        ));
    }
    platform_key_service::require(db, &catalog, owner_id).await?;
    if actor_id != owner_id {
        crate::services::catalog_service::require_connection_access(db, actor_id, &catalog).await?;
    }
    let access = crate::services::org_service::resolve_owner_access(db, actor_id, owner_id).await?;
    if !access.can_write() {
        return Err(AppError::NotFound(
            "Service is no longer available".to_string(),
        ));
    }
    let (auth_method, auth_key_name) = platform_key_service::effective_auth(db, &catalog).await?;
    let slug = resolve_unique_slug(
        db,
        owner_id,
        slug_override.unwrap_or(slug),
        if slug_override.is_some() {
            SlugCollisionStrategy::PreserveExact
        } else {
            SlugCollisionStrategy::AutoDisambiguate
        },
    )
    .await?;
    let endpoint = user_endpoint_service::create_endpoint(
        db,
        owner_id,
        label,
        &catalog.base_url,
        Some(&catalog.id),
        catalog.openapi_spec_url.as_deref(),
    )
    .await?;
    let result = user_service_service::create_user_service_with_id(
        db,
        owner_id,
        actor_id,
        &slug,
        &endpoint.id,
        None,
        &auth_method,
        &auth_key_name,
        Some(&catalog.id),
        None,
        0,
        "http",
        SshAuthMode::ProxyOnly,
        Some("platform_key"),
        Some(&endpoint.id),
        None,
        &identity_config_from_downstream_service(&catalog),
        None,
        admin_only,
        reserved_id,
        None,
    )
    .await;
    let service = match result {
        Ok(service) => service,
        Err(error) => {
            cleanup_auto_provision_endpoint(db, owner_id, &endpoint.id).await;
            return Err(error);
        }
    };
    Ok(CreateKeyResult {
        endpoint,
        api_key: None,
        service,
        ssh_host: None,
        ssh_port: None,
        ssh_ca_public_key: None,
        ssh_allowed_principals: None,
        ssh_certificate_ttl_minutes: None,
    })
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub async fn switch_credential_binding(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    owner_id: &str,
    service_id: &str,
    use_platform_key: bool,
    credential: Option<&str>,
    oauth_client_credentials: OauthClientCredentialsInput<'_>,
) -> AppResult<()> {
    switch_credential_binding_for_actor(
        db,
        encryption_keys,
        owner_id,
        service_id,
        use_platform_key,
        credential,
        oauth_client_credentials,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn switch_credential_binding_for_actor(
    db: &mongodb::Database,
    encryption_keys: &EncryptionKeys,
    owner_id: &str,
    service_id: &str,
    use_platform_key: bool,
    credential: Option<&str>,
    oauth_client_credentials: OauthClientCredentialsInput<'_>,
    audit_actor: Option<&crate::services::audit_service::AuditActor>,
) -> AppResult<()> {
    let service = user_service_service::get_user_service(db, owner_id, service_id).await?;
    let catalog_id = service.catalog_service_id.as_ref().ok_or_else(|| {
        AppError::ValidationError("Credential binding requires a catalog service".to_string())
    })?;
    let catalog = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "_id": catalog_id })
        .await?
        .ok_or_else(|| AppError::NotFound("Service is no longer available".to_string()))?;
    let (auth_method, auth_key_name) = platform_key_service::effective_auth(db, &catalog).await?;
    if use_platform_key {
        if credential.is_some()
            || service.node_id.is_some()
            || !matches!(oauth_client_credentials, OauthClientCredentialsInput::None)
        {
            return Err(AppError::ValidationError(
                "Platform keys cannot be combined with a credential, OAuth app, or node routing"
                    .to_string(),
            ));
        }
        platform_key_service::require(db, &catalog, owner_id).await?;
    } else {
        if let Some(value) = credential {
            if value.trim().is_empty() {
                return Err(AppError::ValidationError(
                    "Credential must not be empty".to_string(),
                ));
            }
            validate_catalog_credential(&catalog, value)?;
        } else {
            let provider = match catalog.provider_config_id.as_deref() {
                Some(id) => {
                    db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
                        .find_one(doc! { "_id": id, "is_active": true })
                        .await?
                }
                None => None,
            };
            if !provider
                .is_some_and(|p| matches!(p.provider_type.as_str(), "oauth2" | "device_code"))
            {
                return Err(AppError::ValidationError(
                    "Switching to your own key requires a credential or an OAuth provider"
                        .to_string(),
                ));
            }
        }
        ensure_user_api_key_for_update(
            db,
            encryption_keys,
            owner_id,
            service_id,
            Some(&auth_method),
            credential,
            None,
            &catalog.name,
            oauth_client_credentials,
        )
        .await?;
    }
    let binding = if use_platform_key { "platform" } else { "user" };
    let intent = audit_actor
        .map(|actor| {
            crate::services::audit_service::required::intent_preserving_actor(
                actor,
                "service_credential_binding_changed",
                Some(serde_json::json!({
                    "service_id": service_id,
                    "credential_binding": binding,
                })),
            )
        })
        .transpose()?;
    let filter = doc! {
        "_id": service_id,
        "user_id": owner_id,
        "deleted_at": bson::Bson::Null,
    };
    let update = doc! {
        "$set": {
            "credential_binding": binding,
            "auth_method": &auth_method,
            "auth_key_name": &auth_key_name,
            "source": bson::Bson::Null,
            "source_id": bson::Bson::Null,
            "updated_at": bson::DateTime::from_chrono(Utc::now()),
        },
        "$inc": { "state_version": 1_i64 },
    };
    // Retain api_key_id when selecting platform. It remains a user-owned row;
    // final resolution ignores it until the binding changes back to user.
    let context = (db, &filter, &update, &intent);
    let matched = crate::services::service_history::transaction::run_send(
        db,
        &context,
        |tx, &(db, filter, update, intent)| {
            Box::pin(async move {
                let result: AppResult<bool> = async {
                    let updated = crate::services::service_history::collection::<UserService>(
                        db,
                        crate::models::user_service::COLLECTION_NAME,
                    )
                    .update_one(filter.clone(), update.clone())
                    .session(&mut *tx)
                    .await?;
                    if updated.matched_count != 1 {
                        return Ok(false);
                    }
                    if let Some(intent) = intent.as_ref() {
                        crate::services::security_effect_service::enqueue_in_session(
                            db,
                            tx,
                            std::slice::from_ref(intent),
                        )
                        .await?;
                    }
                    Ok(true)
                }
                .await;
                crate::services::api_key_mutation_service::transaction_result(result)
            })
        },
    )
    .await
    .map_err(crate::services::api_key_mutation_service::map_transaction_error)?;
    if !matched {
        return Err(AppError::NotFound("User service not found".to_string()));
    }
    Ok(())
}

/// Lifecycle of an explicitly selected platform connection. Catalog authorization
/// is checked again on enable; disabling remains possible after revocation.
#[cfg(test)]
pub async fn set_platform_connection_active(
    db: &mongodb::Database,
    owner_id: &str,
    service_id: &str,
    active: bool,
) -> AppResult<()> {
    set_platform_connection_active_for_actor(db, owner_id, service_id, active, None).await
}

pub async fn set_platform_connection_active_for_actor(
    db: &mongodb::Database,
    owner_id: &str,
    service_id: &str,
    active: bool,
    audit_actor: Option<&crate::services::audit_service::AuditActor>,
) -> AppResult<()> {
    let service = user_service_service::get_user_service(db, owner_id, service_id).await?;
    if active {
        let catalog = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": service.catalog_service_id.as_deref().unwrap_or("") })
            .await?
            .ok_or_else(|| AppError::NotFound("Service is no longer available".to_string()))?;
        platform_key_service::require(db, &catalog, owner_id).await?;
    }
    let intent = audit_actor
        .map(|actor| {
            crate::services::audit_service::required::intent_preserving_actor(
                actor,
                if active {
                    "service_enabled"
                } else {
                    "service_disabled"
                },
                Some(serde_json::json!({ "service_id": service_id })),
            )
        })
        .transpose()?;
    let filter = doc! {
        "_id": service_id,
        "user_id": owner_id,
        "credential_binding": "platform",
        "deleted_at": bson::Bson::Null,
    };
    let update = doc! {
        "$set": {
            "is_active": active,
            "updated_at": bson::DateTime::from_chrono(Utc::now()),
        },
        "$inc": { "state_version": 1_i64 },
    };
    let context = (db, &filter, &update, &intent);
    let matched = crate::services::service_history::transaction::run_send(
        db,
        &context,
        |tx, &(db, filter, update, intent)| {
            Box::pin(async move {
                let result: AppResult<bool> = async {
                    let updated = crate::services::service_history::collection::<UserService>(
                        db,
                        crate::models::user_service::COLLECTION_NAME,
                    )
                    .update_one(filter.clone(), update.clone())
                    .session(&mut *tx)
                    .await?;
                    if updated.matched_count != 1 {
                        return Ok(false);
                    }
                    if let Some(intent) = intent.as_ref() {
                        crate::services::security_effect_service::enqueue_in_session(
                            db,
                            tx,
                            std::slice::from_ref(intent),
                        )
                        .await?;
                    }
                    Ok(true)
                }
                .await;
                crate::services::api_key_mutation_service::transaction_result(result)
            })
        },
    )
    .await
    .map_err(crate::services::api_key_mutation_service::map_transaction_error)?;
    if !matched {
        return Err(AppError::NotFound("User service not found".to_string()));
    }
    Ok(())
}

/// Only presentation and per-user header settings can be changed with a
/// platform binding. Endpoint/auth/routing remain catalog-owned.
#[allow(clippy::too_many_arguments)]
pub async fn update_platform_connection_cosmetics_for_actor(
    db: &mongodb::Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    owner_id: &str,
    actor_id: &str,
    service_id: &str,
    label: Option<&str>,
    skills: Option<Vec<String>>,
    active: Option<bool>,
    admin_only: Option<bool>,
    user_agent: Option<&str>,
    headers: Option<&Option<Vec<crate::models::default_request_header::DefaultRequestHeader>>>,
    audit_actor: Option<&crate::services::audit_service::AuditActor>,
) -> AppResult<()> {
    let service = user_service_service::get_user_service(db, owner_id, service_id).await?;
    user_service_service::ensure_service_fields_editable(&service, &[])?;
    if active.is_none()
        && label.is_none()
        && skills.is_none()
        && admin_only.is_none()
        && user_agent.is_none()
        && headers.is_none()
    {
        return Err(AppError::BadRequest(
            "At least one field must be provided".to_string(),
        ));
    }
    if let Some(active) = active
        && label.is_none()
        && skills.is_none()
        && admin_only.is_none()
        && user_agent.is_none()
        && headers.is_none()
    {
        return set_platform_connection_active_for_actor(
            db,
            owner_id,
            service_id,
            active,
            audit_actor,
        )
        .await;
    }
    let endpoint_update = if label.is_some() || skills.is_some() {
        let skills = match skills {
            None => user_endpoint_service::RecommendedSkillsUpdate::Leave,
            Some(skills) => user_endpoint_service::RecommendedSkillsUpdate::Set(skills),
        };
        Some(user_endpoint_service::build_endpoint_update(
            None,
            label,
            user_endpoint_service::OpenApiSpecUrlUpdate::Leave,
            skills,
        )?)
    } else {
        None
    };
    let mut prepared = user_service_service::prepare_service_update(
        db,
        Some(keys),
        owner_id,
        actor_id,
        service_id,
        None,
        None,
        None,
        None,
        active,
        None,
        user_agent,
        headers,
        None,
        admin_only,
    )
    .await?;
    prepared.filter.insert("credential_binding", "platform");
    prepared.filter.insert("deleted_at", bson::Bson::Null);

    let mut intents = Vec::new();
    if let Some(actor) = audit_actor {
        let event_type = match active {
            Some(true) => "service_enabled",
            Some(false) => "service_disabled",
            None => "service_updated",
        };
        intents.push(
            crate::services::audit_service::required::intent_preserving_actor(
                actor,
                event_type,
                Some(serde_json::json!({ "service_id": service_id })),
            )?,
        );
    }
    if let Some(names) = prepared.audit_default_header_names.as_deref() {
        intents.push(user_service_service::build_default_headers_audit_intent(
            actor_id, owner_id, service_id, names,
        )?);
    }

    let headers_present = headers.is_some();
    let endpoint_id = service.endpoint_id.as_str();
    let context = (
        db,
        owner_id,
        actor_id,
        service_id,
        endpoint_id,
        &prepared.filter,
        &prepared.update,
        &endpoint_update,
        admin_only,
        headers_present,
        &intents,
    );
    crate::services::service_history::transaction::run_send(db, &context, |tx, context| {
        let &(
            db,
            owner_id,
            actor_id,
            service_id,
            endpoint_id,
            filter,
            update,
            endpoint_update,
            admin_only,
            headers_present,
            intents,
        ) = context;
        Box::pin(async move {
            let result: AppResult<()> = async {
                let updated = crate::services::service_history::collection::<UserService>(
                    db,
                    crate::models::user_service::COLLECTION_NAME,
                )
                .update_one(filter.clone(), update.clone())
                .session(&mut *tx)
                .await?;
                if updated.matched_count != 1 {
                    if headers_present
                        && db
                            .collection::<bson::Document>(
                                crate::models::user_service::COLLECTION_NAME,
                            )
                            .find_one(doc! {
                                "_id": service_id,
                                "user_id": owner_id,
                                "credential_binding": "platform",
                                "deleted_at": bson::Bson::Null,
                            })
                            .projection(doc! { "_id": 1 })
                            .session(&mut *tx)
                            .await?
                            .is_some()
                    {
                        return Err(AppError::Conflict(
                            "Default headers or owner changed; reload and retry".into(),
                        ));
                    }
                    return Err(AppError::NotFound("User service not found".to_string()));
                }
                if let Some(ep_update) = endpoint_update.as_ref() {
                    let ep = crate::services::service_history::collection::<UserEndpoint>(
                        db,
                        crate::models::user_endpoint::COLLECTION_NAME,
                    )
                    .update_one(
                        doc! { "_id": endpoint_id, "user_id": owner_id },
                        ep_update.clone(),
                    )
                    .session(&mut *tx)
                    .await?;
                    if ep.matched_count == 0 {
                        return Err(AppError::NotFound("Endpoint not found".to_string()));
                    }
                }
                if admin_only == Some(false) {
                    crate::services::org_role_scope_service::add_service_to_configured_role_scope_in_session(
                        db,
                        tx,
                        owner_id,
                        crate::models::org_membership::OrgRole::Member,
                        service_id,
                        actor_id,
                    )
                    .await?;
                }
                crate::services::security_effect_service::enqueue_in_session(db, tx, intents)
                    .await?;
                Ok(())
            }
            .await;
            crate::services::api_key_mutation_service::transaction_result(result)
        })
    })
    .await
    .map_err(crate::services::api_key_mutation_service::map_transaction_error)
}

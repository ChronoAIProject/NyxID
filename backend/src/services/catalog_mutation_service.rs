//! Commit-time catalog authority shared by service and operation mutations.
use super::{audit_service::AuditActor, tools_manager_service};
use crate::{
    errors::{AppError, AppResult},
    models::{
        downstream_service::{COLLECTION_NAME, DownstreamService, OfferingKind},
        security_effect_intent::SecurityEffectIntent,
    },
};
use chrono::{DateTime, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};

#[derive(Clone)]
pub struct Authority {
    pub catalog_base_url: String,
    pub catalog_base_aliases: Vec<String>,
    pub actor: AuditActor,
    /// Captured from the authenticated request, never inferred from a user row.
    pub first_party_human: bool,
    /// Bind privileged ingress validation to a live Admin role at commit.
    pub admin_required: bool,
    /// Explicit denial captured from the HTTP request's verified session.
    pub privileged_mfa_denied: bool,
}

pub async fn fence(
    db: &Database,
    session: &mut ClientSession,
    observed: &DownstreamService,
    authority: Option<&Authority>,
) -> AppResult<(DownstreamService, bool)> {
    check_parent(db, session, observed, authority, true).await
}

pub async fn validate_parent(
    db: &Database,
    session: &mut ClientSession,
    observed: &DownstreamService,
    authority: Option<&Authority>,
) -> AppResult<(DownstreamService, bool)> {
    check_parent(db, session, observed, authority, false).await
}

async fn check_parent(
    db: &Database,
    session: &mut ClientSession,
    observed: &DownstreamService,
    authority: Option<&Authority>,
    write_fence: bool,
) -> AppResult<(DownstreamService, bool)> {
    let live = db
        .collection::<DownstreamService>(COLLECTION_NAME)
        .find_one(doc! {"_id": &observed.id})
        .session(&mut *session)
        .await?
        .ok_or_else(|| {
            AppError::Conflict("Service no longer exists; reload before retrying".into())
        })?;
    if authority_projection(&live)? != authority_projection(observed)? {
        return Err(AppError::Conflict(
            "Service authority or contract changed; reload before retrying".into(),
        ));
    }
    let tool = live.offering_kind == OfferingKind::Tool;
    let mut admin = false;
    if let Some(authority) = authority {
        // Foreign shared rows and public manager-created rows require a live
        // Catalog permission. Legacy creators retain their existing fallback.
        let catalog = (live.catalog_manager_created && live.visibility != "private")
            || (is_shared_catalog_row(&live) && live.created_by != authority.actor.user_id);
        if (tool || catalog) && !authority.first_party_human {
            return Err(AppError::Forbidden(
                "Catalog mutation requires first-party human authority".into(),
            ));
        }
        let permission = if tool {
            Some(crate::models::role::TOOLS_WRITE_PERMISSION)
        } else if catalog {
            Some(crate::models::role::CATALOG_SERVICES_WRITE_PERMISSION)
        } else {
            None
        };
        admin = tools_manager_service::role_authority(
            db,
            session,
            &authority.actor.user_id,
            permission,
            write_fence,
        )
        .await?;
        if authority.privileged_mfa_denied {
            if tool || catalog || authority.admin_required {
                return Err(AppError::MfaStepUpRequired);
            }
            admin = false;
        }
        if super::platform_key_service::model_only(&live)
            && (!authority.first_party_human || !admin)
        {
            return Err(AppError::Forbidden(
                "Model-only records require live Admin authority".into(),
            ));
        }
        if authority.admin_required && !admin {
            return Err(AppError::Forbidden("Admin authority revoked".into()));
        }
        if !admin {
            let allowed = if tool {
                live.tools_manager_created
                    && live.created_by == authority.actor.user_id
                    && live
                        .owner_user_id
                        .as_ref()
                        .is_none_or(|id| id == &authority.actor.user_id)
                    && tools_manager_service::eligible_manager_tool_in_db(
                        db,
                        &live,
                        Some(&mut *session),
                    )
                    .await?
            } else {
                live.owner_user_id.is_none()
                    && (live.created_by == authority.actor.user_id || is_shared_catalog_row(&live))
            };
            if !allowed {
                return Err(AppError::Forbidden(
                    "Service write authority changed".into(),
                ));
            }
        }
    }
    if write_fence {
        db.collection::<Document>(COLLECTION_NAME)
            .update_one(
                doc! {"_id": &live.id},
                doc! {"$inc": {"authority_fence": 1_i64}},
            )
            .session(&mut *session)
            .await?;
    }
    Ok((live, admin))
}

/// Catalog Managers can complete seeded and shared connectors. Tools keep
/// their separate authority, even when otherwise publicly visible.
pub fn is_shared_catalog_row(service: &DownstreamService) -> bool {
    service.owner_user_id.is_none()
        && service.visibility == "public"
        && service.service_type == "http"
        && service.service_category != "internal"
        && service.offering_kind != OfferingKind::Tool
}

fn authority_projection(service: &DownstreamService) -> AppResult<Document> {
    let mut row = bson::to_document(service).map_err(|e| AppError::Internal(e.to_string()))?;
    let mut projection = Document::new();
    for key in [
        "offering_kind",
        "owner_user_id",
        "created_by",
        "catalog_manager_created",
        "tools_manager_created",
        "visibility",
        "is_active",
        "provider_config_id",
        "service_type",
        "service_category",
        "base_url",
        "approved_private_base_url",
        "auth_method",
        "auth_scheme",
        "auth_key_name",
        "oauth_client_id",
        "credential_encrypted",
        "secret_context_versions",
        "platform_key",
        "tools_credential_frozen",
        "destination_targets",
        "identity_propagation_mode",
        "identity_include_principal",
        "identity_include_client",
        "forward_access_token",
        super::caller_token_approval::FIELD,
        "inject_delegation_token",
        "token_exchange_config",
        "default_request_headers",
        "ws_frame_injections",
        "anonymous_endpoints",
        "requires_user_credential",
    ] {
        if let Some(value) = row.remove(key) {
            projection.insert(key, value);
        }
    }
    Ok(projection)
}

pub async fn commit_update(
    db: &Database,
    observed: &DownstreamService,
    authority: &Authority,
    fields: &Document,
    filter: &Document,
    audit_key: &[u8],
) -> AppResult<DownstreamService> {
    commit_update_with_intents(db, observed, authority, fields, filter, audit_key, &[]).await
}

/// Keep the legacy representation on both catalog update paths, including skill edits.
pub(crate) fn catalog_update(mut fields: Document) -> Document {
    let mut unset = doc! {"api_spec_url": ""};
    if matches!(fields.get("identity_token_issuer"), Some(bson::Bson::Null)) {
        fields.remove("identity_token_issuer");
        unset.insert("identity_token_issuer", "");
    }
    if fields.get_bool("identity_include_client") == Ok(false) {
        fields.remove("identity_include_client");
        unset.insert("identity_include_client", "");
    }
    doc! {"$set": fields, "$unset": unset}
}

pub async fn commit_update_with_intents(
    db: &Database,
    observed: &DownstreamService,
    authority: &Authority,
    fields: &Document,
    filter: &Document,
    audit_key: &[u8],
    intents: &[SecurityEffectIntent],
) -> AppResult<DownstreamService> {
    let db = db.clone();
    let observed = observed.clone();
    let authority = authority.clone();
    let fields = fields.clone();
    let filter = filter.clone();
    let key = zeroize::Zeroizing::new(audit_key.to_vec());
    let intents = intents.to_vec();
    let context = (&db, &observed, &authority, &fields, &filter, &key, &intents);
    super::transaction_service::run_db_only(&db, &context, |session, context| {
        let &(db, observed, authority, fields, filter, key, intents) = context;
        Box::pin(async move {
            let (live, admin) = fence(db, session, observed, Some(authority)).await?;
            let tool = live.offering_kind == OfferingKind::Tool;
            require_desired_kind(&live, fields, authority, admin)?;
            validate_update_fields(db, session, &live, fields, authority, admin, Some(key)).await?;
            if fields.get_str("offering_kind") == Ok("tool") {
                require_providerless_tool(db, session, &live).await?;
            }
            if tool && (fields.contains_key("credential_encrypted") || fields.contains_key("base_url")) && live.updated_at != observed.updated_at {
                return Err(AppError::Conflict("Tool credential or destination revision changed".into()));
            }
            if tool && !admin && (fields.contains_key("credential_encrypted") || fields.contains_key("base_url"))
                && (live.tools_credential_frozen || !live.credential_encrypted.is_empty()) {
                return Err(AppError::Forbidden("Tool credential and destination are frozen; ask an Admin".into()));
            }
            if let Ok(url) = fields.get_str("icon_url") {
                let id = super::catalog_icon_service::asset_id_with_aliases(&authority.catalog_base_url, &authority.catalog_base_aliases, url)?;
                super::catalog_icon_service::require_asset(db, id, Some(&mut *session)).await?;
            }
            if let Some(rules) = fields.get("anonymous_endpoints") {
                let rules: Vec<crate::models::downstream_service::AnonymousEndpointRule> = bson::from_bson(rules.clone()).map_err(|e| AppError::Internal(format!("Invalid anonymous rules: {e}")))?;
                super::anonymous_endpoint_service::validate_rules_for_service(&live, &rules)?;
            }
            if tool && (tools_manager_service::tool_contract_changed(&live, fields)?
                || fields.get_str("offering_kind").is_ok_and(|kind| kind != "tool")) {
                super::service_endpoint_service::demote_tool_in_session(db, session, &live.id, None, Some((&authority.actor, key))).await?;
            }
            let updated = db.collection::<DownstreamService>(COLLECTION_NAME).find_one_and_update(
                filter.clone(), catalog_update(fields.clone())
            ).return_document(mongodb::options::ReturnDocument::After).session(&mut *session).await?
                .ok_or_else(|| AppError::Conflict("Service changed or identity reconciliation is pending".into()))?;
            if tool {
                super::audit_service::log_actor_event_in_session(db, session, key, &authority.actor, "tools_manager_updated",
                    serde_json::json!({"service_id":live.id,"authority":if admin {"admin"} else {"tools_manager"},"fields":fields.keys().filter(|k| k.as_str() != "updated_at").collect::<Vec<_>>()})).await?;
            }
            super::caller_token_approval::audit_change(db, session, key, Some(&authority.actor), &live, &updated.caller_token_approved_destinations).await?;
            super::security_effect_service::enqueue_in_session(db, session, intents).await?;
            Ok(updated)
        })
    }).await
}

pub struct DeactivationCommit {
    pub already_inactive: bool,
    pub cleanup_marker: Option<DateTime<Utc>>,
    pub deactivated_oauth_client_id: Option<String>,
}

/// Deactivate a catalog service atomically with its OIDC OAuth client (if any),
/// a durable legacy-connection cleanup marker, and the `service_deleted` audit
/// intent. Calling on an already-inactive service verifies authority without
/// emitting a duplicate `service_deleted` intent.
pub async fn commit_deactivation(
    db: &Database,
    observed: &DownstreamService,
    authority: &Authority,
    now: DateTime<Utc>,
    audit_key: &[u8],
    intent: &SecurityEffectIntent,
) -> AppResult<DeactivationCommit> {
    let db = db.clone();
    let observed = observed.clone();
    let authority = authority.clone();
    let key = zeroize::Zeroizing::new(audit_key.to_vec());
    let intent = intent.clone();
    let context = (&db, &observed, &authority, now, &key, &intent);
    super::transaction_service::run_db_only(&db, &context, |session, context| {
        let &(db, observed, authority, now, key, intent) = context;
        Box::pin(async move {
            let now_bson = bson::DateTime::from_chrono(now);
            let deactivate_fields = doc! {
                "is_active": false,
                "updated_at": now_bson,
                super::catalog_deactivation_service::MARKER_FIELD: now_bson,
            };
            if !observed.is_active {
                let (live, admin) = validate_parent(db, session, observed, Some(authority)).await?;
                require_desired_kind(&live, &deactivate_fields, authority, admin)?;
                validate_update_fields(
                    db,
                    session,
                    &live,
                    &deactivate_fields,
                    authority,
                    admin,
                    Some(key),
                )
                .await?;
                return Ok(DeactivationCommit {
                    cleanup_marker: live.deactivation_cleanup_pending_at,
                    already_inactive: true,
                    deactivated_oauth_client_id: None,
                });
            }
            let (live, admin) = fence(db, session, observed, Some(authority)).await?;
            let tool = live.offering_kind == OfferingKind::Tool;
            require_desired_kind(&live, &deactivate_fields, authority, admin)?;
            validate_update_fields(
                db,
                session,
                &live,
                &deactivate_fields,
                authority,
                admin,
                Some(key),
            )
            .await?;
            let _updated = db
                .collection::<DownstreamService>(COLLECTION_NAME)
                .find_one_and_update(
                    doc! { "_id": &live.id, "is_active": true },
                    doc! { "$set": &deactivate_fields, "$unset": { "api_spec_url": "" } },
                )
                .return_document(mongodb::options::ReturnDocument::After)
                .session(&mut *session)
                .await?
                .ok_or_else(|| {
                    AppError::Conflict(
                        "Service changed or identity reconciliation is pending".into(),
                    )
                })?;
            if let Some(client_id) = live.oauth_client_id.as_deref() {
                db.collection::<Document>(crate::models::oauth_client::COLLECTION_NAME)
                    .update_one(
                        doc! { "_id": client_id },
                        doc! {
                            "$set": {
                                "is_active": false,
                                "updated_at": now_bson,
                            },
                            "$inc": { "machine_external_security_revision": 1_i64 },
                        },
                    )
                    .session(&mut *session)
                    .await?;
                super::identity_event_service::revoke_consents(db, session, client_id).await?;
            }
            if tool {
                super::audit_service::log_actor_event_in_session(
                    db,
                    session,
                    key,
                    &authority.actor,
                    "tools_manager_updated",
                    serde_json::json!({
                        "service_id": live.id,
                        "authority": if admin { "admin" } else { "tools_manager" },
                        "fields": ["is_active"],
                    }),
                )
                .await?;
            }
            super::security_effect_service::enqueue_in_session(
                db,
                session,
                std::slice::from_ref(intent),
            )
            .await?;
            Ok(DeactivationCommit {
                deactivated_oauth_client_id: live.oauth_client_id,
                cleanup_marker: Some(now),
                already_inactive: false,
            })
        })
    })
    .await
}

/// Recheck the field-dependent boundaries against live rows within the same
/// transaction as the mutation (also used by skill metadata updates).
pub(crate) async fn validate_update_fields(
    db: &Database,
    session: &mut ClientSession,
    live: &DownstreamService,
    fields: &Document,
    authority: &Authority,
    admin: bool,
    audit_key: Option<&[u8]>,
) -> AppResult<()> {
    if (fields.get_bool("identity_include_principal") == Ok(true)
        || fields.get_bool("identity_include_client") == Ok(true))
        && (!admin || !authority.first_party_human)
    {
        return Err(AppError::Forbidden(
            "Principal disclosure requires platform Admin authority".into(),
        ));
    }
    if fields.get_bool("is_active") == Ok(true) && live.deactivation_cleanup_pending_at.is_some() {
        return Err(AppError::Conflict(
            "Service deactivation cleanup is still in progress; retry shortly".into(),
        ));
    }
    if let Some(provider_id) = &live.provider_config_id
        && let Some(provider) = db
            .collection::<crate::models::provider_config::ProviderConfig>(
                crate::models::provider_config::COLLECTION_NAME,
            )
            .find_one(doc! {"_id": provider_id})
            .session(&mut *session)
            .await?
        && provider.apex_profile.is_some()
    {
        let mut desired =
            bson::to_document(live).map_err(|_| AppError::Internal("Invalid catalog".into()))?;
        desired.extend(fields.clone());
        let desired = bson::from_document(desired)
            .map_err(|_| AppError::ValidationError("Invalid managed APEX catalog".into()))?;
        super::apex_oauth_service::validate_catalog(&provider, &desired)?;
        if !admin
            && (fields.contains_key("provider_config_id")
                || fields.contains_key("base_url")
                || fields.contains_key("destination_targets")
                || fields.contains_key("default_request_headers")
                || fields.contains_key("platform_key"))
        {
            return Err(AppError::Forbidden(
                "Managed APEX destinations require a platform Admin".into(),
            ));
        }
    }
    if let Ok(approved) = fields.get_str("approved_private_base_url")
        && (!admin
            || !authority.first_party_human
            || live.owner_user_id.is_some()
            || approved != fields.get_str("base_url").unwrap_or(&live.base_url))
    {
        return Err(AppError::Forbidden(
            "Private destination approval requires platform Admin authority".into(),
        ));
    }
    if let Some(value) = fields.get("approved_private_base_url") {
        let approved = value.as_str();
        if live.approved_private_base_url.as_deref() != approved {
            super::audit_service::log_actor_event_in_session(
                db,
                session,
                audit_key
                    .ok_or_else(|| AppError::Internal("Catalog audit key unavailable".into()))?,
                &authority.actor,
                "catalog_private_destination_changed",
                serde_json::json!({"service_id":live.id, "approved":approved.is_some()}),
            )
            .await?;
        }
    }
    if let Some(value) = fields.get("billing") {
        let requested: Option<crate::models::service_billing::ServiceBilling> =
            bson::from_bson(value.clone())
                .map_err(|_| AppError::ValidationError("Invalid billing configuration".into()))?;
        super::billing::model_tariffs::validate_catalog_update(
            live.billing.as_ref(),
            requested.as_ref(),
        )?;
    }
    if let Some(value) = fields.get("platform_key") {
        let next: Option<crate::models::downstream_service::PlatformKeyConfig> =
            bson::from_bson(value.clone())
                .map_err(|_| AppError::ValidationError("Invalid platform key policy".into()))?;
        if super::platform_key_service::model_only(live)
            && next.as_ref().map(|c| c.purpose) != live.platform_key.as_ref().map(|c| c.purpose)
        {
            return Err(AppError::ValidationError(
                "Model-only credential purpose cannot be changed".into(),
            ));
        }
    }
    let next_model_only = fields
        .get_document("platform_key")
        .ok()
        .and_then(|p| p.get_str("purpose").ok())
        .is_some_and(|purpose| purpose != "ordinary");
    if super::platform_key_service::model_only(live) || next_model_only {
        let mut candidate = bson::to_document(live)
            .map_err(|_| AppError::Internal("Invalid catalog record".into()))?;
        candidate.extend(fields.clone());
        super::platform_key_service::validate_model_purpose(
            &bson::from_document(candidate)
                .map_err(|_| AppError::ValidationError("Invalid catalog update".into()))?,
        )?;
    }
    if let Some(scheme) = fields.get("auth_scheme") {
        let scheme: Option<String> = bson::from_bson(scheme.clone())
            .map_err(|_| AppError::ValidationError("Invalid auth_scheme".into()))?;
        super::catalog_auth_scheme::validate(&live.auth_method, scheme.as_deref())?;
        if !admin
            && (!authority.first_party_human
                || live.offering_kind == OfferingKind::Tool
                || !live.catalog_manager_created
                || live.created_by != authority.actor.user_id)
        {
            return Err(AppError::Forbidden(
                "Only an Admin or the owning Catalog Manager may change an authorization scheme"
                    .into(),
            ));
        }
        // Public marked rows already fence Catalog authority in check_parent.
        // Private rows retain creator semantics for other fields, but D9's
        // credential-injection field still requires a live Catalog Manager.
        if !admin && live.visibility == "private" {
            tools_manager_service::role_authority(
                db,
                session,
                &authority.actor.user_id,
                Some(crate::models::role::CATALOG_SERVICES_WRITE_PERMISSION),
                true,
            )
            .await?;
        }
    }
    if admin || live.offering_kind == OfferingKind::Tool {
        return Ok(());
    }
    // Unmarked legacy creators keep their existing field permissions. Their
    // ingress field validation is bound by the parent contract projection.
    if live.created_by == authority.actor.user_id
        && (!live.catalog_manager_created || live.visibility == "private")
    {
        return Ok(());
    }
    if fields.contains_key("is_active") && live.created_by != authority.actor.user_id {
        return Err(AppError::Forbidden(
            "Only an Admin may change activation on someone else's service".into(),
        ));
    }
    if fields
        .get_str("base_url")
        .is_ok_and(|url| url != live.base_url)
    {
        if !live.credential_encrypted.is_empty() || live.platform_key.is_some() {
            return Err(AppError::Forbidden(
                "Only an Admin may move a service carrying a shared credential or platform key"
                    .into(),
            ));
        }
        if let Some(provider_id) = &live.provider_config_id {
            let provider = db
                .collection::<crate::models::provider_config::ProviderConfig>(
                    crate::models::provider_config::COLLECTION_NAME,
                )
                .find_one(doc! {"_id":provider_id})
                .session(&mut *session)
                .await?
                .ok_or_else(|| AppError::Conflict("Provider no longer exists".into()))?;
            if provider.created_by != authority.actor.user_id {
                return Err(AppError::Forbidden(
                    "Only an Admin may move a service using someone else's provider".into(),
                ));
            }
            db.collection::<Document>(crate::models::provider_config::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":provider_id},
                    doc! {"$inc":{"authority_fence":1_i64}},
                )
                .session(&mut *session)
                .await?;
        }
    }
    Ok(())
}

pub(crate) fn require_desired_kind(
    live: &DownstreamService,
    fields: &Document,
    authority: &Authority,
    admin: bool,
) -> AppResult<()> {
    let desired = fields.get_str("offering_kind").ok();
    if (live.offering_kind == OfferingKind::Tool || desired == Some("tool"))
        && !authority.first_party_human
    {
        return Err(AppError::Forbidden(
            "Tool mutation requires first-party human authority".into(),
        ));
    }
    if desired.is_some_and(|kind| {
        kind != if live.offering_kind == OfferingKind::Tool {
            "tool"
        } else {
            "ai_service"
        }
    }) && !admin
    {
        return Err(AppError::Forbidden(
            "Offering conversion requires Admin authority".into(),
        ));
    }
    Ok(())
}

/// OIDC catalog helpers retain their creator permissions but bind both writes
/// to the live parent. A conversion cannot inherit an OIDC request's authority.
pub async fn commit_oidc_update(
    db: &Database,
    observed: &DownstreamService,
    authority: &Authority,
    client_fields: &Document,
    service_fields: &Document,
    event: &str,
    audit_key: &[u8],
) -> AppResult<()> {
    let db = db.clone();
    let observed = observed.clone();
    let authority = authority.clone();
    let client_fields = client_fields.clone();
    let service_fields = service_fields.clone();
    let event = event.to_string();
    let key = zeroize::Zeroizing::new(audit_key.to_vec());
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .and_run2(async move |session| {
            let result = async {
                let (live, _) = fence(&db, session, &observed, Some(&authority)).await?;
                if live.offering_kind == OfferingKind::Tool || live.auth_method != "oidc" {
                    return Err(AppError::BadRequest(
                        "OIDC helpers require a non-Tool OIDC service".into(),
                    ));
                }
                let client_id = live.oauth_client_id.as_ref().ok_or_else(|| {
                    AppError::Internal("OIDC service missing oauth_client_id".into())
                })?;
                let updated = db
                    .collection::<Document>(crate::models::oauth_client::COLLECTION_NAME)
                    .update_one(doc! {"_id":client_id}, doc! {"$set":&client_fields})
                    .session(&mut *session)
                    .await?;
                if updated.matched_count != 1 {
                    return Err(AppError::NotFound("OAuth client not found".into()));
                }
                db.collection::<Document>(COLLECTION_NAME)
                    .update_one(doc! {"_id":&live.id}, doc! {"$set":&service_fields})
                    .session(&mut *session)
                    .await?;
                super::audit_service::log_actor_event_in_session(
                    &db,
                    session,
                    &key,
                    &authority.actor,
                    &event,
                    serde_json::json!({"service_id":live.id}),
                )
                .await?;
                Ok(())
            }
            .await;
            super::api_key_mutation_service::transaction_result(result)
        })
        .await
        .map_err(super::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn require_providerless_tool(
    db: &Database,
    session: &mut ClientSession,
    service: &DownstreamService,
) -> AppResult<()> {
    if service.provider_config_id.is_some()
        || db
            .collection::<Document>(crate::models::service_provider_requirement::COLLECTION_NAME)
            .find_one(doc! {"service_id":&service.id})
            .session(session)
            .await?
            .is_some()
    {
        return Err(AppError::Conflict("Tools cannot use provider links or provider requirements; remove them before conversion".into()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        models::{
            downstream_service::test_helpers::dummy_service,
            provider_config::ProviderConfig,
            role::Role,
            user::{User, UserType},
        },
        test_utils::{connect_transaction_test_database, test_auth_user, test_user},
    };

    fn authority(owner: &str) -> Authority {
        Authority {
            catalog_base_url: "http://localhost:3001".into(),
            catalog_base_aliases: Vec::new(),
            actor: AuditActor::from_auth_user(&test_auth_user(owner)),
            first_party_human: true,
            admin_required: false,
            privileged_mfa_denied: false,
        }
    }

    #[tokio::test]
    async fn ordinary_catalog_metadata_update_keeps_dangling_provider_compatibility() {
        let db = connect_transaction_test_database("catalog_dangling_provider_metadata").await;
        super::super::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        let role = db
            .collection::<Role>(crate::models::role::COLLECTION_NAME)
            .find_one(doc! {"slug":"admin"})
            .await
            .unwrap()
            .unwrap();
        let owner = uuid::Uuid::new_v4().to_string();
        let mut user = test_user(&owner, UserType::Person);
        user.role_ids.push(role.id);
        db.collection::<User>(crate::models::user::COLLECTION_NAME)
            .insert_one(user)
            .await
            .unwrap();
        let mut catalog = dummy_service();
        catalog.id = uuid::Uuid::new_v4().to_string();
        catalog.created_by = owner.clone();
        catalog.provider_config_id = Some(uuid::Uuid::new_v4().to_string());
        db.collection::<DownstreamService>(COLLECTION_NAME)
            .insert_one(&catalog)
            .await
            .unwrap();
        let fields = doc! {"description":"ordinary metadata with legacy provider link"};
        let updated = commit_update(
            &db,
            &catalog,
            &authority(&owner),
            &fields,
            &doc! {"_id":&catalog.id},
            &[0x5a; 32],
        )
        .await
        .unwrap();
        assert_eq!(
            updated.description.as_deref(),
            Some("ordinary metadata with legacy provider link")
        );
        assert_eq!(updated.provider_config_id, catalog.provider_config_id);
        let saved = db
            .collection::<DownstreamService>(COLLECTION_NAME)
            .find_one(doc! {"_id":&catalog.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.description, updated.description);
        crate::test_utils::drop_test_database(&db).await;
    }

    #[tokio::test]
    async fn managed_catalog_validation_and_admin_boundaries_use_the_mutation_session() {
        let db = connect_transaction_test_database("catalog_managed_provider_session").await;
        let owner = uuid::Uuid::new_v4().to_string();
        let provider: ProviderConfig = bson::from_document(doc! {
            "_id":uuid::Uuid::new_v4().to_string(),"slug":"fixture","name":"Fixture",
            "provider_type":"oauth2","credential_mode":"admin","is_active":true,
            "created_by":&owner,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
        }).unwrap();
        db.collection::<ProviderConfig>(crate::models::provider_config::COLLECTION_NAME)
            .insert_one(&provider)
            .await
            .unwrap();
        let mut catalog = dummy_service();
        catalog.created_by = owner.clone();
        catalog.provider_config_id = Some(provider.id.clone());
        catalog.auth_method = "bearer".into();
        catalog.auth_key_name = "Authorization".into();
        catalog.base_url = "https://fixture.example".into();
        catalog.proxy_operation_policy = Some(Default::default());
        let mut session = db.client().start_session().await.unwrap();
        session.start_transaction().await.unwrap();
        db.collection::<Document>(crate::models::provider_config::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&provider.id},
                doc! {"$set":{"apex_profile":{"environment":"sandbox","resources":[]}}},
            )
            .session(&mut session)
            .await
            .unwrap();
        let authority = authority(&owner);
        validate_update_fields(
            &db,
            &mut session,
            &catalog,
            &doc! {"description":"managed metadata"},
            &authority,
            true,
            None,
        )
        .await
        .unwrap();
        let destination = validate_update_fields(
            &db,
            &mut session,
            &catalog,
            &doc! {"base_url":&catalog.base_url},
            &authority,
            false,
            None,
        )
        .await;
        assert!(
            matches!(destination, Err(AppError::Forbidden(message)) if message.contains("Managed APEX"))
        );
        let mut invalid = catalog.clone();
        invalid.credential_encrypted = vec![1];
        let encrypted = bson::to_document(&invalid)
            .unwrap()
            .remove("credential_encrypted")
            .unwrap();
        let credential = validate_update_fields(
            &db,
            &mut session,
            &catalog,
            &doc! {"credential_encrypted":encrypted},
            &authority,
            true,
            None,
        )
        .await;
        assert!(matches!(credential, Err(AppError::ValidationError(_))));
        session.abort_transaction().await.unwrap();
        let unchanged = db
            .collection::<ProviderConfig>(crate::models::provider_config::COLLECTION_NAME)
            .find_one(doc! {"_id":&provider.id})
            .await
            .unwrap()
            .unwrap();
        assert!(unchanged.apex_profile.is_none());
        crate::test_utils::drop_test_database(&db).await;
    }
}

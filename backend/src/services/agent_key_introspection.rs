//! Service-bound RFC 7662 evidence for ordinary agent API keys.
//! The confidential resource server must be registered on the target catalog
//! service. Neither a public OAuth client nor a key's owner identity alone
//! authorizes a downstream service.

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::{Database, bson::doc};

use crate::{
    errors::{AppError, AppResult},
    models::{
        api_key::ApiKeyPurpose,
        api_key_credential::{ApiKeyCredential, COLLECTION_NAME as CREDENTIALS},
        downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService, OfferingKind},
        oauth_client::OauthClient,
        service_approval_config::{
            ApprovalEffect, ApprovalVerb, COLLECTION_NAME as APPROVAL_CONFIGS,
            ServiceApprovalConfig,
        },
        user_service::{AUTO_PROVISION_SOURCE, COLLECTION_NAME as CONNECTIONS, UserService},
    },
    services::{key_service, platform_key_service, proxy_service, rbac_helpers},
};

pub struct Evidence {
    pub principal: Option<Box<super::identity_service::PrincipalClaims>>,
    pub subject: String,
    pub service_id: String,
    pub key_id: String,
    pub scope: String,
    pub expires_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub permissions: Vec<String>,
}

fn refused() -> AppError {
    AppError::Unauthorized("Agent key is not active for this resource server".into())
}

pub async fn introspect(
    db: &Database,
    client: &OauthClient,
    service_id: &str,
    raw_key: &str,
) -> AppResult<Evidence> {
    if client.client_type != "confidential" || !client.is_active {
        return Err(refused());
    }
    let service = resource(db, &client.id, service_id).await?;
    let (subject, key, child_id) = key_service::validate_api_key(db, raw_key).await?;
    permit(db, &service, &subject, &key, child_id.clone()).await?;
    let mut expires_at = key.expires_at;
    if let Some(child_id) = child_id {
        let child = db.collection::<ApiKeyCredential>(CREDENTIALS)
            .find_one(doc! {"_id": child_id, "api_key_id": &key.id, "user_id": &subject, "is_active": true})
            .await?.ok_or_else(refused)?;
        expires_at = earliest_expiry(expires_at, child.expires_at);
    }
    if expires_at.is_some_and(|expiry| expiry <= Utc::now()) {
        return Err(refused());
    }
    // Reuse the owner lookup needed for RBAC to distinguish organization keys.
    let owner = db
        .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id": &subject})
        .await?
        .ok_or_else(refused)?;
    let rbac = rbac_helpers::resolve_rbac_from_ids(db, &owner.role_ids, &owner.group_ids).await?;
    Ok(Evidence {
        principal: service.identity_include_principal.then(|| {
            Box::new(super::identity_service::PrincipalClaims::key(
                &key.id,
                &subject,
                owner.user_type.is_org().then_some(subject.as_str()),
                None,
            ))
        }),
        subject,
        service_id: service.id,
        key_id: key.id,
        scope: key.scopes,
        expires_at,
        created_at: key.created_at,
        permissions: rbac.permissions,
    })
}

async fn resource(db: &Database, receiver: &str, service_id: &str) -> AppResult<DownstreamService> {
    let service = db
        .collection::<DownstreamService>(SERVICES)
        .find_one(doc! {"_id": service_id, "is_active": true})
        .await?
        .ok_or_else(refused)?;
    if !service
        .introspection_client_ids
        .as_ref()
        .is_some_and(|ids| ids.iter().any(|id| id == receiver))
    {
        return Err(refused());
    }
    // Service-wide evidence cannot express per-operation publication or route
    // policy. Only an ordinary HTTP resource server can use this contract.
    if service.service_type != "http"
        || service.service_category == "provider"
        || service.offering_kind == OfferingKind::Tool
        || service.proxy_operation_policy.is_some()
        || super::retired_service_service::is_retired(&service)
        || !platform_key_service::no_auth_platform_service(&service)
        || service.requires_user_credential
    {
        return Err(refused());
    }
    // Whole-service evidence is for resource servers that authenticate callers
    // themselves. Never substitute it for NyxID's credential/provider admission
    // (including the fail-closed master-credential operation policy).
    if db
        .collection::<mongodb::bson::Document>(
            crate::models::service_provider_requirement::COLLECTION_NAME,
        )
        .find_one(doc! {"service_id": service_id})
        .projection(doc! {"_id": 1})
        .await?
        .is_some()
    {
        return Err(refused());
    }
    Ok(service)
}

async fn permit(
    db: &Database,
    service: &DownstreamService,
    subject: &str,
    key: &crate::models::api_key::ApiKey,
    child_id: Option<String>,
) -> AppResult<()> {
    let service_id = &service.id;
    // Those credentials carry narrower authority than a service audience and
    // owner RBAC can encode. A request-bound protocol must preserve their live
    // operation, input, organization, turn, guest and approval fences first.
    if key.purpose != ApiKeyPurpose::General
        || !key.scopes.split_whitespace().any(|s| s == "proxy")
        || !key.assistant_operation_scopes.is_empty()
        || key.assistant_agent_owner_id.is_some()
        || key.assistant_group_id.is_some()
    {
        return Err(refused());
    }
    // Reuse the same live key owner, purpose and grant construction as proxy
    // authentication; never reconstruct a human from the key's subject alone.
    let authority = crate::mw::auth::api_key_auth_user(db, key, child_id, None, None)
        .await
        .map_err(authority_error)?;
    if authority.user_id.to_string() != subject
        || authority.assistant_chat.is_some()
        || authority.assistant_turn_fence.is_some()
        || authority.org_agent_access.is_some()
    {
        return Err(refused());
    }
    authority
        .ensure_rest_proxy_access()
        .map_err(authority_error)?;
    let mut filter = doc! {"user_id": subject, "catalog_service_id": service_id, "is_active": true, "deleted_at": null};
    if !authority.allow_all_services
        && !authority
            .allowed_service_ids
            .iter()
            .any(|id| id == service_id)
    {
        filter.insert("_id", doc! {"$in": &authority.allowed_service_ids});
    }
    // An active, owner-bound service connection must exist. Introspection never
    // provisions a connection or widens an agent's allowlist. Catalog grants
    // and UserService IDs are distinct identities in the effective allowlist.
    let mut connections = db
        .collection::<UserService>(CONNECTIONS)
        .find(filter)
        .await?;
    let mut permitted = false;
    while let Some(connection) = connections.try_next().await? {
        if connection.service_type != "http"
            || connection.node_id.is_some()
            || connection.auth_method != "none"
            || connection.api_key_id.is_some()
        {
            continue;
        }
        match proxy_service::verify_auto_provision_eligibility(db, &connection, subject).await {
            Ok(()) => {}
            Err(error) if is_unavailable(&error) => return Err(error),
            Err(_) => continue,
        }
        if !allows_service_wide_approval(db, subject, &service.id, &connection, Some(&key.id))
            .await?
        {
            continue;
        }
        if service.platform_key.is_some() {
            match platform_key_service::require(db, service, subject).await {
                Ok(()) => {}
                Err(error) if is_unavailable(&error) => return Err(error),
                Err(_) => continue,
            }
        }
        permitted = true;
        break;
    }
    if !permitted {
        return Err(refused());
    }
    Ok(())
}

// Read-only eligibility for an owner's picker. No raw credential, last-used
// update, or signed evidence. The receiver still authenticates every request.
pub(crate) struct KeyAudience(DownstreamService);

impl KeyAudience {
    pub(crate) async fn for_receiver(db: &Database, receiver: &str) -> AppResult<Self> {
        use mongodb::bson::Document;
        db.collection::<Document>(crate::models::oauth_client::COLLECTION_NAME)
            .find_one(doc! {"_id":receiver,"client_type":"confidential","is_active":true})
            .projection(doc! {"_id":1})
            .await?
            .ok_or_else(refused)?;
        let rows: Vec<Document> = db
            .collection::<Document>(SERVICES)
            .find(doc! {"is_active":true,"introspection_client_ids":receiver})
            .projection(doc! {"_id":1})
            .limit(2)
            .await?
            .try_collect()
            .await?;
        let [only] = rows.as_slice() else {
            return Err(refused());
        };
        let id = only.get_str("_id").map_err(|_| refused())?;
        Ok(Self(resource(db, receiver, id).await?))
    }

    pub(crate) async fn allows(&self, db: &Database, owner: &str, id: &str) -> AppResult<bool> {
        use super::channel_guest_access::relay::RetainedRelayKey;
        // Keep the live scope and relay fields, including any future restrictions.
        // The picker never reads the credential hash or display prefix.
        let row = db
            .collection::<mongodb::bson::Document>(crate::models::api_key::COLLECTION_NAME)
            .aggregate([
                doc! {"$match":{"_id":id,"user_id":owner,"is_active":true}},
                doc! {"$set":{"key_hash":{"$literal":""},"key_prefix":{"$literal":""}}},
            ])
            .await?
            .try_next()
            .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let retained: RetainedRelayKey =
            mongodb::bson::from_document(row).map_err(|_| refused())?;
        let check = async {
            super::key_service::client_keys::require_current(db, &retained.key).await?;
            retained.require_broad_access(db).await?;
            permit(db, &self.0, owner, &retained.key, None).await
        };
        match check.await {
            Ok(()) => Ok(true),
            Err(error) if is_unavailable(&error) => Err(error),
            Err(_) => Ok(false),
        }
    }
}

/// Audience-only evidence cannot carry a pending approval or operation rules.
/// Inspect both identities so direct catalog access cannot evade a connection's
/// policy, and use the same live global preference as ordinary proxy requests.
async fn allows_service_wide_approval(
    db: &Database,
    owner: &str,
    catalog_id: &str,
    connection: &UserService,
    api_key_id: Option<&str>,
) -> AppResult<bool> {
    let configs: Vec<ServiceApprovalConfig> = db
        .collection::<ServiceApprovalConfig>(APPROVAL_CONFIGS)
        .find(doc! {"user_id": owner, "service_id": {"$in": [catalog_id, &connection.id]}})
        .await?
        .try_collect()
        .await?;
    // Keep organization policy evaluation unchanged in P1a. Org key rules
    // are handled by the separate org-aware policy rollout (P1b).
    let org_policy = if configs
        .iter()
        .any(|config| config.rules.iter().any(|rule| !rule.api_key_ids.is_empty()))
    {
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {"_id": owner})
            .await?
            .is_some_and(|user| user.user_type.is_org())
    } else {
        false
    };
    let configs: Vec<_> = configs
        .iter()
        .filter(|config| !config.disabled)
        .filter(|config| {
            org_policy || super::approval_policy::has_policy_for_key(config, api_key_id)
        })
        .collect();
    if configs.iter().any(|config| {
        config
            .rules
            .iter()
            .any(|rule| org_policy || super::approval_policy::rule_applies_to_key(rule, api_key_id))
            || match config.default_effect {
                Some(ApprovalEffect::AutoAllow) => false,
                Some(_) => true,
                None => config.approval_required,
            }
    }) {
        return Ok(false);
    }
    if connection.source.as_deref() == Some(AUTO_PROVISION_SOURCE) {
        return Ok(true);
    }
    // An explicit unrestricted connection policy overrides the global fallback.
    if configs
        .iter()
        .any(|config| config.service_id == connection.id)
    {
        return Ok(true);
    }
    // Service-wide evidence authorizes every verb, so any gated verb refuses it.
    let mode = super::approval_service::user_approval_mode(db, owner).await?;
    Ok(![
        ApprovalVerb::Read,
        ApprovalVerb::Write,
        ApprovalVerb::Destructive,
    ]
    .iter()
    .any(|verb| mode.requires(verb)))
}

fn is_unavailable(error: &AppError) -> bool {
    matches!(
        error,
        AppError::DatabaseError(_) | AppError::Internal(_) | AppError::OrgQueryTimeout
    )
}

fn authority_error(error: AppError) -> AppError {
    if is_unavailable(&error) {
        error
    } else {
        refused()
    }
}

fn earliest_expiry(
    parent: Option<DateTime<Utc>>,
    child: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    match (parent, child) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

#[cfg(test)]
mod tests;

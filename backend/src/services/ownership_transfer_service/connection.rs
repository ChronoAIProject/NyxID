//! Personal connection handover. Keep the sender's historical IDs isolated.
use super::{TransferPreview, dependency_documents, tag_dependencies};
use crate::{
    crypto::aes::EncryptionKeys,
    errors::{AppError, AppResult},
    models::{
        agent_service_binding::COLLECTION_NAME as BINDINGS,
        api_key::COLLECTION_NAME as API_KEYS,
        approval_grant::COLLECTION_NAME as APPROVALS,
        assistant_agent::COLLECTION_NAME as AGENTS,
        assistant_sharing::CONSENTS_COLLECTION_NAME as CONSENTS,
        channel_bot::COLLECTION_NAME as BOTS,
        coordination::LEASE_COLLECTION_NAME as LEASES,
        downstream_service::{COLLECTION_NAME as CATALOG, DownstreamService},
        org_membership::{COLLECTION_NAME as MEMBERS, MemberScopeSource, OrgMembership},
        org_role_scope::{COLLECTION_NAME as ROLE_SCOPES, OrgRoleScope},
        ownership_transfer::OwnershipTransfer,
        provider_config::COLLECTION_NAME as PROVIDERS,
        service_account_key_read_grant::COLLECTION_NAME as KEY_READ_GRANTS,
        service_pool::COLLECTION_NAME as POOLS,
        service_provider_requirement::{
            COLLECTION_NAME as REQUIREMENTS, ServiceProviderRequirement,
        },
        session::COLLECTION_NAME as SESSIONS,
        trigger::COLLECTION_NAME as TRIGGERS,
        user::{User, UserType},
        user_api_key::{COLLECTION_NAME as KEYS, UserApiKey, default_credential_epoch},
        user_endpoint::{COLLECTION_NAME as ENDPOINTS, UserEndpoint},
        user_provider_token::COLLECTION_NAME as TOKENS,
        user_service::{COLLECTION_NAME as SERVICES, UserService},
    },
    services::{
        audit_service::{self, AuditActor},
        coordination_service::LeaseToken,
        credential_record_service::{self, CredentialRecord},
        feature_flag_service, security_readiness_service,
        service_history::{collection, context, transaction::Transaction},
        unified_key_service, user_service_service, user_token_service,
    },
};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use bson::{Document, doc};
use mongodb::{ClientSession, Database};
use uuid::Uuid;

pub(crate) const FLAG: &str = "connections:ownership-transfer";
const FIELD: &str = "credential_encrypted";

#[cfg(test)]
mod tests;
const UNKNOWN: &str = "App ownership could not be verified";
const SHARED: &str = "Another resource uses the endpoint or credential";
const CONFLICT: &str = "The destination already uses this slug";
const CHANNEL: &str = "A channel bot uses this credential";

#[derive(Clone, Debug, Default, serde::Serialize, utoipa::ToSchema)]
pub struct Dependent {
    pub id: String,
    pub expires_at: Option<String>,
}

#[derive(Clone, Debug, Default, serde::Serialize, utoipa::ToSchema)]
pub struct Manifest {
    #[serde(skip)]
    pub(super) refreshing: bool,
    pub slug: String,
    pub credential_class: Option<String>,
    pub endpoint_label: Option<String>,
    pub key_label: Option<String>,
    pub specialists: Vec<Dependent>,
    pub model_routes: Vec<Dependent>,
    pub agent_consents: Vec<Dependent>,
    pub key_read_grants: Vec<Dependent>,
    pub execution_permissions: Vec<Dependent>,
    pub agent_bindings: Vec<Dependent>,
    pub triggers: Vec<Dependent>,
    pub api_keys: Vec<Dependent>,
}

pub(super) fn changed() -> AppError {
    AppError::Conflict("Connection changed. Review the transfer again".into())
}

pub(crate) async fn require_enabled(db: &Database, actor: &str) -> AppResult<()> {
    if !feature_flag_service::personal_flag_enabled(db, actor, FLAG).await? {
        return Err(AppError::Forbidden(
            "Connection transfer is disabled".into(),
        ));
    }
    security_readiness_service::require_serving(db, FLAG).await
}

pub(super) async fn refresh_key(db: &Database, id: &str, owner: &str) -> AppResult<Option<String>> {
    Ok(db
        .collection::<Document>(SERVICES)
        .find_one(doc! {"_id":id, "user_id":owner,"is_active":true})
        .projection(doc! {"api_key_id":1})
        .await?
        .and_then(|row| row.get_str("api_key_id").ok().map(str::to_owned)))
}

async fn exists(
    db: &Database,
    tx: &mut ClientSession,
    name: &str,
    filter: Document,
) -> AppResult<bool> {
    Ok(db
        .collection::<Document>(name)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .session(tx)
        .await?
        .is_some())
}

fn membership(sender: &str, org: &str) -> Document {
    doc! {"member_user_id":sender,"org_user_id":org,"revoked_at":null}
}

async fn fence_membership(
    db: &Database,
    tx: &mut ClientSession,
    preview: &TransferPreview,
) -> AppResult<()> {
    if preview.destination_type == "org"
        && db
            .collection::<Document>(MEMBERS)
            .update_one(
                membership(&preview.previous_owner_user_id, &preview.new_owner_user_id),
                doc! {"$inc":{"ownership_transfer_revision":1_i64}},
            )
            .session(tx)
            .await?
            .matched_count
            != 1
    {
        return Err(changed());
    }
    Ok(())
}

pub(super) async fn fence_sender(
    db: &Database,
    tx: &mut ClientSession,
    preview: &TransferPreview,
    session: Option<&str>,
) -> AppResult<()> {
    let denied = || AppError::Forbidden("A live first-party session is required".into());
    let sid = session.ok_or_else(denied)?;
    if db.collection::<Document>(SESSIONS).update_one(
        doc!{"_id":sid,"user_id":&preview.previous_owner_user_id,"revoked":false,"expires_at":{"$gt":bson::DateTime::now()}},
        doc!{"$inc":{"ownership_transfer_revision":1_i64}}).session(&mut *tx).await?.matched_count != 1 {
        return Err(denied());
    }
    fence_membership(db, tx, preview).await
}

pub(super) async fn dependents(
    db: &Database,
    tx: &mut ClientSession,
    svc: &UserService,
    version: &mut Vec<Document>,
) -> AppResult<Manifest> {
    let mut result = Manifest {
        slug: svc.slug.clone(),
        ..Default::default()
    };
    let owner = &svc.user_id;
    for (name, group, filter, ids) in [
        (
            AGENTS,
            "agent_grants",
            doc! {"user_id":owner,"destroyed_at":null,"grants.service_ids":&svc.id},
            &mut result.specialists,
        ),
        (
            AGENTS,
            "model_routes",
            doc! {"user_id":owner,"destroyed_at":null,"owner_model_route.connection_id":&svc.id},
            &mut result.model_routes,
        ),
        (
            CONSENTS,
            CONSENTS,
            doc! {"actor_user_id":owner,"connection_id":&svc.id,"decision":{"$nin":["revoked","skip","consumed"]}},
            &mut result.agent_consents,
        ),
        (
            KEY_READ_GRANTS,
            KEY_READ_GRANTS,
            doc! {"targets":{"$elemMatch":{"owner_id":owner,"user_service_id":&svc.id}}},
            &mut result.key_read_grants,
        ),
        (
            APPROVALS,
            APPROVALS,
            doc! {"execution.v1.binding.owner_user_id":owner,"execution.v1.binding.connection_id":&svc.id,"revoked":{"$ne":true}},
            &mut result.execution_permissions,
        ),
        (
            BINDINGS,
            BINDINGS,
            doc! {"user_id":owner,"user_service_id":&svc.id},
            &mut result.agent_bindings,
        ),
        (
            TRIGGERS,
            TRIGGERS,
            doc! {"user_id":owner,"user_service_id":&svc.id},
            &mut result.triggers,
        ),
        (
            API_KEYS,
            API_KEYS,
            doc! {"user_id":owner,"allowed_service_ids":&svc.id,"allow_all_services":{"$ne":true}},
            &mut result.api_keys,
        ),
    ] {
        let mut rows = dependency_documents(
            db,
            tx,
            name,
            filter,
            doc! {"_id":1,"decision":1,"revoked":1,"expires_at":1},
        )
        .await?;
        for row in &mut rows {
            // The clock can change during an invitation without a change in consent.
            let expires_at = row
                .remove("expires_at")
                .and_then(|b| b.as_datetime().map(|d| d.to_chrono().to_rfc3339()));
            ids.push(Dependent {
                id: row.get_str("_id").map_err(|_| changed())?.to_owned(),
                expires_at,
            });
        }
        tag_dependencies(group, rows, version);
    }
    Ok(result)
}

async fn backing(
    db: &Database,
    tx: &mut ClientSession,
    name: &str,
    id: &str,
    owner: &str,
    version: &mut Vec<Document>,
) -> AppResult<Option<Document>> {
    let row = db
        .collection::<Document>(name)
        .find_one(doc! {"_id":id,"user_id":owner})
        .session(tx)
        .await?;
    if let Some(raw) = &row {
        let mut material = raw.clone();
        // A usage timestamp is independent of credential replacement.
        material.remove("last_used_at");
        version.push(doc! {"kind":name,"value":material});
    }
    Ok(row)
}

// A new personal slug must not shadow a currently executable inherited route.
async fn inherited_slug(
    db: &Database,
    tx: &mut ClientSession,
    destination: &str,
    slug: &str,
) -> AppResult<bool> {
    let mut memberships = db
        .collection::<OrgMembership>(MEMBERS)
        .find(doc! {"member_user_id": destination, "revoked_at": null})
        .session(&mut *tx)
        .await?;
    while memberships.advance(&mut *tx).await? {
        let member = memberships.deserialize_current()?;
        if !member.role.can_proxy() {
            continue;
        }
        let Some(row) = db
            .collection::<Document>(SERVICES)
            .find_one(doc! {"user_id": &member.org_user_id, "slug": slug, "is_active": true})
            .projection(doc! {"_id":1, "admin_only":1})
            .session(&mut *tx)
            .await?
        else {
            continue;
        };
        if row.get_bool("admin_only").unwrap_or(false) && !member.role.can_admin() {
            continue;
        }
        let scope = if member.scope_source == MemberScopeSource::Inherit {
            db.collection::<OrgRoleScope>(ROLE_SCOPES)
                .find_one(doc! {"org_user_id": &member.org_user_id, "role": member.role.as_str()})
                .session(&mut *tx)
                .await?
                .and_then(|s| s.allowed_service_ids)
        } else {
            member.allowed_service_ids
        };
        if crate::services::org_role_scope_service::scope_allows(
            &scope,
            row.get_str("_id").map_err(|_| changed())?,
        ) && exists(
            db,
            tx,
            crate::models::user::COLLECTION_NAME,
            doc! {"_id":&member.org_user_id,"user_type":"org","is_active":true},
        )
        .await?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn inspect(
    db: &Database,
    tx: &mut ClientSession,
    keys: Option<&EncryptionKeys>,
    raw: &Document,
    destination: &User,
    leases: &[LeaseToken],
    blockers: &mut Vec<String>,
    version: &mut Vec<Document>,
) -> AppResult<Manifest> {
    let svc: UserService = bson::from_document(raw.clone()).map_err(|_| changed())?;
    if destination.user_type == UserType::Org
        && !exists(db, tx, MEMBERS, membership(&svc.user_id, &destination.id)).await?
    {
        return Err(AppError::Forbidden(
            "Active destination membership is required".into(),
        ));
    }
    let mut manifest = dependents(db, tx, &svc, version).await?;
    if svc.credential_binding.as_deref() == Some("platform")
        || matches!(
            svc.source.as_deref(),
            Some("platform_key" | "auto_provision")
        )
    {
        blockers.push("Reconnect the platform key at the destination".into());
    }
    if svc.node_id.is_some() || svc.service_type != "http" {
        blockers.push("Only direct HTTP connections can move".into());
    }
    if exists(db, tx, POOLS, doc! {"members.user_service_id":&svc.id}).await? {
        blockers.push("Remove the connection from its service pool first".into());
    }
    if svc.identity_propagation_mode != "none"
        || svc.forward_access_token
        || svc.inject_delegation_token
        || svc
            .default_request_headers
            .as_ref()
            .is_some_and(|v| !v.is_empty())
        || !svc.ws_frame_injections.is_empty()
        || svc.custom_user_agent.is_some()
    {
        blockers.push(
            "Remove custom headers, frame rules, identity forwarding and delegation first".into(),
        );
    }
    if svc.source.is_some()
        || svc.source_id.is_some()
        || svc.source_app_id.is_some()
        || svc.rotation_predecessor_id.is_some()
        || svc.deleted_at.is_some()
        || user_service_service::validate_slug(&svc.slug).is_err()
        || !matches!(svc.credential_binding.as_deref(), None | Some("user"))
    {
        blockers.push("The connection has unsupported setup or routing state".into());
    }
    let Some(key_id) = svc.api_key_id.as_deref() else {
        blockers.push("The dedicated credential is missing".into());
        return Ok(manifest);
    };
    if exists(
        db,
        tx,
        SERVICES,
        doc! {"_id":{"$ne":&svc.id},"$or":[{"endpoint_id":&svc.endpoint_id},{"api_key_id":key_id}]},
    )
    .await?
        || exists(db, tx, BOTS, doc! {"connection_id":key_id}).await?
        || exists(
            db,
            tx,
            BINDINGS,
            doc! {"user_api_key_id":key_id,"user_service_id":{"$ne":&svc.id}},
        )
        .await?
    {
        blockers.push(SHARED.into());
    }
    let lease_name = user_token_service::user_api_key_refresh_lease_name(key_id);
    let mut refreshing = doc! {"_id":&lease_name,"expires_at":{"$gt":bson::DateTime::now()}};
    if let Some(lease) = leases.iter().find(|l| l.name == lease_name) {
        refreshing.insert("lease_id", doc! {"$ne":&lease.lease_id});
    }
    let endpoint = backing(db, tx, ENDPOINTS, &svc.endpoint_id, &svc.user_id, version).await?;
    let key = backing(db, tx, KEYS, key_id, &svc.user_id, version).await?;
    let (Some(endpoint), Some(key)) = (endpoint, key) else {
        blockers.push("The dedicated endpoint or credential is missing".into());
        return Ok(manifest);
    };
    let endpoint: UserEndpoint = bson::from_document(endpoint).map_err(|_| changed())?;
    let key: UserApiKey = bson::from_document(key).map_err(|_| changed())?;
    manifest.endpoint_label = Some(endpoint.label.clone());
    manifest.key_label = Some(key.label.clone());
    if key.access_token_encrypted.is_some()
        || key.refresh_token_encrypted.is_some()
        || key.token_scopes.is_some()
        || key.oauth_attempt_nonce.is_some()
        || key.user_oauth_client_id_encrypted.is_some()
        || key.user_oauth_client_secret_encrypted.is_some()
        || key.oauth_app_observation.is_some()
        || key.credential_source.is_some()
        || key.last_authorized_at.is_some()
        || matches!(key.credential_type.as_str(), "oauth2" | "device_code")
    {
        blockers.push("OAuth and authorization state must be reconnected".into());
    }
    if key.source_id.is_some()
        || key.connection_id.is_some()
        || key.source.as_deref() == Some("migration_provider_token")
        || exists(
            db,
            tx,
            TOKENS,
            doc! {"$or":[{"_id":key_id},{"connection_id":key_id}]},
        )
        .await?
    {
        blockers.push("Provider token connections must be reconnected".into());
    }
    if key.status != "active"
        || key.expires_at.is_some()
        || key.credential_encrypted.as_ref().is_none_or(Vec::is_empty)
    {
        blockers.push("An active permanent app credential is required".into());
    }
    if key.source.as_deref() != Some("user_created")
        || key.credential_type != "api_key"
        || key.secret_context_versions.keys().any(|f| f != FIELD)
    {
        blockers.push(UNKNOWN.into());
    }
    if keys.is_none_or(|keys| !keys.contextual_record_writes()) {
        blockers.push("Contextual credential encryption is required".into());
    }
    if blockers.is_empty() {
        match classify(
            db,
            tx,
            keys.ok_or_else(changed)?,
            &svc,
            &endpoint,
            &key,
            version,
        )
        .await?
        {
            Some(Classification::App(class)) => manifest.credential_class = Some(class.to_owned()),
            Some(Classification::Channel) => blockers.push(CHANNEL.into()),
            None => blockers.push(UNKNOWN.into()),
        }
    }
    // A live lease blocks publication, but must not change the classification
    // and catalog dependencies that participate in the consent revision.
    if exists(db, tx, LEASES, refreshing).await? {
        manifest.refreshing = true;
        blockers.push("A credential refresh is in progress. Retry the transfer shortly".into());
    }
    Ok(manifest)
}

enum Classification {
    App(&'static str),
    Channel,
}

fn numeric_identity(value: &str) -> Option<String> {
    if !value.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    value
        .parse::<u64>()
        .ok()
        .filter(|id| *id > 0)
        .map(|id| id.to_string())
}

fn discord_identity(segment: &str) -> Option<String> {
    if segment.len() > 27 {
        return None;
    }
    let decoded = zeroize::Zeroizing::new(STANDARD_NO_PAD.decode(segment).ok()?);
    let raw = std::str::from_utf8(&decoded).ok()?;
    numeric_identity(raw).filter(|id| id == raw)
}

// Only provider-specific app protocols on trusted system seeds supply provenance.
// A user-controlled slug, label or API-key type alone is never sufficient.
async fn classify(
    db: &Database,
    tx: &mut ClientSession,
    keys: &EncryptionKeys,
    svc: &UserService,
    endpoint: &UserEndpoint,
    key: &UserApiKey,
    version: &mut Vec<Document>,
) -> AppResult<Option<Classification>> {
    let (Some(catalog_id), Some(provider_id)) = (
        svc.catalog_service_id.as_deref(),
        key.provider_config_id.as_deref(),
    ) else {
        return Ok(None);
    };
    let Some(raw)=db.collection::<Document>(CATALOG).find_one(doc!{"_id":catalog_id,"created_by":"system",
        "is_active":true,"visibility":"public","service_type":"http","provider_config_id":provider_id})
        .session(&mut *tx).await? else {return Ok(None)};
    let catalog: DownstreamService = bson::from_document(raw.clone()).map_err(|_| changed())?;
    version.push(doc! {"catalog":raw});
    if endpoint.catalog_service_id != svc.catalog_service_id
        || endpoint.url != catalog.base_url
        || endpoint
            .openapi_spec_url
            .as_ref()
            .is_some_and(|url| Some(url) != catalog.openapi_spec_url.as_ref())
        || crate::services::retired_service_service::require_available(&catalog).is_err()
    {
        return Ok(None);
    }
    let (provider, url, method, header) = match catalog.slug.as_str() {
        "llm-openai" => (
            "openai",
            "https://api.openai.com/v1",
            "bearer",
            "Authorization",
        ),
        "api-discord-bot" => (
            "discord-bot",
            "https://discord.com/api/v10",
            "bot_bearer",
            "Authorization",
        ),
        "api-telegram-bot" => ("telegram-bot", "https://api.telegram.org", "path", "bot"),
        "api-lark-bot" => (
            "lark-bot",
            "https://open.larksuite.com",
            "token_exchange",
            "Authorization",
        ),
        "api-feishu-bot" => (
            "feishu-bot",
            "https://open.feishu.cn",
            "token_exchange",
            "Authorization",
        ),
        _ => return Ok(None),
    };
    if endpoint.url != url
        || svc.auth_method != method
        || svc.auth_key_name != header
        || !exists(
            db,
            tx,
            PROVIDERS,
            doc! {"_id":provider_id,"slug":provider,"is_active":true,"provider_type":"api_key"},
        )
        .await?
    {
        return Ok(None);
    }
    let requirements = dependency_documents(
        db,
        tx,
        REQUIREMENTS,
        doc! {"service_id":catalog_id},
        doc! {},
    )
    .await?;
    // Only provider-delegated seeds have a requirement. A requirement on a
    // direct bot route would change the credential resolved by the proxy.
    let requirement = match (method, requirements.as_slice()) {
        ("bearer", [row]) if catalog.auth_method == "none" => {
            let requirement: ServiceProviderRequirement =
                bson::from_document(row.clone()).map_err(|_| changed())?;
            if requirement.provider_config_id != provider_id {
                return Ok(None);
            }
            Some(requirement)
        }
        (_, []) if catalog.auth_method == method && method != "bearer" => None,
        _ => return Ok(None),
    };
    tag_dependencies(REQUIREMENTS, requirements, version);
    if unified_key_service::derive_effective_auth(&catalog, requirement.as_ref())
        != (method.into(), header.into())
    {
        return Ok(None);
    }
    let Some(cipher) = key.credential_encrypted.as_deref() else {
        return Ok(None);
    };
    let plaintext = CredentialRecord::key(key)
        .text(keys, FIELD, cipher)
        .await
        .map_err(|_| changed())?;
    let value = plaintext.as_str();
    if method == "bearer" {
        return Ok(value
            .strip_prefix("sk-svcacct-")
            .filter(|token| ascii_token(token))
            .map(|_| Classification::App("app_api_key")));
    }
    if method == "token_exchange" {
        let standard = crate::services::channel_adapters::lark::lark_family_token_exchange_config();
        if serde_json::to_value(&catalog.token_exchange_config).ok()
            != serde_json::to_value(standard).ok()
        {
            return Ok(None);
        }
    }
    let Some((class, mut channel)) = channel_identity(method, &endpoint.url, value) else {
        return Ok(None);
    };
    channel.insert("user_id", &svc.user_id);
    // Only a yes/no result may leave this check. The derived platform ID
    // never enters the reviewed manifest or version material.
    if exists(db, tx, BOTS, channel).await? {
        return Ok(Some(Classification::Channel));
    }
    Ok(Some(Classification::App(class)))
}

fn ascii_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn channel_identity(method: &str, url: &str, value: &str) -> Option<(&'static str, Document)> {
    let (class, mut channel) = match method {
        "path" => {
            let (prefix, token) = value.split_once(':')?;
            let id = numeric_identity(prefix).filter(|_| ascii_token(token))?;
            (
                "bot_token",
                doc! {"platform":{"$in":["telegram","telegram-new"]},"platform_bot_id":id},
            )
        }
        "bot_bearer" => {
            let mut segments = value.split('.');
            let id = discord_identity(segments.next()?)?;
            if !segments.next().is_some_and(ascii_token)
                || !segments.next().is_some_and(ascii_token)
                || segments.next().is_some()
            {
                return None;
            }
            (
                "bot_token",
                doc! {"platform":"discord","platform_bot_id":id},
            )
        }
        "token_exchange" => {
            #[derive(serde::Deserialize)]
            #[serde(deny_unknown_fields)]
            struct App<'a> {
                app_id: &'a str,
                app_secret: &'a str,
            }
            let app = serde_json::from_str::<App<'_>>(value).ok()?;
            if !ascii_token(app.app_id) || app.app_secret.trim().is_empty() {
                return None;
            }
            let platform = if url == "https://open.larksuite.com" {
                "lark"
            } else {
                "feishu"
            };
            (
                "app_id_secret",
                doc! {"platform":platform,"$or":[{"app_id":app.app_id},{"platform_bot_id":app.app_id}]},
            )
        }
        _ => return None,
    };

    channel.insert("is_active", true);
    Some((class, channel))
}

async fn reserves_slug(
    db: &Database,
    tx: &mut ClientSession,
    destination: &str,
    slug: &str,
) -> AppResult<bool> {
    // As in unified_key_service::retained_services_for_keys, a legacy deletion
    // has no marker and no surviving endpoint. Disabled connections retain one.
    let rows = dependency_documents(
        db,
        tx,
        SERVICES,
        doc! {"user_id":destination,"slug":slug,"deleted_at":null},
        doc! {"is_active":1,"endpoint_id":1},
    )
    .await?;
    if rows
        .iter()
        .any(|row| row.get_bool("is_active") != Ok(false))
    {
        return Ok(true);
    }
    let endpoints: Vec<_> = rows
        .iter()
        .filter_map(|row| row.get_str("endpoint_id").ok())
        .collect();
    if endpoints.is_empty() {
        return Ok(false);
    }
    exists(
        db,
        tx,
        ENDPOINTS,
        doc! {"_id":{"$in":endpoints},"user_id":destination},
    )
    .await
}

pub(super) async fn stage(
    db: &Database,
    tx: &mut Transaction,
    keys: Option<&EncryptionKeys>,
    preview: &TransferPreview,
    leased: Option<&str>,
    now: bson::DateTime,
) -> AppResult<String> {
    fence_membership(db, tx, preview).await?;
    if preview
        .connection
        .as_ref()
        .and_then(|m| m.credential_class.as_deref())
        != Some("app_api_key")
    {
        crate::services::channel_signing_migration::registration_fence(db, tx).await?;
    }
    let keys = keys
        .filter(|k| k.contextual_record_writes())
        .ok_or_else(changed)?;
    let owner = &preview.previous_owner_user_id;
    let destination = &preview.new_owner_user_id;
    // This runs only after the recipient's claim. A sender-controlled slug
    // must never query the recipient's inventory during preview or proposal.
    let slug = &preview.name;
    if reserves_slug(db, tx, destination, slug).await?
        || exists(db, tx, POOLS, doc! {"user_id":destination,"slug":slug}).await?
        || (preview.destination_type == "person"
            && inherited_slug(db, tx, destination, slug).await?)
    {
        return Err(AppError::Conflict(CONFLICT.into()));
    }
    let mut svc = db
        .collection::<UserService>(SERVICES)
        .find_one(doc! {"_id":&preview.resource_id,"user_id":owner,"is_active":true})
        .session(&mut **tx)
        .await?
        .ok_or_else(changed)?;
    let key_id = leased
        .filter(|id| Some(*id) == svc.api_key_id.as_deref())
        .ok_or_else(changed)?;
    let key_filter = doc! {"_id":key_id,"user_id":owner};
    let endpoint_filter = doc! {"_id":&svc.endpoint_id,"user_id":owner};
    let mut key = db
        .collection::<UserApiKey>(KEYS)
        .find_one(key_filter.clone())
        .session(&mut **tx)
        .await?
        .ok_or_else(changed)?;
    let mut endpoint = db
        .collection::<UserEndpoint>(ENDPOINTS)
        .find_one(endpoint_filter.clone())
        .session(&mut **tx)
        .await?
        .ok_or_else(changed)?;
    let plain = CredentialRecord::key(&key)
        .decrypt(
            keys,
            FIELD,
            key.credential_encrypted.as_deref().ok_or_else(changed)?,
        )
        .await
        .map_err(|_| changed())?;
    // Only after the recipient claims the invitation can a cross-owner
    // registration influence the result. Never disclose which owner or bot.
    if svc.auth_method != "bearer" {
        let (_, filter) = channel_identity(
            &svc.auth_method,
            &endpoint.url,
            std::str::from_utf8(&plain).map_err(|_| changed())?,
        )
        .ok_or_else(changed)?;
        if exists(db, tx, BOTS, filter).await? {
            return Err(changed());
        }
    }
    let timestamp = now.to_chrono();
    key.id = Uuid::new_v4().to_string();
    key.user_id = destination.clone();
    key.credential_encrypted = Some(
        credential_record_service::encrypt(keys, KEYS, &key.id, destination, FIELD, &plain).await?,
    );
    credential_record_service::mark_version(&mut key.secret_context_versions, keys, FIELD);
    key.last_used_at = None;
    key.error_message = None;
    key.created_at = timestamp;
    key.updated_at = timestamp;
    endpoint.id = Uuid::new_v4().to_string();
    endpoint.user_id = destination.clone();
    endpoint.created_at = timestamp;
    endpoint.updated_at = timestamp;
    svc.id = Uuid::new_v4().to_string();
    svc.user_id = destination.clone();
    svc.endpoint_id = endpoint.id.clone();
    svc.api_key_id = Some(key.id.clone());
    svc.credential_verification = None;
    svc.created_by = None;
    svc.last_change = None;
    svc.created_at = timestamp;
    svc.updated_at = timestamp;
    svc.state_version = 1;
    let services = collection::<UserService>(db, SERVICES);
    let endpoints = collection::<UserEndpoint>(db, ENDPOINTS);
    let credentials = collection::<UserApiKey>(db, KEYS);
    context::scope(context::system("connection_transfer"), async {
        let tombstone = services
            .update_one(
                doc! {"_id": &preview.resource_id, "user_id": owner, "is_active": true},
                doc! {
                    "$set": {"is_active": false, "deleted_at": now, "updated_at": now},
                    "$inc": {"state_version": 1_i64},
                    "$unset": {"credential_verification": ""}
                },
            )
            .session(&mut *tx)
            .await?;
        if tombstone.matched_count != 1
            || credentials
                .delete_one(key_filter)
                .session(&mut *tx)
                .await?
                .deleted_count
                != 1
            || endpoints
                .delete_one(endpoint_filter)
                .session(&mut *tx)
                .await?
                .deleted_count
                != 1
        {
            return Err(changed());
        }
        Ok::<_, AppError>(())
    })
    .await?;
    endpoints.insert_one(&endpoint).session(&mut *tx).await?;
    credentials.insert_one(&key).session(&mut *tx).await?;
    if credentials
        .update_one(
            doc! {"_id":&key.id,"user_id":destination},
            vec![doc! {"$set":{"credential_epoch":default_credential_epoch()}}],
        )
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(changed());
    }
    services.insert_one(&svc).session(tx).await.map_err(|err| {
        if matches!(err.kind.as_ref(), mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(write)) if write.code == 11000) {
            AppError::Conflict(CONFLICT.into())
        } else {
            AppError::from(err)
        }
    })?;
    Ok(svc.id)
}

pub(super) async fn audit(
    db: &Database,
    tx: &mut ClientSession,
    receipt: &OwnershipTransfer,
    destination_id: &str,
    proposer: &AuditActor,
    accepting: &AuditActor,
) -> AppResult<()> {
    let chain = audit_service::audit_chain_hmac_key()
        .ok_or_else(|| AppError::Internal("Audit chain unavailable".into()))?;
    let pending = db
        .collection::<Document>(crate::models::ownership_transfer::PENDING_COLLECTION_NAME)
        .find_one(doc! {"_id":&receipt.id,"actor_user_id":&proposer.user_id})
        .projection(doc! {"actor_session_id":1})
        .session(&mut *tx)
        .await?
        .ok_or_else(changed)?;
    let session = pending.get_str("actor_session_id").map_err(|_| changed())?;
    let mut data = serde_json::json!({
        "transfer_id":receipt.id,"resource_kind":"connection","resource_id":receipt.resource_id,
        "destination_resource_id":destination_id,"previous_owner_user_id":receipt.previous_owner_user_id,
        "new_owner_user_id":receipt.new_owner_user_id,"accepted_by":receipt.accepted_by
    });
    let mut sent = data.clone();
    sent["role"] = "proposer".into();
    sent["session_fingerprint"] = audit_service::keyed_fingerprint(
        Some(chain),
        b"connection-transfer-session",
        session.as_bytes(),
    )
    .ok_or_else(changed)?
    .into();
    audit_service::log_actor_event_in_session(
        db,
        tx,
        chain,
        proposer,
        "admin_ownership_transferred",
        sent,
    )
    .await?;
    use audit_service::required::{TextField, text};
    let accepting = AuditActor {
        user_id: accepting.user_id.clone(),
        ip_address: accepting
            .ip_address
            .as_deref()
            .map(|ip| text(TextField::ForwardedIp, ip)),
        user_agent: accepting
            .user_agent
            .as_deref()
            .map(|ua| text(TextField::UserAgent, ua)),
        api_key_id: None,
        api_key_name: None,
    };
    data["role"] = "recipient".into();
    audit_service::log_actor_event_in_session(
        db,
        tx,
        chain,
        &accepting,
        "admin_ownership_transferred",
        data,
    )
    .await
}

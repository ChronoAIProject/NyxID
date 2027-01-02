use bson::{Document, doc};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{ClientSession, Database};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use uuid::Uuid;

pub(crate) mod automation;
pub(crate) mod connection;
pub(crate) mod handover;
pub(crate) mod reconnect;
pub(crate) mod takeover;

use super::api_key_mutation_service::{map_transaction_error, transaction_result};
use super::ownership_transfer_access as access;
use crate::errors::{AppError, AppResult};
use crate::models::{
    agent_service_binding::COLLECTION_NAME as AGENT_BINDINGS,
    channel_bot::{COLLECTION_NAME as BOTS, ChannelBot},
    channel_conversation::COLLECTION_NAME as CONVERSATIONS,
    downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService},
    oauth_state::COLLECTION_NAME as OAUTH_STATES,
    ownership_transfer::{COLLECTION_NAME as TRANSFERS, OwnershipTransfer},
    platform_settings::{COLLECTION_NAME as SETTINGS, PLATFORM_SETTINGS_ID},
    provider_config::COLLECTION_NAME as PROVIDERS,
    user::{COLLECTION_NAME as USERS, User, UserType},
    user_api_key::{COLLECTION_NAME as USER_API_KEYS, UserApiKey},
    user_provider_token::COLLECTION_NAME as USER_PROVIDER_TOKENS,
    user_service::COLLECTION_NAME as USER_SERVICES,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Automation,
    Connection,
    Service,
    ChannelBot,
    Specialist,
}

impl ResourceKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Automation => "automation",
            Self::Connection => "connection",
            Self::Service => "service",
            Self::ChannelBot => "channel_bot",
            Self::Specialist => "specialist",
        }
    }

    pub fn collection(self) -> &'static str {
        match self {
            Self::Automation => crate::models::trigger::COLLECTION_NAME,
            Self::Connection => USER_SERVICES,
            Self::Service => SERVICES,
            Self::ChannelBot => BOTS,
            Self::Specialist => crate::models::assistant_agent::COLLECTION_NAME,
        }
    }

    pub(super) fn live_filter(self, id: &str) -> Document {
        match self {
            Self::Automation => doc! {"_id":id},
            Self::Specialist => doc! {"_id":id,"kind":"specialist","destroyed_at":null},
            _ => doc! {"_id":id,"is_active":true},
        }
    }
}

pub fn catalog_owner(service: &DownstreamService) -> &str {
    service
        .owner_user_id
        .as_deref()
        .unwrap_or(&service.created_by)
}

pub fn catalog_owner_filter(owner: &str) -> Document {
    doc! { "$or": [
        { "owner_user_id": owner },
        { "owner_user_id": null, "created_by": owner },
    ] }
}

pub async fn require_current_bot(db: &Database, bot: &ChannelBot) -> AppResult<()> {
    if db
        .collection::<Document>(BOTS)
        .find_one(doc! {
            "_id": &bot.id, "user_id": &bot.user_id, "is_active": true,
            "$expr": { "$eq": [ { "$ifNull": ["$ownership_version", 0_i64] }, bot.ownership_version ] },
        })
        .await?
        .is_none()
    {
        return Err(AppError::Conflict(
            "Channel bot changed; retry with its current owner and routes".into(),
        ));
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct TransferPreview {
    pub(crate) automation: Option<automation::Manifest>,
    pub connection: Option<connection::Manifest>,
    pub specialist: Option<specialist::Manifest>,
    pub kind: ResourceKind,
    pub tool_transfer: bool,
    pub resource_id: String,
    pub name: String,
    pub previous_owner_user_id: String,
    pub previous_owner_name: String,
    pub new_owner_user_id: String,
    pub destination_name: String,
    pub destination_type: &'static str,
    pub version: String,
    pub routes_to_retire: u64,
    pub updated_at: chrono::DateTime<Utc>,
    pub blockers: Vec<String>,
    pub moves_oauth_credential: bool,
    pub(crate) oauth_credential_id: Option<String>,
    pub(crate) oauth_connection_id: Option<String>,
    pub(crate) oauth_credential_updated_at: Option<chrono::DateTime<Utc>>,
}

async fn dependency_documents(
    db: &Database,
    session: &mut ClientSession,
    collection: &str,
    filter: Document,
    projection: Document,
) -> AppResult<Vec<Document>> {
    let mut cursor = db
        .collection::<Document>(collection)
        .find(filter)
        .projection(projection)
        .sort(doc! { "_id": 1 })
        .session(&mut *session)
        .await?;
    let mut documents = Vec::new();
    while cursor.advance(&mut *session).await? {
        documents.push(cursor.deserialize_current()?);
    }
    Ok(documents)
}

fn tag_dependencies(kind: &str, documents: Vec<Document>, version_material: &mut Vec<Document>) {
    for document in documents {
        version_material.push(doc! { "kind": kind, "value": document });
    }
}

async fn inspect_x_credential(
    db: &Database,
    session: &mut ClientSession,
    bot: &ChannelBot,
    blockers: &mut Vec<String>,
    version_material: &mut Vec<Document>,
    owned_refresh_lease: Option<&crate::services::coordination_service::LeaseToken>,
) -> AppResult<(
    Option<String>,
    Option<String>,
    Option<chrono::DateTime<Utc>>,
    bool,
)> {
    if bot.credential_source != "connection" {
        blockers
            .push("X ownership transfer requires its dedicated OAuth connection credential".into());
        return Ok((None, None, None, false));
    }
    let Some(key_id) = bot.connection_id.as_deref() else {
        blockers.push("The X bot is missing its OAuth connection credential".into());
        return Ok((None, None, None, false));
    };
    let Some(raw_key) = db
        .collection::<Document>(USER_API_KEYS)
        .find_one(doc! { "_id": key_id })
        .session(&mut *session)
        .await?
    else {
        blockers.push("The X bot's OAuth connection credential no longer exists".into());
        return Ok((Some(key_id.into()), None, None, false));
    };
    let key: UserApiKey = bson::from_document(raw_key).map_err(|error| {
        AppError::Internal(format!("Invalid X OAuth credential record: {error}"))
    })?;
    // Bind the account and its authority. Token rotation and lease timing are
    // checked against live state under the refresh lease, outside consent.
    let scopes = super::scope_catalog::granted_scopes(
        "twitter",
        key.token_scopes.as_deref().unwrap_or_default(),
    );
    version_material.push(doc! {
        "kind":"oauth_credential", "id":&key.id, "owner":&key.user_id,
        "source":&key.source, "source_id":&key.source_id, "type":&key.credential_type,
        "credential_source":&key.credential_source, "provider":&key.provider_config_id,
        "scopes":scopes.iter().copied().collect::<Vec<_>>(), "status":&key.status,
        "connection":&key.connection_id,
    });
    let mut candidate = true;
    if key.user_id != bot.user_id {
        blockers.push("The X OAuth credential belongs to a different owner".into());
        candidate = false;
    }
    if key.source.as_deref() != Some("channel_onboarding") {
        blockers.push(
            "Only the dedicated credential created by X channel onboarding can move with the bot"
                .into(),
        );
        candidate = false;
    }
    if key.credential_type != "oauth2"
        || key.credential_source.as_deref() != Some("platform")
        || key.user_oauth_client_id_encrypted.is_some()
        || key.user_oauth_client_secret_encrypted.is_some()
    {
        blockers.push("The X connection is not a NyxID-managed OAuth credential".into());
        candidate = false;
    }
    if key.status != "active"
        || key
            .access_token_encrypted
            .as_deref()
            .is_none_or(<[u8]>::is_empty)
        || key
            .refresh_token_encrypted
            .as_deref()
            .is_none_or(<[u8]>::is_empty)
    {
        blockers.push("The X OAuth credential is not active with live refresh access".into());
        candidate = false;
    }
    let required_scopes = if crate::services::channel_adapters::x::public_events_enabled(bot) {
        crate::services::channel_adapters::x::PUBLIC_SCOPES
    } else {
        crate::services::channel_adapters::x::REQUIRED_SCOPES
    };
    if required_scopes.iter().any(|required| {
        !scopes.contains(super::scope_catalog::canonical_scope("twitter", required))
    }) {
        blockers.push("The X OAuth credential is missing required channel permissions".into());
        candidate = false;
    }
    let Some(connection_id) = key.connection_id.as_deref() else {
        blockers.push("The X OAuth credential has no callback connection handle".into());
        return Ok((Some(key.id), None, Some(key.updated_at), false));
    };
    if key.source_id.as_deref() != Some(connection_id) {
        blockers.push("The X OAuth credential has inconsistent onboarding provenance".into());
        candidate = false;
    }
    if key.oauth_attempt_nonce.is_some() {
        blockers.push("An X OAuth authorization attempt is still in progress".into());
    }

    let refresh_lease_name =
        crate::services::user_token_service::user_api_key_refresh_lease_name(&key.id);
    let refresh_lease = db
        .collection::<Document>(crate::models::coordination::LEASE_COLLECTION_NAME)
        .find_one(doc! {
            "_id": &refresh_lease_name,
            "expires_at": { "$gt": bson::DateTime::now() },
        })
        .projection(doc! { "_id": 1, "lease_id": 1, "expires_at": 1 })
        .session(&mut *session)
        .await?;
    if let Some(refresh_lease) = refresh_lease
        && owned_refresh_lease.is_none_or(|owned| {
            refresh_lease.get_str("lease_id").ok() != Some(owned.lease_id.as_str())
        })
    {
        blockers.push(
            "The X OAuth credential is currently refreshing. Retry the transfer shortly".into(),
        );
    }

    let provider = match key.provider_config_id.as_deref() {
        Some(provider_id) => {
            db.collection::<Document>(PROVIDERS)
                .find_one(doc! { "_id": provider_id })
                .projection(doc! {"slug":1, "is_active":1})
                .session(&mut *session)
                .await?
        }
        None => None,
    };
    if let Some(provider) = provider {
        let supported = provider.get_str("slug").ok() == Some("twitter")
            && provider.get_bool("is_active").unwrap_or(false);
        version_material.push(doc! { "kind": "oauth_provider", "value": provider });
        if !supported {
            blockers
                .push("The X OAuth credential is not bound to the active Twitter provider".into());
            candidate = false;
        }
    } else {
        blockers.push("The X OAuth provider is missing or inactive".into());
        candidate = false;
    }

    let services = dependency_documents(
        db,
        session,
        USER_SERVICES,
        doc! { "api_key_id": &key.id },
        doc! { "_id": 1, "user_id": 1, "api_key_id": 1, "is_active": 1 },
    )
    .await?;
    if !services.is_empty() {
        blockers.push("The X OAuth credential is also used by an AI service".into());
    }
    tag_dependencies("user_service", services, version_material);

    let bindings = dependency_documents(
        db,
        session,
        AGENT_BINDINGS,
        doc! { "user_api_key_id": &key.id },
        doc! { "_id": 1, "user_id": 1, "api_key_id": 1, "user_service_id": 1, "user_api_key_id": 1 },
    )
    .await?;
    if !bindings.is_empty() {
        blockers.push("The X OAuth credential is also used by an agent service binding".into());
    }
    tag_dependencies("agent_service_binding", bindings, version_material);

    let other_bots = dependency_documents(
        db,
        session,
        BOTS,
        doc! { "_id": { "$ne": &bot.id }, "connection_id": &key.id },
        doc! { "_id": 1, "user_id": 1, "platform": 1, "is_active": 1, "connection_id": 1 },
    )
    .await?;
    if !other_bots.is_empty() {
        blockers.push("The X OAuth credential is shared by another channel bot".into());
    }
    tag_dependencies("channel_bot", other_bots, version_material);

    let handles = key
        .source_id
        .iter()
        .chain(key.connection_id.iter())
        .cloned()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let provider_tokens = dependency_documents(
        db,
        session,
        USER_PROVIDER_TOKENS,
        doc! { "connection_id": { "$in": &handles } },
        doc! { "_id": 1, "user_id": 1, "provider_config_id": 1, "connection_id": 1, "status": 1 },
    )
    .await?;
    if !provider_tokens.is_empty() {
        blockers.push("The X OAuth handle is shared by a legacy provider connection".into());
    }
    tag_dependencies("user_provider_token", provider_tokens, version_material);

    let oauth_states = dependency_documents(
        db,
        session,
        OAUTH_STATES,
        doc! {
            "connection_id": { "$in": &handles },
            "expires_at": { "$gt": bson::DateTime::now() },
        },
        doc! { "_id": 1, "user_id": 1, "target_user_id": 1, "provider_config_id": 1, "connection_id": 1, "consumed": 1 },
    )
    .await?;
    if !oauth_states.is_empty() {
        blockers.push("An X OAuth callback or device authorization is still in progress".into());
    }
    tag_dependencies("oauth_state", oauth_states, version_material);

    Ok((
        Some(key.id),
        Some(connection_id.to_string()),
        Some(key.updated_at),
        candidate,
    ))
}

pub async fn require_platform_admin(db: &Database, actor: &str) -> AppResult<User> {
    let user = db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": actor, "is_active": true })
        .await?
        .ok_or_else(|| AppError::Forbidden("Active NyxID admin access required".into()))?;
    if user.user_type != UserType::Person
        || !super::role_service::resolve_platform_role(db, &user)
            .await?
            .is_admin()
    {
        return Err(AppError::Forbidden("NyxID admin access required".into()));
    }
    Ok(user)
}

fn valid_id(value: &str) -> AppResult<()> {
    Uuid::parse_str(value)
        .map(|_| ())
        .map_err(|_| AppError::ValidationError("IDs must be UUIDs".into()))
}

pub(crate) mod specialist;
#[allow(clippy::too_many_arguments)]
async fn inspect(
    db: &Database,
    session: &mut ClientSession,
    keys: Option<&crate::crypto::aes::EncryptionKeys>,
    kind: ResourceKind,
    resource_id: &str,
    destination: &str,
    capacity: Option<u32>,
    options: &specialist::Options,
    leases: &[crate::services::coordination_service::LeaseToken],
) -> AppResult<TransferPreview> {
    valid_id(resource_id)?;
    valid_id(destination)?;
    let destination_user = db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": destination, "is_active": true })
        .session(&mut *session)
        .await?
        .ok_or_else(|| {
            AppError::ValidationError("Destination must be an active person or organization".into())
        })?;
    let raw = db
        .collection::<Document>(kind.collection())
        .find_one(kind.live_filter(resource_id))
        .session(&mut *session)
        .await?
        .ok_or_else(|| AppError::NotFound("Active resource not found".into()))?;
    let mut blockers = Vec::new();
    let mut routes_to_retire = 0;
    let mut version_material = Vec::new();
    let mut oauth_credential_id = None;
    let mut oauth_connection_id = None;
    let mut oauth_credential_updated_at = None;
    let mut moves_oauth_credential = false;
    let mut automation = None;
    let mut specialist = None;
    let mut connection = None;
    let (owner, name) = match kind {
        ResourceKind::Automation => {
            let trigger = automation::source(&raw)?;
            automation = automation::review(
                db,
                session,
                &trigger,
                &destination_user,
                capacity.is_none(),
                &mut blockers,
                &mut version_material,
            )
            .await?;
            (trigger.user_id, trigger.label)
        }
        ResourceKind::Connection => {
            let manifest = Box::pin(connection::inspect(
                db,
                session,
                keys,
                &raw,
                &destination_user,
                leases,
                &mut blockers,
                &mut version_material,
            ))
            .await?;
            let name = manifest.slug.clone();
            connection = Some(manifest);
            (
                raw.get_str("user_id")
                    .map_err(|_| connection::changed())?
                    .to_owned(),
                name,
            )
        }
        ResourceKind::Specialist => {
            let plan = Box::pin(specialist::review(
                db,
                session,
                &raw,
                &destination_user,
                options,
                leases,
                &mut version_material,
                &mut blockers,
            ))
            .await?;
            routes_to_retire = plan.bots.iter().map(|b| b.routes_to_retire).sum();
            let identity = (plan.owner.clone(), plan.name.clone());
            specialist = Some(plan);
            identity
        }
        ResourceKind::Service => {
            let service: DownstreamService = bson::from_document(raw.clone())
                .map_err(|e| AppError::Internal(format!("Invalid resource record: {e}")))?;
            if Uuid::parse_str(&service.created_by).is_err() {
                blockers.push("Seeded platform services remain owned by NyxID".into());
            }
            if service.service_type == "ssh" {
                blockers.push("SSH catalog records belong to their connected services and cannot be transferred independently".into());
            }
            if service.oauth_client_id.is_some() || service.auth_method == "oidc" {
                blockers.push("OIDC services require a separate OAuth client handover and cannot yet be transferred".into());
            }
            if super::retired_service_service::require_available(&service).is_err() {
                blockers.push("Retired platform services cannot be transferred".into());
            }
            (catalog_owner(&service).to_owned(), service.name)
        }
        ResourceKind::ChannelBot => {
            let bot: ChannelBot = bson::from_document(raw.clone())
                .map_err(|e| AppError::Internal(format!("Invalid resource record: {e}")))?;
            if bot.platform == "x" {
                (
                    oauth_credential_id,
                    oauth_connection_id,
                    oauth_credential_updated_at,
                    moves_oauth_credential,
                ) = inspect_x_credential(
                    db,
                    session,
                    &bot,
                    &mut blockers,
                    &mut version_material,
                    leases.iter().find(|lease| {
                        bot.connection_id.as_deref().is_some_and(|id| {
                            lease.name
                                == super::user_token_service::user_api_key_refresh_lease_name(id)
                        })
                    }),
                )
                .await?;
            } else {
                if bot.connection_id.is_some() {
                    blockers.push("This bot uses an owner-bound connection whose lifecycle cannot yet be transferred".into());
                }
                if !matches!(
                    bot.platform.as_str(),
                    "telegram"
                        | "discord"
                        | "lark"
                        | "feishu"
                        | "slack"
                        | "whatsapp"
                        | "messenger"
                        | "instagram"
                ) {
                    blockers.push("This managed channel has owner-bound registration state. Reconnect it under the destination owner instead".into());
                }
            }
            if bot.poll_lease_until.is_some_and(|until| until > Utc::now()) {
                blockers.push("A channel poll is running. Retry after it completes".into());
            }
            if let Some(capacity) = capacity
                && db
                    .collection::<Document>(BOTS)
                    .count_documents(doc! { "user_id": destination, "is_active": true })
                    .session(&mut *session)
                    .await?
                    >= u64::from(capacity)
            {
                blockers.push("The destination has reached its channel bot limit".into());
            }
            let filter =
                doc! { "channel_bot_id": resource_id, "retired_by_transfer": { "$ne": true } };
            if capacity.is_none() {
                // Linked routes are retired from the acceptance snapshot.
                routes_to_retire = db
                    .collection::<Document>(CONVERSATIONS)
                    .count_documents(filter)
                    .session(&mut *session)
                    .await?;
            } else {
                let routes = dependency_documents(
                    db,
                    session,
                    CONVERSATIONS,
                    filter,
                    doc! { "_id": 1, "user_id": 1, "is_active": 1, "default_agent": 1,
                    "allow_agent_initiated": 1, "retired_by_transfer": 1 },
                )
                .await?;
                routes_to_retire = routes.len() as u64;
                tag_dependencies("route", routes, &mut version_material);
            }
            (bot.user_id, bot.label)
        }
    };
    if owner == destination {
        blockers.push("The resource already belongs to this owner".into());
    }
    let previous_owner_name = db
        .collection::<Document>(USERS)
        .find_one(doc! { "_id": &owner })
        .projection(doc! { "display_name": 1, "email": 1 })
        .session(&mut *session)
        .await?
        .and_then(|user| {
            user.get_str("display_name")
                .or_else(|_| user.get_str("email"))
                .ok()
                .map(str::to_owned)
        })
        .unwrap_or_else(|| owner.clone());
    let mut hash = Sha256::new();
    hash.update(b"nyxid-ownership-transfer-v1\0");
    let source_version;
    let versioned = if kind == ResourceKind::Automation {
        source_version = automation::source_version(&raw);
        &source_version
    } else if kind == ResourceKind::Specialist {
        source_version = specialist::source_version(&raw);
        &source_version
    } else if kind == ResourceKind::ChannelBot && capacity.is_none() {
        // Only nested specialist reviews delegate capacity to the parent.
        source_version = specialist::linked_bot_version(&raw);
        &source_version
    } else {
        &raw
    };
    hash.update(
        bson::to_vec(versioned)
            .map_err(|e| AppError::Internal(format!("Cannot version resource: {e}")))?,
    );
    hash.update(destination.as_bytes());
    if kind != ResourceKind::Specialist && !(kind == ResourceKind::ChannelBot && capacity.is_none())
    {
        hash.update(routes_to_retire.to_be_bytes());
    }
    for material in version_material {
        hash.update(
            bson::to_vec(&material)
                .map_err(|e| AppError::Internal(format!("Cannot version dependency: {e}")))?,
        );
    }
    let destination_type = if destination_user.user_type == UserType::Org {
        "org"
    } else {
        "person"
    };
    Ok(TransferPreview {
        automation,
        connection,
        specialist,
        tool_transfer: kind == ResourceKind::Service
            && raw.get_str("offering_kind").ok() == Some("tool"),
        kind,
        resource_id: resource_id.into(),
        name,
        previous_owner_user_id: owner,
        previous_owner_name,
        new_owner_user_id: destination.into(),
        destination_name: if matches!(kind, ResourceKind::Connection | ResourceKind::Automation)
            && destination_user.user_type == UserType::Person
        {
            destination.into()
        } else {
            destination_user
                .display_name
                .unwrap_or(destination_user.email)
        },
        destination_type,
        version: hex::encode(hash.finalize()),
        routes_to_retire,
        updated_at: raw
            .get_datetime("updated_at")
            .map_err(|_| AppError::Internal("Resource timestamp missing".into()))?
            .to_chrono(),
        blockers,
        moves_oauth_credential,
        oauth_credential_id,
        oauth_connection_id,
        oauth_credential_updated_at,
    })
}

#[cfg(test)]
pub async fn preview(
    db: &Database,
    actor: &str,
    kind: ResourceKind,
    resource_id: &str,
    destination: &str,
    capacity: u32,
) -> AppResult<TransferPreview> {
    preview_with_agent(
        db,
        actor,
        None,
        true,
        kind,
        resource_id,
        destination,
        capacity,
    )
    .await
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub async fn preview_with_agent(
    db: &Database,
    actor: &str,
    api_key_id: Option<&str>,
    first_party_human: bool,
    kind: ResourceKind,
    resource_id: &str,
    destination: &str,
    capacity: u32,
) -> AppResult<TransferPreview> {
    preview_with_platform(
        db,
        None,
        actor,
        api_key_id,
        first_party_human,
        kind,
        resource_id,
        destination,
        capacity,
        access::OwnershipPlatformAccess::Granted,
        &specialist::Options::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn preview_with_platform(
    db: &Database,
    keys: Option<&crate::crypto::aes::EncryptionKeys>,
    actor: &str,
    api_key_id: Option<&str>,
    first_party_human: bool,
    kind: ResourceKind,
    resource_id: &str,
    destination: &str,
    capacity: u32,
    platform_access: access::OwnershipPlatformAccess,
    options: &specialist::Options,
) -> AppResult<TransferPreview> {
    if kind == ResourceKind::ChannelBot {
        super::platform_bot_authority::refuse_platform_bot(db, resource_id).await?;
    }
    let mut session = db.client().start_session().await?;
    session.start_transaction().await?;
    let owner = access::resource_owner(db, &mut session, kind, resource_id).await?;
    access::authorize_resource(
        db,
        &mut session,
        actor,
        api_key_id,
        first_party_human,
        kind,
        resource_id,
        &owner,
        false,
        platform_access,
    )
    .await?;
    let result = inspect(
        db,
        &mut session,
        keys,
        kind,
        resource_id,
        destination,
        Some(capacity),
        options,
        &[],
    )
    .await;
    session.abort_transaction().await?;
    result
}

pub(crate) mod consent;

#[derive(Clone)]
pub(crate) enum TransferDecision {
    Propose {
        audit_actor: crate::services::audit_service::AuditActor,
        session_id: Option<String>,
    },
    Accept {
        invitation_id: String,
        recipient: crate::services::audit_service::AuditActor,
        recipient_session: Option<String>,
        enforce_admin_mfa: bool,
    },
    #[cfg(test)]
    ExerciseCommit,
}

pub(crate) enum TransferOutcome {
    Pending(crate::models::ownership_transfer::PendingTransfer),
    Completed(OwnershipTransfer),
}

pub struct TransferCommand<'a> {
    pub actor: &'a str,
    pub api_key_id: Option<&'a str>,
    pub first_party_human: bool,
    pub kind: ResourceKind,
    pub resource_id: &'a str,
    pub destination: &'a str,
    pub request_id: &'a str,
    pub expected_version: &'a str,
    pub capacity: u32,
}

#[cfg(test)]
pub async fn transfer_with_keys(
    db: &Database,
    keys: Option<&crate::crypto::aes::EncryptionKeys>,
    command: TransferCommand<'_>,
) -> AppResult<OwnershipTransfer> {
    match transfer_with_platform(
        db,
        keys,
        command,
        access::OwnershipPlatformAccess::Granted,
        TransferDecision::ExerciseCommit,
        specialist::Options::default(),
    )
    .await?
    {
        TransferOutcome::Completed(receipt) => Ok(receipt),
        TransferOutcome::Pending(_) => unreachable!(),
    }
}

pub(crate) async fn transfer_with_platform(
    db: &Database,
    keys: Option<&crate::crypto::aes::EncryptionKeys>,
    command: TransferCommand<'_>,
    platform_access: access::OwnershipPlatformAccess,
    decision: TransferDecision,
    options: specialist::Options,
) -> AppResult<TransferOutcome> {
    let TransferCommand {
        actor,
        api_key_id,
        first_party_human,
        kind,
        resource_id,
        destination,
        request_id,
        expected_version,
        capacity,
    } = command;
    if kind == ResourceKind::ChannelBot {
        super::platform_bot_authority::refuse_platform_bot(db, resource_id).await?;
    }
    valid_id(request_id)?;
    if Uuid::parse_str(request_id).is_ok_and(|id| id.get_version_num() != 4) {
        return Err(AppError::ValidationError(
            "Transfer request ID must be a UUID v4".into(),
        ));
    }
    valid_id(resource_id)?;
    valid_id(destination)?;
    if expected_version.len() != 64 || !expected_version.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(AppError::ValidationError(
            "A valid transfer preview is required".into(),
        ));
    }
    let db = db.clone();
    let actor = actor.to_owned();
    let api_key_id = api_key_id.map(str::to_owned);
    let resource_id = resource_id.to_owned();
    let destination = destination.to_owned();
    let request_id = request_id.to_owned();
    let expected_version = expected_version.to_owned();
    let accepting_person = match &decision {
        TransferDecision::Accept { recipient, .. } => Some(recipient.user_id.clone()),
        _ => None,
    };
    let accept_digest = options.accept_digest(kind, &decision)?;
    let memory = (kind == ResourceKind::Specialist).then_some(options.include_memory());
    let receipt_matches = {
        let accepting_person = accepting_person.clone();
        let actor = actor.clone();
        let api_key_id = api_key_id.clone();
        let resource_id = resource_id.clone();
        let destination = destination.clone();
        let expected_version = expected_version.clone();
        let digest = accept_digest.clone();
        move |receipt: &OwnershipTransfer| {
            receipt.include_memory == memory
                && digest
                    .as_ref()
                    .is_none_or(|d| receipt.mapping_digest.as_ref() == Some(d))
                && receipt.actor_user_id == actor
                && accepting_person
                    .as_ref()
                    .is_none_or(|person| receipt.accepted_by.as_ref() == Some(person))
                && receipt.actor_api_key_id == api_key_id
                && receipt.resource_kind == kind.name()
                && receipt.resource_id == resource_id
                && receipt.new_owner_user_id == destination
                && receipt.preview_version == expected_version
        }
    };
    if let Some(receipt) = db
        .collection::<OwnershipTransfer>(TRANSFERS)
        .find_one(doc! { "_id": &request_id })
        .await?
    {
        return if receipt_matches(&receipt) {
            let mut session = db.client().start_session().await?;
            session.start_transaction().await?;
            access::authorize_replay(
                &db,
                &mut session,
                &receipt,
                accepting_person.as_deref(),
                first_party_human,
                platform_access,
            )
            .await?;
            session.commit_transaction().await?;
            Ok(TransferOutcome::Completed(receipt))
        } else {
            Err(consent::receipt_conflict(
                &receipt,
                accepting_person.as_deref(),
            ))
        };
    }

    access::require_resource_access_with_platform(
        &db,
        &actor,
        api_key_id.as_deref(),
        first_party_human,
        kind,
        &resource_id,
        platform_access,
    )
    .await?;
    // Authenticate captured material after ACL admission and before the retrying
    // transaction. The exact raw source predicate fences ownership, ciphertext,
    // markers, headers and formerly absent fields together at commit.
    let committing = !matches!(decision, TransferDecision::Propose { .. });
    let credential_rebind = if committing && kind == ResourceKind::Service {
        let source = db
            .collection::<Document>(SERVICES)
            .find_one(doc! {"_id":&resource_id,"is_active":true})
            .await?
            .ok_or_else(|| AppError::Conflict("Transfer source changed".into()))?;
        let service: DownstreamService = bson::from_document(source.clone())
            .map_err(|_| AppError::Internal("Invalid catalog transfer storage".into()))?;
        let owner = super::catalog_credential_record_service::owner(&service)?;
        let rebound = super::default_header_service::rebind(
            keys,
            SERVICES,
            &resource_id,
            owner,
            &destination,
            service.default_request_headers.as_deref(),
        )
        .await?;
        let mut set = Document::new();
        if service.default_request_headers.is_some() {
            set.insert(
                "default_request_headers",
                bson::to_bson(&rebound)
                    .map_err(|_| AppError::Internal("Header transfer encoding failed".into()))?,
            );
        }
        if !service.credential_encrypted.is_empty() {
            let keys = keys.ok_or_else(|| {
                AppError::Conflict("Credential encryption is required for this transfer".into())
            })?;
            let plaintext = super::catalog_credential_record_service::bytes(keys, &service).await?;
            // Historical encrypted-empty placeholders carry no live credential.
            let encrypted = if plaintext.is_empty() {
                Vec::new()
            } else {
                super::catalog_credential_record_service::encrypt(
                    keys,
                    &service.id,
                    &destination,
                    &plaintext,
                )
                .await?
            };
            set.insert(
                "secret_context_versions",
                super::catalog_credential_record_service::version_update(
                    keys,
                    !encrypted.is_empty(),
                )?,
            );
            set.insert(
                "credential_encrypted",
                bson::Binary {
                    subtype: bson::spec::BinarySubtype::Generic,
                    bytes: encrypted,
                },
            );
        } else if !service.secret_context_versions.is_empty() {
            return Err(AppError::Internal(
                "Invalid catalog transfer storage".into(),
            ));
        }
        // SSH CA authority is platform/service-bound and does not change owner.
        Some((source, set))
    } else {
        None
    };
    #[cfg(test)]
    if kind == ResourceKind::ChannelBot {
        super::durable_wake_tests::after("channel_transfer_after_secret_snapshot").await;
    }

    let prepared = if kind == ResourceKind::Specialist && committing {
        Some(std::sync::Arc::new(
            Box::pin(specialist::prepare_acceptance(
                &db,
                &options,
                &decision,
                &request_id,
                capacity,
                &expected_version,
            ))
            .await?,
        ))
    } else {
        None
    };
    let refresh_key_id = if committing && kind == ResourceKind::Connection {
        connection::refresh_key(&db, &resource_id, &actor).await?
    } else {
        None
    };
    let leases = if let Some(key_id) = refresh_key_id.as_deref() {
        let name = super::user_token_service::user_api_key_refresh_lease_name(key_id);
        vec![
            super::coordination_service::cluster_lease_runtime()
                .acquire(&db, &name)
                .await?
                .ok_or_else(|| {
                    AppError::Conflict(
                        "The credential is refreshing. Retry the transfer shortly".into(),
                    )
                })?,
        ]
    } else if committing {
        specialist::acquire_leases(&db, kind, &resource_id, &actor).await?
    } else {
        Vec::new()
    };
    let transaction_db = db.clone();
    let operation = async {
        if let Some(plan) = prepared.as_deref() {
            Box::pin(specialist::cancel_after_leasing(
                &db,
                &options,
                &decision,
                &request_id,
                &destination,
                &expected_version,
                plan,
                &leases,
            ))
            .await?;
        }
        let db = db.clone();
        let request_id = request_id.clone();
        let receipt_matches = receipt_matches.clone();
        let accepting_person = accepting_person.clone();
        let leases = leases.clone();
        crate::services::service_history::transaction::run_send(
            &transaction_db,
            &keys,
            move |transaction, keys| {
                let keys = *keys;
                let decision = decision.clone();
                let db = db.clone();
                let request_id = request_id.clone();
                let receipt_matches = receipt_matches.clone();
                let accepting_person = accepting_person.clone();
                let refresh_key_id=refresh_key_id.clone();
                let leases = leases.clone();
                let options = options.clone();
                let prepared = prepared.clone();
                let accept_digest = accept_digest.clone();
                let actor = actor.clone();
                let api_key_id = api_key_id.clone();
                let resource_id = resource_id.clone();
                let destination = destination.clone();
                let expected_version = expected_version.clone();

                let credential_rebind = credential_rebind.clone();

                Box::pin(async move {
                    let result: AppResult<TransferOutcome> = async {
            if let Some(receipt) = db
                .collection::<OwnershipTransfer>(TRANSFERS)
                .find_one(doc! { "_id": &request_id })
                .session(&mut **transaction)
                .await?
            {
                if !receipt_matches(&receipt) {
                    return Err(consent::receipt_conflict(&receipt, accepting_person.as_deref()));
                }
                access::authorize_replay(&db, transaction, &receipt, accepting_person.as_deref(), first_party_human, platform_access).await?;
                return Ok(TransferOutcome::Completed(receipt));
            }
            let owner = access::resource_owner(&db, transaction, kind, &resource_id).await?;
            #[cfg(test)]
            consent::after_reads().await;
            let platform_authority = access::authorize_resource(&db, transaction, &actor, api_key_id.as_deref(), first_party_human, kind, &resource_id, &owner, true, platform_access).await?;
            let reviewed = inspect(
                &db,
                transaction,
                keys,
                kind,
                &resource_id,
                &destination,
                Some(capacity),
                &options,
                &leases,
            )
            .await?;
            if reviewed.version != expected_version {
                return Err(AppError::Conflict(
                    "The resource changed. Review a fresh transfer preview".into(),
                ));
            }
            if committing {
                specialist::require_leases(&reviewed, &leases)?;
            }
            if !reviewed.blockers.is_empty() {
                return Err(AppError::Conflict(reviewed.blockers.join(". ")));
            }
            let acceptance_audit = match &decision {
                TransferDecision::Propose { session_id, audit_actor } => {
                    if matches!(kind,ResourceKind::Connection | ResourceKind::Automation) {
                        connection::fence_sender(&db, transaction, &reviewed, session_id.as_deref()).await?;
                    }
                    let pending = consent::propose(&db, transaction, &reviewed, &request_id, audit_actor,
                        first_party_human, platform_authority, session_id.as_deref()).await?;
                    return Ok(TransferOutcome::Pending(pending));
                }
                TransferDecision::Accept {invitation_id, recipient, enforce_admin_mfa, recipient_session} => {
                    if kind == ResourceKind::Automation {
                        automation::fence_acceptance(&db, transaction, &reviewed, recipient, recipient_session.as_deref()).await?;
                    }
                    Some(consent::claim(&db, transaction, &request_id, invitation_id, &recipient.user_id, &destination, *enforce_admin_mfa).await?)
                }
                #[cfg(test)]
                TransferDecision::ExerciseCommit => None,
            };

            let owner = db
                .collection::<Document>(USERS)
                .update_one(
                    doc! { "_id": &destination, "is_active": true },
                    doc! { "$inc": { "ownership_transfer_revision": 1_i64 } },
                )
                .session(&mut **transaction)
                .await?;
            if owner.matched_count != 1 {
                return Err(AppError::Conflict("Destination is no longer active".into()));
            }
            let latest_timestamp = reviewed
                .oauth_credential_updated_at
                .unwrap_or(reviewed.updated_at)
                .max(reviewed.updated_at)
                .timestamp_millis()
                .saturating_add(1);
            let now = bson::DateTime::from_millis(
                bson::DateTime::now().timestamp_millis().max(latest_timestamp),
            );

            let destination_automation_id = if kind == ResourceKind::Automation {
                Some(Box::pin(automation::stage(&db,transaction,keys,&reviewed,now,None)).await?)
            } else { None };
            let (retired_routes, destination_agent_id,destination_resource) = if destination_automation_id.is_some() {
                (0,None,None)
            } else if kind == ResourceKind::Connection {
                let id=Box::pin(connection::stage(&db, transaction, keys, &reviewed, refresh_key_id.as_deref(), now)).await?;
                Box::pin(super::assistant_team_service::remove_deleted_connections(
                    &db, transaction, std::slice::from_ref(&reviewed.resource_id), None,
                )).await?;
                (0,None,Some(id))
            } else if let Some(plan) = prepared.as_deref() {
                let current = reviewed.specialist.as_ref().ok_or_else(|| AppError::Conflict("Specialist changed".into()))?;
                let id = Box::pin(specialist::stage(&db,transaction,plan,current,&options,&decision,&destination,keys,now,capacity)).await?;
                (reviewed.routes_to_retire, Some(id),None)
            } else {
                (move_asset(&db,transaction,&reviewed,keys,credential_rebind,now).await?, None,None)
            };

            let accepted_by = match &decision {
                TransferDecision::Accept { recipient, .. } => Some(recipient.user_id.clone()),
                _ => None,
            };
            let receipt = OwnershipTransfer {
                handover: None,
                destination_automation_id,
                reconfigure_webhook: reviewed.automation.as_ref().map(|a| a.webhook),
                reset_policies: reviewed.automation.as_ref().map(|a| a.reset_policies.clone()).unwrap_or_default(),
                invitation_id: match &decision {
                    TransferDecision::Accept {invitation_id,..} if matches!(kind,ResourceKind::Specialist | ResourceKind::Automation) => Some(invitation_id.clone()),
                    _ => None,
                },
                accepted_by,
                destination_agent_id,
                include_memory: memory,
                mapping_digest: accept_digest,
                tool_transfer: reviewed.tool_transfer,
                id: request_id.clone(),
                actor_user_id: actor.clone(),
                actor_api_key_id: api_key_id.clone(),
                resource_kind: kind.name().into(),
                resource_id: resource_id.clone(),
                previous_owner_user_id: reviewed.previous_owner_user_id,
                new_owner_user_id: destination.clone(),
                preview_version: expected_version.clone(),
                retired_routes,
                created_at: now.to_chrono(),
            };
            db.collection::<OwnershipTransfer>(TRANSFERS)
                .insert_one(&receipt)
                .session(&mut **transaction)
                .await?;
            if kind == ResourceKind::Automation {
                automation::audit(&db,transaction,&receipt,acceptance_audit.as_ref(),&decision).await?;
            } else if let Some(id) = destination_resource {
                let TransferDecision::Accept { recipient, .. } = &decision else { return Err(connection::changed()) };
                connection::audit(&db, transaction, &receipt, &id, acceptance_audit.as_ref().ok_or_else(connection::changed)?, recipient).await?;
            } else if let Some(plan) = prepared.as_deref() {
                let sender=acceptance_audit.as_ref().ok_or_else(||AppError::Internal("Missing transfer consent".into()))?;
                let TransferDecision::Accept {recipient,..}=&decision else {return Err(AppError::Conflict("Missing acceptance".into()))};
                specialist::audit(&db,transaction,&receipt,plan,&options,sender,recipient).await?;
            } else if let Some(actor) = acceptance_audit {
                crate::services::audit_service::log_actor_event_in_transaction(
                    &db, transaction, &actor, "admin_ownership_transferred",
                    serde_json::json!({"transfer_id":receipt.id, "resource_kind":receipt.resource_kind,
                    "resource_id":receipt.resource_id, "previous_owner_user_id":receipt.previous_owner_user_id,
                    "new_owner_user_id":receipt.new_owner_user_id, "retired_routes":receipt.retired_routes,
                    "accepted_by":receipt.accepted_by}),
                ).await?;
            }
            Ok(TransferOutcome::Completed(receipt))
        }
        .await;
                    transaction_result(result)
                })
            },
        ).await.map_err(map_transaction_error)
    };
    let mut operation = std::pin::pin!(operation);
    let result = specialist::renew(&db, &leases, operation.as_mut()).await;
    for lease in &leases {
        let _ = super::coordination_service::LeaseStore::release(&db, lease).await;
    }
    match result {
        Some(result) => result,
        None => {
            let receipt = db
                .collection::<OwnershipTransfer>(TRANSFERS)
                .find_one(doc! { "_id": &request_id })
                .await?;
            match receipt {
                Some(receipt) if receipt_matches(&receipt) => {
                    let mut session = db.client().start_session().await?;
                    session.start_transaction().await?;
                    access::authorize_replay(
                        &db,
                        &mut session,
                        &receipt,
                        accepting_person.as_deref(),
                        first_party_human,
                        platform_access,
                    )
                    .await?;
                    session.commit_transaction().await?;
                    Ok(TransferOutcome::Completed(receipt))
                }
                Some(receipt) => Err(consent::receipt_conflict(
                    &receipt,
                    accepting_person.as_deref(),
                )),
                None => Err(AppError::Internal(
                    "Ownership transfer outcome is uncertain; retry with the same request ID"
                        .into(),
                )),
            }
        }
    }
}

pub struct OwnerIdentity {
    pub name: Option<String>,
    pub email: Option<String>,
}

#[allow(clippy::too_many_arguments)]
async fn move_asset(
    db: &Database,
    transaction: &mut super::service_history::transaction::Transaction,
    reviewed: &TransferPreview,
    keys: Option<&crate::crypto::aes::EncryptionKeys>,
    credential_rebind: Option<(Document, Document)>,
    now: bson::DateTime,
) -> AppResult<u64> {
    let kind = reviewed.kind;
    let destination = &reviewed.new_owner_user_id;
    let resource_id = &reviewed.resource_id;
    let fresh_oauth_handle = Uuid::new_v4().to_string();
    if kind == ResourceKind::ChannelBot {
        super::platform_bot_authority::fence_personal_routes(
            db,
            resource_id,
            &reviewed.previous_owner_user_id,
            transaction,
        )
        .await?;
    }
    if let Some(key_id) = reviewed.oauth_credential_id.as_deref() {
        let old_connection_id = reviewed.oauth_connection_id.as_deref().ok_or_else(|| {
            AppError::Conflict(
                "The X OAuth credential changed. Review a fresh transfer preview".into(),
            )
        })?;
        let raw_key = db
            .collection::<Document>(USER_API_KEYS)
            .find_one(doc! {"_id":key_id,"user_id":&reviewed.previous_owner_user_id})
            .session(&mut **transaction)
            .await?
            .ok_or_else(|| AppError::Conflict("The X OAuth credential changed".into()))?;
        let key: UserApiKey = bson::from_document(raw_key.clone())
            .map_err(|_| AppError::Internal("Invalid X OAuth credential storage".into()))?;
        let mut key_set = if let Some(keys) = keys {
            super::credential_record_service::rebind_key_owner(keys, &key, destination).await?
        } else if key.secret_context_versions.is_empty()
            && !matches!(key.credential_type.as_str(), "oauth2" | "device_code")
        {
            Document::new()
        } else {
            return Err(AppError::Conflict(
                "Credential encryption is required for this transfer".into(),
            ));
        };
        key_set.extend(
            doc! {"user_id":destination,"connection_id":&fresh_oauth_handle,
            "source_id":&fresh_oauth_handle,"updated_at":now},
        );
        let mut key_filter =
            super::credential_record_service::exact_source_filter(USER_API_KEYS, &raw_key)?;
        key_filter.extend(
            doc! {"_id":key_id,"user_id":&reviewed.previous_owner_user_id,
            "source":"channel_onboarding","source_id":old_connection_id,
            "connection_id":old_connection_id,"status":"active"},
        );
        let key_update =
            crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
                .update_one(key_filter, doc! { "$set": key_set });
        let key_update = key_update.session(&mut *transaction).await?;
        if key_update.matched_count != 1 {
            return Err(AppError::Conflict(
                "The X OAuth credential changed. Review a fresh transfer preview".into(),
            ));
        }
    }

    let mut retired_routes = 0;
    let owner_field = match kind {
        ResourceKind::Automation | ResourceKind::Specialist | ResourceKind::Connection => {
            unreachable!("personal transfers use fresh identities")
        }
        ResourceKind::Service => "owner_user_id",
        ResourceKind::ChannelBot => {
            db.collection::<Document>(SETTINGS)
                .update_one(
                    doc! { "_id": PLATFORM_SETTINGS_ID },
                    doc! { "$inc": { "channel_bot_registration_revision": 1_i64 } },
                )
                .upsert(true)
                .session(&mut **transaction)
                .await?;
            retired_routes = db
                        .collection::<Document>(CONVERSATIONS)
                        .update_many(
                            doc! { "channel_bot_id": resource_id, "retired_by_transfer": { "$ne": true } },
                            doc! { "$set": { "is_active": false, "default_agent": false,
                                "allow_agent_initiated": false, "retired_by_transfer": true, "updated_at": now } },
                        )
                        .session(&mut **transaction)
                        .await?
                        .modified_count;
            if retired_routes != reviewed.routes_to_retire {
                return Err(AppError::Conflict(
                    "Channel routes changed. Review a fresh transfer preview".into(),
                ));
            }
            "user_id"
        }
    };
    let credential_rebind = if kind == ResourceKind::ChannelBot {
        let source = db.collection::<Document>(BOTS)
                    .find_one(doc! {"_id":resource_id, "user_id":&reviewed.previous_owner_user_id, "is_active":true})
                    .session(&mut **transaction).await?
                    .ok_or_else(|| AppError::Conflict("Transfer source changed".into()))?;
        let bot = super::channel_bot_record::decode(&source)?;
        let set = super::channel_credential_continuity::transfer(&bot, destination, keys).await?;
        Some((source, set))
    } else {
        credential_rebind
    };
    let mut set = doc! { "updated_at": now };
    set.insert(owner_field, destination);
    if let Some((_, rebound)) = &credential_rebind {
        set.extend(rebound.clone());
    }
    let mut update = doc! { "$set": set };
    let mut retire_guest_data = false;
    if kind == ResourceKind::ChannelBot {
        let mut increments = doc! {"ownership_version":1_i64};
        let moving_bot = credential_rebind
            .as_ref()
            .map(|(row, _)| row)
            .ok_or_else(|| AppError::Conflict("Transfer source changed".into()))?;
        let current = super::channel_bot_record::decode(moving_bot)?;
        retire_guest_data = moving_bot.get_bool("channel_guest_data_present") == Ok(true);
        if current.guest_access_v1_revision > 0 || retire_guest_data {
            current
                .guest_access_v1_revision
                .checked_add(1)
                .ok_or_else(|| AppError::Conflict("Bot guest access revision exhausted".into()))?;
            increments.insert("guest_access_v1_revision", 1_i64);
        }
        if retire_guest_data {
            let cutoff = current
                .ownership_version
                .checked_add(1)
                .ok_or_else(|| AppError::Conflict("Bot ownership revision exhausted".into()))?;
            update
                .get_document_mut("$set")
                .map_err(|_| AppError::Internal("Invalid channel transfer".into()))?
                .insert("channel_guest_purge_before_ownership", cutoff);
            update.insert("$unset", doc! { "guest_skill_selection": "" });
        }
        if super::channel_adapters::meta::is_meta(&current.platform) {
            increments.insert("meta_binding.generation", 1_i64);
            update.get_document_mut("$set").map_err(|_|AppError::Internal("Invalid channel transfer".into()))?.extend(doc! {
                        "meta_binding.subscription":"reconnect_required","meta_binding.grant_reconnect_required":true,
                        "meta_binding.exclusive_routing_verified":false,
                        "webhook_registered":false,"status":"failed","error":"Reauthorize this inbox for its new owner before delivery can resume"
                    });
        }
        update.insert("$inc", increments);
    }
    let mut resource_filter = doc! { "_id": resource_id, "is_active": true };
    match kind {
        ResourceKind::Automation | ResourceKind::Specialist | ResourceKind::Connection => {
            unreachable!("personal transfers use fresh identities")
        }
        ResourceKind::Service => {
            resource_filter.insert(
                "$and",
                vec![catalog_owner_filter(&reviewed.previous_owner_user_id)],
            );
        }
        ResourceKind::ChannelBot => {
            resource_filter.insert("user_id", &reviewed.previous_owner_user_id);
        }
    }
    if let Some((source, _)) = &credential_rebind {
        let mut exact = super::record_storage::exact_document_predicate(source);
        resource_filter.insert(
            "$expr",
            exact.remove("$expr").ok_or_else(|| {
                AppError::Internal("Credential transfer source is invalid".into())
            })?,
        );
    }
    let resource_update = db
        .collection::<Document>(kind.collection())
        .update_one(resource_filter, update)
        .session(&mut **transaction)
        .await?;
    if resource_update.matched_count != 1 {
        return Err(AppError::Conflict(
            "The resource owner changed. Review a fresh transfer preview".into(),
        ));
    }
    if retire_guest_data {
        super::channel_guest_access::setup::retire_for_transfer_in_session(
            db,
            transaction,
            resource_id,
        )
        .await?;
    }
    Ok(retired_routes)
}

pub async fn owner_identities(
    db: &Database,
    owner_ids: &[&str],
) -> AppResult<HashMap<String, OwnerIdentity>> {
    let users: Vec<Document> = db
        .collection::<Document>(USERS)
        .find(doc! { "_id": { "$in": owner_ids } })
        .projection(doc! { "display_name": 1, "email": 1 })
        .await?
        .try_collect()
        .await?;
    Ok(users
        .into_iter()
        .filter_map(|user| {
            let id = user.get_str("_id").ok()?;
            let name = user
                .get_str("display_name")
                .ok()
                .filter(|name| !name.trim().is_empty())
                .map(str::to_owned);
            let email = user.get_str("email").ok().map(str::to_owned);
            Some((id.to_owned(), OwnerIdentity { name, email }))
        })
        .collect())
}

pub async fn list_resources(
    db: &Database,
    kind: ResourceKind,
    owner: Option<&str>,
    search: Option<&str>,
    offset: u64,
) -> AppResult<Vec<Document>> {
    if matches!(
        kind,
        ResourceKind::Connection | ResourceKind::Specialist | ResourceKind::Automation
    ) {
        return Err(AppError::Forbidden(
            "Personal transfers have no admin inventory".into(),
        ));
    }
    let mut filter = doc! { "is_active": true };
    if let Some(owner) = owner {
        valid_id(owner)?;
        match kind {
            ResourceKind::Service => {
                filter.insert("$and", vec![catalog_owner_filter(owner)]);
            }
            ResourceKind::ChannelBot
            | ResourceKind::Connection
            | ResourceKind::Specialist
            | ResourceKind::Automation => {
                filter.insert("user_id", owner);
            }
        }
    }
    if let Some(search) = search.filter(|value| !value.is_empty()) {
        if search.len() > 200 {
            return Err(AppError::ValidationError("Search is too long".into()));
        }
        let pattern = regex::escape(search);
        filter.insert(
            "$or",
            vec![
                doc! { "name": { "$regex": &pattern, "$options": "i" } },
                doc! { "label": { "$regex": &pattern, "$options": "i" } },
                doc! { "slug": { "$regex": &pattern, "$options": "i" } },
                doc! { "_id": search },
            ],
        );
    }
    Ok(db
        .collection::<Document>(kind.collection())
        .find(filter)
        .projection(
            doc! { "_id": 1, "name": 1, "label": 1, "slug": 1, "platform": 1,
            "created_by": 1, "owner_user_id": 1, "user_id": 1 },
        )
        .sort(doc! { "_id": 1 })
        .skip(offset)
        .limit(51)
        .await?
        .try_collect()
        .await?)
}

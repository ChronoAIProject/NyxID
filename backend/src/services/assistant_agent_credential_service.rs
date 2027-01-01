//! Stable, encrypted assistant keys. No public response contains this material.
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{aes::EncryptionKeys, token::hash_token},
    errors::{AppError, AppResult},
    models::{
        api_key::{ApiKey, ApiKeyPurpose, COLLECTION_NAME as KEYS},
        assistant_agent::{AgentGrants, AgentKind, AssistantAgent, COLLECTION_NAME as AGENTS},
        assistant_agent_credential::{AssistantAgentCredential, COLLECTION_NAME as CREDENTIALS},
        assistant_conversation::{AssistantConversation, COLLECTION_NAME as CONVERSATIONS},
    },
    mw::auth::{ASSISTANT_ACCOUNT_SCOPE, AuthUser},
    services::{api_key_mutation_service as mutations, key_service},
};

/// An empty key never matches or changes ordinary text.
pub(crate) fn redact_key(text: &str, key: &str) -> String {
    if key.is_empty() {
        text.to_owned()
    } else {
        text.replace(key, "[redacted]")
    }
}

/// The authority a thread key carries. NyxBot threads always run with Full
/// access; specialist threads carry exactly their agent's grants.
#[derive(Clone, Debug)]
pub enum KeyAuthority {
    OrgWorkspace(
        AgentGrants,
        crate::models::agent_operation_scope::OperationScopes,
        String,
    ),
    OrgChannelGuest(
        AgentGrants,
        crate::models::agent_operation_scope::OperationScopes,
        String,
    ),
    ModelSetup(String),
    Orchestrator,
    /// Server-only wrapper: group restrictions are part of final authority,
    /// never a second widen-then-narrow mutation on every continuation.
    Collaboration(Box<KeyAuthority>, String),
    Shared(
        AgentGrants,
        crate::models::agent_operation_scope::OperationScopes,
        String,
    ),
    Subagent(
        AgentGrants,
        crate::models::agent_operation_scope::OperationScopes,
        String,
        crate::models::org_membership::MemberUse,
    ),
}

impl KeyAuthority {
    pub(crate) fn workspace(agent: &AssistantAgent) -> Self {
        let mut grants = agent.grants.clone();
        grants.account_read = false;
        Self::OrgWorkspace(
            grants,
            agent.operation_scopes.clone(),
            agent.user_id.clone(),
        )
    }

    /// Use the grants fenced in the admission transaction. The caller's
    /// agent snapshot may have been read before a concurrent grant edit.
    pub(crate) fn into_workspace(self, organization: &str) -> AppResult<Self> {
        match self {
            Self::Subagent(mut grants, scopes, owner, _)
            | Self::OrgWorkspace(mut grants, scopes, owner)
                if owner == organization =>
            {
                grants.account_read = false;
                Ok(Self::OrgWorkspace(grants, scopes, owner))
            }
            _ => Err(AppError::AssistantTurnRequired),
        }
    }

    pub fn is_shared(&self) -> bool {
        match self {
            Self::Shared(..) => true,
            Self::Collaboration(inner, _) => inner.is_shared(),
            _ => false,
        }
    }

    pub fn for_agent(agent: &AssistantAgent) -> Self {
        Self::for_member(agent, 0)
    }

    fn for_member(agent: &AssistantAgent, eligibility_revision: i64) -> Self {
        match agent.kind {
            AgentKind::Nyxbot => Self::Orchestrator,
            AgentKind::Specialist => Self::Subagent(
                agent.grants.clone(),
                agent.operation_scopes.clone(),
                agent.user_id.clone(),
                agent.member_use(eligibility_revision),
            ),
        }
    }

    pub(crate) fn member_use(&self) -> crate::models::org_membership::MemberUse {
        match self {
            Self::Subagent(_, _, _, revision) => *revision,
            Self::Collaboration(inner, _) => inner.member_use(),
            _ => Default::default(),
        }
    }

    /// The key fields this authority implies. Applied at every turn start so a
    /// rotated or hand-edited key converges back to its conversation's authority.
    pub fn key_fields(&self) -> bson::Document {
        match self {
            Self::Collaboration(inner, group) => {
                let mut fields = inner.key_fields();
                fields.insert("assistant_group_id", group);
                fields.insert("allow_all_nodes", false);
                fields.insert("allowed_node_ids", bson::Array::new());
                fields.insert("scopes", ASSISTANT_SCOPES);
                fields
            }
            Self::ModelSetup(owner) => doc! {
                "assistant_agent_owner_id":owner,"assistant_operation_scopes":bson::Document::new(),
                "allow_all_services":false,"allow_all_nodes":false,"allow_auto_connected_services":false,
                "allowed_service_ids":[],"allowed_platform_service_ids":[],"allowed_node_ids":[],"scopes":ASSISTANT_SCOPES,
            },
            Self::OrgWorkspace(grants, scopes, owner)
            | Self::Shared(grants, scopes, owner)
            | Self::OrgChannelGuest(grants, scopes, owner) => {
                doc! {
                    "assistant_agent_owner_id": owner,
                    "assistant_operation_scopes": bson::to_bson(scopes).expect("operation scope serialization"),
                    "allow_all_services": false, "allow_all_nodes": false,
                    "allowed_node_ids": [], "allow_auto_connected_services": false,
                    "allowed_service_ids": &grants.service_ids,
                    "allowed_platform_service_ids": &grants.platform_service_ids,
                    "scopes": ASSISTANT_SCOPES,
                }
            }
            Self::Orchestrator => doc! {
                "assistant_agent_owner_id": bson::Bson::Null,
                "assistant_operation_scopes": bson::Document::new(),
                "allow_all_services": true,
                "allow_all_nodes": true,
                "allow_auto_connected_services": true,
                "scopes": format!("{ASSISTANT_SCOPES} {ASSISTANT_ACCOUNT_SCOPE}"),
            },
            Self::Subagent(grants, scopes, owner, _) => doc! {
                "assistant_agent_owner_id": owner,
                "assistant_operation_scopes": bson::to_bson(scopes).expect("operation scope serialization"),
                "allow_all_services": false,
                "allow_all_nodes": true,
                "allow_auto_connected_services": false,
                "allowed_service_ids": &grants.service_ids,
                "allowed_platform_service_ids": &grants.platform_service_ids,
                "scopes": if grants.account_read {
                    format!("{ASSISTANT_SCOPES} {ASSISTANT_ACCOUNT_SCOPE}")
                } else {
                    ASSISTANT_SCOPES.to_owned()
                },
            },
        }
    }
}

/// Converge a live conversation key to its authority inside the caller's transaction.
pub async fn apply_authority(
    db: &Database,
    user: &str,
    key: &str,
    authority: &KeyAuthority,
    session: &mut ClientSession,
) -> AppResult<()> {
    require_ordinary_key(db, user, key, Some(&mut *session)).await?;
    let result = mutations::update_one(
        db,
        doc! {"_id": key, "user_id": user, "is_active": true,
        "$or": [{"purpose": "general"}, {"purpose": {"$exists": false}}]},
        doc! {"$set": authority.key_fields()},
        Some(session),
    )
    .await?;
    if result.matched_count != 1 {
        return Err(AppError::NotFound("Conversation key not found".into()));
    }
    Ok(())
}

/// The authority of a thread, read from its agent in the caller's
/// transaction. Rows without an agent are legacy NyxBot threads. A destroyed
/// agent's threads cannot act.
pub async fn authority_in_session(
    db: &Database,
    conversation: &AssistantConversation,
    session: &mut ClientSession,
) -> AppResult<KeyAuthority> {
    let current = Box::pin(authority_with_access(
        db,
        conversation,
        session,
        None,
        false,
    ))
    .await?;
    if current.member_use() != conversation.member_use {
        return Err(AppError::Forbidden("Specialist use access changed".into()));
    }
    Ok(current)
}

pub(crate) async fn authority_with_access(
    db: &Database,
    conversation: &AssistantConversation,
    session: &mut ClientSession,
    snapshot: Option<&std::sync::Arc<super::org_agent_service::RequestAccess>>,
    turn_admission: bool,
) -> AppResult<KeyAuthority> {
    if super::guild::requires_authority(conversation) {
        Box::pin(super::guild::worker::check_turn(db, conversation)).await?;
    }
    resolve_key_authority(db, conversation, session, snapshot, turn_admission).await
}

/// Only a synthesis, result correction or authorization continuation may resolve an idle execution
/// key. Admission consumes the checkpoint in this transaction before dispatch.
pub(super) async fn synthesis_authority(
    db: &Database,
    conversation: &AssistantConversation,
    session: &mut ClientSession,
    claim: &super::guild::worker::ClaimInput,
) -> AppResult<KeyAuthority> {
    if conversation.guild_run_id.as_deref() != claim.prior_run()
        || claim.prior_run().is_none()
        || conversation.active_turn.is_some()
        || !conversation.automation_thread
        || (claim.marker.service_results.is_some() && !claim.marker.owner_kind.is_person())
    {
        return Err(AppError::AssistantTurnRequired);
    }
    resolve_key_authority(db, conversation, session, None, true).await
}

async fn resolve_key_authority(
    db: &Database,
    conversation: &AssistantConversation,
    session: &mut ClientSession,
    snapshot: Option<&std::sync::Arc<super::org_agent_service::RequestAccess>>,
    turn_admission: bool,
) -> AppResult<KeyAuthority> {
    if !conversation.credential_api_key_id.is_empty() {
        require_ordinary_key(
            db,
            &conversation.user_id,
            &conversation.credential_api_key_id,
            Some(&mut *session),
        )
        .await?;
    }
    super::assistant_group_service::fence_member_thread(db, conversation, session).await?;
    let Some(agent_id) = conversation.agent_id.as_deref() else {
        return Ok(KeyAuthority::Orchestrator);
    };
    let agents = db.collection::<AssistantAgent>(AGENTS);
    let filter = doc! {"_id": agent_id};
    let agent = agents
        .find_one(filter.clone())
        .session(&mut *session)
        .await?
        .ok_or_else(|| AppError::NotFound("Agent not found".into()))?;
    if conversation.collaboration.is_some() {
        return Box::pin(super::collaboration_group_service::runtime::key_authority(
            db,
            conversation,
            session,
        ))
        .await;
    }
    let channel = if let Some(origin) = super::org_channel_service::origin(conversation) {
        let access = Box::pin(super::org_channel_service::validate_in_session(
            db,
            session,
            origin,
            &conversation.user_id,
            &agent.id,
            true,
        ))
        .await?;
        Some(super::org_agent_service::RequestAccess::from_channel(db, access).await?)
    } else {
        None
    };
    let snapshot = channel.as_ref().or(snapshot);
    let resolved = if snapshot.is_none() {
        super::org_agent_service::resolve_agent_access(db, &conversation.user_id, &agent).await?
    } else {
        None
    };
    let snapshot = snapshot.or(resolved.as_ref());
    if let Some(access) = snapshot.filter(|s| s.channel().is_some()) {
        access.check_conversation(conversation)?;
    }
    if let Some(shared) = snapshot.and_then(|a| a.shared()) {
        snapshot
            .expect("shared snapshot")
            .check_conversation(conversation)?;
        super::shared_agent_service::fence(db, shared, session).await?;
        super::assistant_group_service::fence_shared_group(db, conversation, session).await?;
        db.collection::<bson::Document>(CONVERSATIONS)
            .update_one(
                doc! {"_id": &conversation.id, "user_id": &conversation.user_id},
                doc! {"$set": {"shared_agent_thread": true}},
            )
            .session(&mut *session)
            .await?;
    }
    if agent.user_id != conversation.user_id && conversation.group_id.is_some() {
        let access = match snapshot {
            Some(access) if access.permits_agent(&conversation.user_id, &agent) => access.clone(),
            Some(_) => return Err(super::org_group_service::missing()),
            None => super::org_agent_service::resolve_key_access(
                db,
                &conversation.user_id,
                Some(&agent.user_id),
            )
            .await?
            .ok_or_else(super::org_group_service::missing)?,
        };
        super::org_group_service::check_thread_participation(db, conversation, &access).await?;
        let group = super::org_group_service::get(
            db,
            &conversation.user_id,
            conversation.group_id.as_deref().unwrap_or_default(),
            Some(&access),
        )
        .await?;
        if group.org.is_some() {
            super::org_group_service::fence(db, &group, session).await?;
            if let Some(request) = &conversation.group_request_id {
                super::org_group_service::request(db, &group, request).await?;
            }
        }
    } else if let Some(access) = snapshot {
        if !access.permits_agent(&conversation.user_id, &agent) {
            return Err(super::org_group_service::missing());
        }
    } else {
        super::org_agent_service::require_use(db, &conversation.user_id, &agent).await?;
    }
    if agent.user_id != conversation.user_id
        && (conversation.guest_turn || conversation.channel.is_some())
        && !snapshot.is_some_and(|s| s.channel().is_some())
    {
        return Err(AppError::Forbidden(
            "Organization agents require a private member thread".into(),
        ));
    }
    let destroyed =
        || AppError::Conflict("This agent was destroyed; its threads are read-only".into());
    if agent.destroyed_at.is_some() {
        return Err(destroyed());
    }
    if conversation.guest_model_setup {
        if conversation.guest_turn || conversation.shared_agent_thread {
            return Err(AppError::Forbidden(
                "Visitor setup authority changed".into(),
            ));
        }
        let mut live = filter.clone();
        live.insert("destroyed_at", bson::Bson::Null);
        if agents
            .update_one(live, doc! {"$inc":{"thread_fence":1_i64}})
            .session(&mut *session)
            .await?
            .matched_count
            != 1
        {
            return Err(destroyed());
        }
        return Ok(KeyAuthority::ModelSetup(agent.user_id.clone()));
    }
    if agent.kind == AgentKind::Nyxbot {
        return Ok(KeyAuthority::Orchestrator);
    }
    // Fence the specialist row: a concurrent destroy or grant change writes
    // the same document, so one of the two transactions retries and a new or
    // rotated key never carries authority the agent no longer has.
    let mut live = filter;
    live.insert("destroyed_at", bson::Bson::Null);
    let member_admission = turn_admission
        && super::org_agent_service::ordinary_member_org(conversation).is_some()
        && !snapshot.is_some_and(|access| access.channel().is_some() || access.shared().is_some());
    let agent = if member_admission {
        // Existing keys contend on their own key row with a destroy or grant change.
        // Admission fences a replacement key on the specialist before commit.
        agent
    } else {
        agents
            .find_one_and_update(live, doc! {"$inc": {"thread_fence": 1}})
            .session(&mut *session)
            .await?
            .ok_or_else(destroyed)?
    };
    if super::guild::execution_thread(conversation)
        && super::guild::organization::owned_thread(db, conversation, session).await?
    {
        return Ok(KeyAuthority::workspace(&agent));
    }
    if let Some(shared) = snapshot.and_then(|a| a.shared()) {
        let mut grants = agent.grants.clone();
        grants.account_read = false;
        grants.service_ids.retain(|id| shared.level(id).is_some());
        grants
            .platform_service_ids
            .retain(|id| shared.level(id).is_some());
        return Ok(KeyAuthority::Shared(
            grants,
            shared.operation_scopes(),
            agent.user_id.clone(),
        ));
    }
    if let Some(channel) = snapshot
        .and_then(|s| s.channel())
        .filter(|c| c.execution().guest)
    {
        let mut grants = agent.grants.clone();
        grants.account_read = false;
        grants.platform_service_ids.clear();
        grants
            .service_ids
            .retain(|id| channel.guest_service_selected(id));
        return Ok(KeyAuthority::OrgChannelGuest(
            grants,
            agent.operation_scopes.clone(),
            agent.user_id.clone(),
        ));
    }
    let eligibility_revision = if let Some(channel) = snapshot.and_then(|s| s.channel()) {
        channel.execution().member_use.eligibility_revision
    } else if agent.user_id != conversation.user_id {
        let rights = Box::pin(super::org_agent_service::member_rights_in_session(
            db,
            session,
            &conversation.user_id,
            &agent,
            if turn_admission {
                super::org_agent_service::MemberFence::Member
            } else {
                super::org_agent_service::MemberFence::MemberAndOrg
            },
        ))
        .await?;
        if !rights.can_use {
            return Err(AppError::Forbidden(
                "Specialist use access is required".into(),
            ));
        }
        rights.eligibility_revision
    } else {
        0
    };
    Ok(KeyAuthority::for_member(&agent, eligibility_revision))
}

// MCP x-api-key initialization/tools/call require REST proxy scope. `proxy`
// also authorizes the LLM proxy (mw::auth::scope_allows_llm_proxy); llm:proxy
// is not a valid ordinary API-key scope in key_service's registry.
pub const ASSISTANT_SCOPES: &str = "proxy";
pub const ASSISTANT_PLATFORM: &str = "nyxid-assistant";

pub struct AssistantCredential {
    pub api_key_id: String,
    pub raw_key: Zeroizing<String>,
    pub newly_provisioned: bool,
    revoked_children: Vec<crate::models::api_key_credential::ApiKeyCredential>,
}
impl std::fmt::Debug for AssistantCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AssistantCredential { [REDACTED] }")
    }
}

fn unavailable() -> AppError {
    AppError::Internal("Assistant credential storage unavailable".into())
}

fn require_ordinary_purpose(row: &bson::Document) -> AppResult<()> {
    match row.get("purpose") {
        None => Ok(()),
        Some(bson::Bson::String(purpose)) if purpose == "general" => Ok(()),
        _ => Err(AppError::Forbidden(
            "Key is not an ordinary assistant credential".into(),
        )),
    }
}

/// Check the unfiltered key before decryption, convergence or invalid-key
/// recovery. A purpose mismatch must never become a newly minted owner key.
async fn require_ordinary_key(
    db: &Database,
    user: &str,
    key: &str,
    session: Option<&mut ClientSession>,
) -> AppResult<()> {
    let collection = db.collection::<bson::Document>(KEYS);
    let read = collection
        .find_one(doc! {"_id": key})
        .projection(doc! {"purpose": 1, "user_id": 1});
    let row = match session {
        Some(session) => read.session(session).await?,
        None => read.await?,
    };
    if let Some(row) = row {
        if row.get_str("user_id").ok() != Some(user) {
            return Err(AppError::Forbidden(
                "Assistant credential owner changed".into(),
            ));
        }
        require_ordinary_purpose(&row)?;
    }
    Ok(())
}

/// Whether `key_id` is a live assistant conversation key of `user_id` (NyxID
/// stores one per conversation; people cannot create these rows).
pub async fn is_conversation_key(db: &Database, user_id: &str, key_id: &str) -> AppResult<bool> {
    Ok(db
        .collection::<AssistantAgentCredential>(CREDENTIALS)
        .count_documents(doc! {"user_id": user_id, "api_key_id": key_id})
        .limit(1)
        .await
        .map_err(|_| unavailable())?
        > 0)
}

#[derive(Clone, Copy)]
pub(crate) enum ModelCatalogRef<'a> {
    Id(&'a str),
    Slug(&'a str),
}

/// Preserve the proxy's narrow model-transport exception for a live assistant
/// conversation key and an exact server-resolved catalog target.
pub(crate) async fn allows_implicit_model_transport(
    db: &Database,
    auth: &AuthUser,
    catalog: Option<ModelCatalogRef<'_>>,
) -> AppResult<bool> {
    if auth.api_key_purpose == ApiKeyPurpose::PublicNyxbot {
        return Ok(false);
    }
    let (Some(key_id), Some(catalog)) = (auth.api_key_id.as_deref(), catalog) else {
        return Ok(false);
    };
    if let Some(work) = auth.org_agent_access.as_ref().and_then(|a| a.workspace()) {
        if work.route.profile.starts_with("nyxid/")
            || !match catalog {
                ModelCatalogRef::Id(id) => {
                    work.route.catalog == id && work.route.connection.is_none()
                }
                ModelCatalogRef::Slug(slug) => {
                    work.route.slug == slug && work.route.connection.is_some()
                }
            }
        {
            return Ok(false);
        }
        work.payer
            .validate(db, work.payer.owner(), &auth.user_id.to_string())
            .await?;
    }
    let mut filter = match catalog {
        ModelCatalogRef::Id(id) => doc! {"_id": id},
        ModelCatalogRef::Slug(slug) => doc! {"slug": slug},
    };
    filter.insert("inference", doc! {"$ne": null});
    filter.insert("is_active", true);
    let model_service = db
        .collection::<bson::Document>(crate::models::downstream_service::COLLECTION_NAME)
        .count_documents(filter)
        .limit(1)
        .await?
        > 0;
    Ok(model_service && is_conversation_key(db, &auth.user_id.to_string(), key_id).await?)
}

/// Used by key revocation in the same transaction when one exists.
/// Exact key matching prevents a late invalidation from deleting its successor.
pub async fn invalidate_for_key(
    db: &Database,
    user_id: &str,
    key_id: &str,
    mut session: Option<&mut ClientSession>,
) -> AppResult<()> {
    let credential_collection = db.collection::<AssistantAgentCredential>(CREDENTIALS);
    let delete = credential_collection.delete_one(doc! {"user_id": user_id, "api_key_id": key_id});
    match session.as_deref_mut() {
        Some(s) => delete.session(s).await.map_err(|_| unavailable())?,
        None => delete.await.map_err(|_| unavailable())?,
    };
    clear_key_bindings(db, user_id, key_id, session).await
}

async fn clear_key_bindings(
    db: &Database,
    user_id: &str,
    key_id: &str,
    mut session: Option<&mut ClientSession>,
) -> AppResult<()> {
    let acknowledgements =
        db.collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME);
    let expire = acknowledgements.update_many(
        doc! {"user_id": user_id, "api_key_id": key_id, "status": {"$in": ["pending", "allowed"]}},
        doc! {"$set": {"status": "expired"}},
    );
    match session.as_deref_mut() {
        Some(s) => expire.session(s).await?,
        None => expire.await?,
    };
    super::assistant_notification_service::resolve_cards(
        db,
        super::assistant_notification_service::CardScope::ApiKey(key_id),
        "superseded",
        session.as_deref_mut(),
    )
    .await?;
    let conversation_collection = db.collection::<AssistantConversation>(CONVERSATIONS);
    let update = conversation_collection.update_many(
        doc! {"user_id": user_id, "credential_api_key_id": key_id},
        vec![doc! {"$set": {
            "nyxagent_session_id": bson::Bson::Null,
            "nyxagent_instruction_binding": bson::Bson::Null,
            "nyxagent_last_response_id": bson::Bson::Null,
            "context_reset_at": bson::DateTime::from_chrono(Utc::now()),
            "context_reset_reason": "credential_replaced",
            "active_turn": {"$cond": [
                {"$eq": ["$active_turn.restart_admission.credential_id", {"$literal": key_id}]},
                {"$mergeObjects": ["$active_turn", {"restart_admission": {"$mergeObjects": [
                    "$active_turn.restart_admission", {"credential_ended": true}
                ]}}]},
                "$active_turn"
            ]}
        }}],
    );
    match session {
        Some(s) => update.session(s).await?,
        None => update.await?,
    };
    Ok(())
}

/// Adopt a rotation successor without minting another assistant key. The caller
/// owns the rotation transaction, so ciphertext and key lineage commit together.
pub async fn adopt_rotated_key(
    db: &Database,
    keys: &EncryptionKeys,
    user_id: &str,
    predecessor_id: &str,
    successor_id: &str,
    successor_key: &str,
    session: &mut ClientSession,
) -> AppResult<bool> {
    let collection = db.collection::<bson::Document>(CREDENTIALS);
    let filter = doc! {"user_id": user_id, "api_key_id": predecessor_id};
    let stored = collection
        .find_one(filter.clone())
        .session(&mut *session)
        .await
        .map_err(|_| unavailable())?;
    let exists = stored.is_some();
    if let Some(stored) = stored {
        let mut row: AssistantAgentCredential =
            bson::from_document(stored.clone()).map_err(|_| unavailable())?;
        row.api_key_id = successor_id.to_owned();
        db.collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME)
            .update_many(
                doc! { "_id": { "$in": [predecessor_id, successor_id] }, "user_id": user_id },
                doc! { "$set": { "assistant_usage": true } },
            )
            .session(&mut *session)
            .await?;
        require_ordinary_key(db, user_id, predecessor_id, Some(&mut *session)).await?;
        require_ordinary_key(db, user_id, successor_id, Some(&mut *session)).await?;
        let ciphertext = super::assistant_record_service::encrypt_credential(
            keys,
            &row,
            successor_key.as_bytes(),
        )
        .await?;
        super::credential_record_service::mark_version(
            &mut row.secret_context_versions,
            keys,
            "key_ciphertext",
        );
        let filter = super::record_storage::exact_document_predicate(&stored);
        let updated = collection
            .update_one(
                filter,
                doc! {"$set": {
                    "api_key_id": successor_id,
                    "secret_context_versions":bson::to_bson(&row.secret_context_versions).map_err(|_|unavailable())?,
                    "key_ciphertext": bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: ciphertext,
                    },
                    "last_used_at": bson::DateTime::from_chrono(Utc::now()),
                }},
            )
            .session(&mut *session)
            .await
            .map_err(|_| unavailable())?;
        if updated.matched_count != 1 {
            return Err(AppError::Conflict(
                "Assistant credential changed during rotation".into(),
            ));
        }
    }
    clear_key_bindings(db, user_id, predecessor_id, Some(session)).await?;
    Ok(exists)
}

pub(super) async fn replace_stopped_secret(
    db: &Database,
    keys: &EncryptionKeys,
    row: &AssistantConversation,
    credential: &mut AssistantCredential,
    session: &mut ClientSession,
) -> AppResult<crate::models::assistant_conversation::ThreadSecretFence> {
    let key_id = credential.api_key_id.as_str();
    if key_id != row.credential_api_key_id
        || row
            .stopped_window
            .as_ref()
            .is_none_or(|stopped| stopped.credential_id != key_id)
    {
        return Err(AppError::AssistantTurnRequired);
    }
    let (prefix, raw, hash) = key_service::generate_scoped_api_key();
    let raw = Zeroizing::new(raw);
    let mut filter = valid_key_filter(&row.user_id, key_id, &credential.raw_key);
    filter.insert("platform", ASSISTANT_PLATFORM);
    let matched = mutations::update_one(
        db,
        filter,
        doc! {"$set":{"key_hash": hash, "key_prefix": prefix}},
        Some(&mut *session),
    )
    .await?;
    if matched.matched_count != 1
        || !adopt_rotated_key(db, keys, &row.user_id, key_id, key_id, &raw, session).await?
    {
        return Err(AppError::AssistantTurnRequired);
    }
    credential.raw_key = raw;
    let key = db
        .collection::<ApiKey>(KEYS)
        .find_one(doc! {"_id":key_id, "user_id": &row.user_id})
        .session(session)
        .await?
        .ok_or(AppError::AssistantTurnRequired)?;
    Ok(crate::models::assistant_conversation::ThreadSecretFence {
        api_key_id: key.id,
        min_state_version: key.state_version,
    })
}

/// User disable revokes every API key; remove its private assistant copy too.
pub async fn invalidate_for_owner(db: &Database, user_id: &str) -> AppResult<()> {
    let rows: Vec<AssistantAgentCredential> = db
        .collection(CREDENTIALS)
        .find(doc! {"user_id": user_id})
        .await
        .map_err(|_| unavailable())?
        .try_collect()
        .await
        .map_err(|_| unavailable())?;
    for row in rows {
        invalidate_for_key(db, user_id, &row.api_key_id, None).await?;
    }
    Ok(())
}

pub async fn exists(db: &Database, user_id: &str) -> AppResult<bool> {
    Ok(db
        .collection::<bson::Document>(CREDENTIALS)
        .find_one(doc! {"user_id": user_id})
        .projection(doc! {"_id": 1})
        .await
        .map_err(|_| unavailable())?
        .is_some())
}

/// A generation boundary must not invalidate another family's pending work.
/// Checked inside admission. Only a child synthesis for the same admitted
/// organization run can proceed with watches parked by its earlier turns.
pub(crate) async fn require_invocation_boundary_clear(
    db: &Database,
    owner: &str,
    conversation: &str,
    synthesis: Option<&str>,
    session: &mut ClientSession,
) -> AppResult<()> {
    let mut watches = doc! {"user_id":owner,"conversation_id":conversation,
    "state":{"$in":["submitting","waiting","cancelling","ready","queued"]}};
    if let Some(run) = synthesis {
        watches.extend(
            doc! {"$nor":[{"workspace_owner":owner,"workspace_parent":run,
            "state":{"$in":["waiting","ready","queued"]}}]},
        );
    }
    let checks = [
        (
            crate::models::assistant_acknowledgement::COLLECTION_NAME,
            doc! {"user_id":owner,"conversation_id":conversation,"$or":[
                {"status":"pending","expires_at":{"$gt":bson::DateTime::now()}},
                {"status":"allowed","kind":{"$in":["action","skills"]},"expires_at":{"$gt":bson::DateTime::now()}},
                {"skill_notification_pending":true}
            ]},
        ),
        (
            crate::models::async_service_operation::COLLECTION_NAME,
            watches,
        ),
        (
            crate::models::nyxbot_channel::WATCHES_COLLECTION_NAME,
            doc! {"user_id":owner,"conversation_id":conversation,"status":{"$in":["pending","claimed"]}},
        ),
        (
            crate::models::machine_job::COLLECTION_NAME,
            doc! {"user_id":owner,"conversation_id":conversation,"state":"running"},
        ),
    ];
    for (collection, filter) in checks {
        if db
            .collection::<bson::Document>(collection)
            .find_one(filter)
            .projection(doc! {"_id":1})
            .session(&mut *session)
            .await?
            .is_some()
        {
            return Err(AppError::Conflict(
                "Conversation has pending work from an earlier credential generation; finish or cancel it, or choose a new conversation".into(),
            ));
        }
    }
    // Authored drafts can reuse expired cards. Their durable claims and cards
    // retain source credentials until publication is finished or discarded.
    use crate::models::assistant_agent_learning as learning;
    for (collection, filter, proposal_field) in [
        (
            learning::AUTHORED_CLAIMS_COLLECTION_NAME,
            doc! {"claim.conversation_id":conversation},
            "claim.proposal_id",
        ),
        (
            crate::models::assistant_acknowledgement::COLLECTION_NAME,
            doc! {"user_id":owner,"conversation_id":conversation,"authored_skill.proposal_id":{"$exists":true}},
            "authored_skill.proposal_id",
        ),
    ] {
        let mut cursor = db.collection::<bson::Document>(collection).aggregate([
            doc! {"$match":filter},
            doc! {"$lookup":{"from":learning::PROPOSALS_COLLECTION_NAME,"localField":proposal_field,"foreignField":"_id","as":"proposal"}},
            doc! {"$match":{"proposal.owner_id":owner,"proposal.status":{"$in":["pending","publishing","published_unpinned","publication_failed"]}}},
            doc! {"$limit":1},
            doc! {"$project":{"_id":1}},
        ]).session(&mut *session).await?;
        if cursor.next(&mut *session).await.transpose()?.is_some() {
            return Err(AppError::Conflict(
                "Conversation has an unfinished skill draft from an earlier credential generation; finish or discard it, or choose a new conversation".into(),
            ));
        }
    }
    Ok(())
}

/// Called inside the turn transaction: the conversation, key and ciphertext
/// become durable together. Touching the key fences concurrent revocation.
pub async fn load_or_provision_in_session(
    db: &Database,
    keys: &EncryptionKeys,
    user_id: &str,
    conversation_id: &str,
    authority: &KeyAuthority,
    session: &mut ClientSession,
) -> AppResult<AssistantCredential> {
    super::erasure_admission::fence_in_session(db, user_id, session).await?;
    let old = db
        .collection::<AssistantAgentCredential>(CREDENTIALS)
        .find_one(doc! {"user_id": user_id, "conversation_id": conversation_id})
        .session(&mut *session)
        .await
        .map_err(|_| unavailable())?;
    let mut revoked_children = Vec::new();
    if let Some(old) = old {
        require_ordinary_key(db, user_id, &old.api_key_id, Some(&mut *session)).await?;
        let raw = decrypt(keys, &old).await?;
        let current = db
            .collection::<ApiKey>(KEYS)
            .find_one(valid_key_filter(user_id, &old.api_key_id, &raw))
            .session(&mut *session)
            .await?;
        if let Some(current) = current {
            // A continuation must not invalidate a reviewed effect merely by
            // reapplying identical authority. Compare the already-loaded key;
            // actual changes still go through the security mutation helper.
            // The last-used write below still fences concurrent revocation in
            // this transaction, even when the authority itself is unchanged.
            let current = bson::to_document(&current).map_err(|_| unavailable())?;
            let mut fields: bson::Document = authority
                .key_fields()
                .into_iter()
                .filter(|(field, value)| current.get(field).unwrap_or(&bson::Bson::Null) != value)
                .collect();
            fields.insert("last_used_at", bson::DateTime::now());
            mutations::update_one(
                db,
                doc! {"_id": &old.api_key_id, "user_id": user_id},
                // Upgrades legacy Ask-mode keys and re-applies subagent grants.
                doc! {"$set": fields},
                Some(&mut *session),
            )
            .await?;
            db.collection::<AssistantAgentCredential>(CREDENTIALS)
                .update_one(
                    doc! {"_id": &old.id},
                    doc! {"$set": {"last_used_at": bson::DateTime::now()}},
                )
                .session(&mut *session)
                .await
                .map_err(|_| unavailable())?;
            return Ok(AssistantCredential {
                api_key_id: old.api_key_id,
                raw_key: raw,
                newly_provisioned: false,
                revoked_children: Vec::new(),
            });
        }
        match key_service::delete_api_key_in_session(
            db,
            user_id,
            &old.api_key_id,
            None,
            Some(&mut *session),
        )
        .await
        {
            Ok(children) => revoked_children = children,
            Err(AppError::NotFound(_)) => {
                invalidate_for_key(db, user_id, &old.api_key_id, Some(&mut *session)).await?;
            }
            Err(error) => return Err(error),
        }
    }
    let suffix = conversation_id
        .strip_prefix("nyxa-")
        .unwrap_or(conversation_id);
    let name = format!(
        "NyxID Assistant chat {}",
        suffix.chars().take(8).collect::<String>()
    );
    let created = key_service::create_api_key_with_security_class_and_id(
        db,
        user_id,
        // Empty bootstrap grants need no visibility enumeration. The checked
        // agent authority is applied below in the same transaction.
        None,
        None,
        &name,
        ASSISTANT_SCOPES,
        super::api_key_validation::NewKeyExpiry::NeverExpires(
            super::api_key_validation::NonExpiringReason::ManagedConversation,
        ),
        None,
        Some(&[]),
        Some(&[]),
        Some(false),
        Some(true),
        Some(false),
        None,
        None,
        Some(ASSISTANT_PLATFORM),
        None,
        None,
        ApiKeyPurpose::General,
        false,
        Default::default(),
        None,
        Some(&mut *session),
    )
    .await?;
    apply_authority(db, user_id, &created.id, authority, session).await?;
    db.collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME)
        .update_one(
            doc! { "_id": &created.id, "user_id": user_id },
            doc! { "$set": { "assistant_usage": true } },
        )
        .session(&mut *session)
        .await?;
    let raw = Zeroizing::new(created.full_key);
    let now = Utc::now();
    let mut row = AssistantAgentCredential {
        collaboration: false,
        secret_context_versions: Default::default(),
        id: Uuid::new_v4().to_string(),
        user_id: user_id.into(),
        conversation_id: conversation_id.into(),
        api_key_id: created.id.clone(),
        key_ciphertext: Vec::new(),
        created_at: now,
        last_used_at: now,
    };
    row.key_ciphertext =
        super::assistant_record_service::encrypt_credential(keys, &row, raw.as_bytes()).await?;
    super::credential_record_service::mark_version(
        &mut row.secret_context_versions,
        keys,
        "key_ciphertext",
    );
    db.collection::<AssistantAgentCredential>(CREDENTIALS)
        .insert_one(row)
        .session(&mut *session)
        .await
        .map_err(|_| unavailable())?;
    Ok(AssistantCredential {
        api_key_id: created.id,
        raw_key: raw,
        newly_provisioned: true,
        revoked_children,
    })
}

/// Recovery test helper; production recovery occurs through turn admission or replacement.
#[cfg(test)]
pub async fn load_or_provision(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    user_id: &str,
    conversation_id: &str,
) -> AppResult<AssistantCredential> {
    recover_or_replace(db, keys, user_id, conversation_id, None, None, None).await
}

struct ReplacementFence {
    worker: super::assistant_nyxagent::WorkerFence,
    key_hash: String,
}

async fn recover_or_replace(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    user_id: &str,
    conversation_id: &str,
    replace_key_id: Option<&str>,
    attempt: Option<ReplacementFence>,
    platform: Option<(
        super::platform_manager_contract::TurnRef,
        super::platform_manager_contract::PlatformTurnOrigin,
    )>,
) -> AppResult<AssistantCredential> {
    let mut session = db.client().start_session().await?;
    let db = db.clone();
    let keys = keys.clone();
    let user_id = user_id.to_owned();
    let conversation_id = conversation_id.to_owned();
    let replace_key_id = replace_key_id.map(str::to_owned);
    let audit_db = db.clone();
    let audit_user = user_id.clone();
    let audit_conversation = conversation_id.clone();
    let credential = session
        .start_transaction()
        .and_run(
            (db, keys, user_id, conversation_id, replace_key_id, attempt, platform),
            |session, (db, keys, user_id, conversation_id, replace_key_id, attempt, platform)| {
                Box::pin(async move {
                    let operation = async {
                        // Write the conversation as well to fence concurrent deletion.
                        let mut filter = doc! {"_id": conversation_id.as_str(), "user_id": user_id.as_str()};
                        if let Some(fence) = attempt.as_ref() {
                            filter.extend(fence.worker.filter());
                            filter.insert("active_turn.restart_admission", bson::Bson::Null);
                            filter.insert("active_turn.restart_offer", bson::Bson::Null);
                            filter.insert("active_turn.stop_requested", false);
                            filter.insert("credential_api_key_id", replace_key_id.as_deref());
                        }
                        let result = db
                            .collection::<AssistantConversation>(CONVERSATIONS)
                            .update_one(
                                filter,
                                doc! {"$inc": {"credential_fence": 1}},
                            )
                            .session(&mut *session)
                            .await?;
                        if result.matched_count != 1 {
                            if attempt.is_some() {
                                return Err(AppError::AssistantTurnRequired);
                            }
                            return Err(AppError::NotFound("Conversation not found".into()));
                        }
                        let conversation = db
                            .collection::<AssistantConversation>(CONVERSATIONS)
                            .find_one(doc! {"_id": conversation_id.as_str(), "user_id": user_id.as_str()})
                            .session(&mut *session)
                            .await?
                            .ok_or_else(|| AppError::NotFound("Conversation not found".into()))?;
                        if attempt.is_some() && super::assistant_nyxagent::live_turn(&conversation, Utc::now()).is_none() {
                            return Err(AppError::AssistantTurnRequired);
                        }
                        if let Some((turn, expected)) = platform.as_ref() {
                            let expected_model = super::platform_personal_turn_service::model_origin(expected);
                            if expected.authority.user_id != user_id.as_str()
                                || turn.conversation_id != conversation_id.as_str()
                                || conversation.active_turn.as_ref().is_none_or(|active| {
                                    active.turn_id != turn.turn_id
                                        || active.stop_requested
                                        || active.platform_origin.as_ref() != Some(&expected_model)
                                })
                                || super::assistant_nyxagent::live_turn(&conversation, Utc::now()).is_none()
                                || replace_key_id.as_deref().is_some_and(|key| key != conversation.credential_api_key_id)
                                || !super::platform_personal_binding_service::validate_personal_origin_in_session(
                                    db, session, &expected.authority,
                                ).await?
                            {
                                return Err(AppError::AssistantTurnRequired);
                            }
                        } else if conversation.active_turn.as_ref().is_some_and(|active| active.platform_origin.is_some()) {
                            // Metadata/ordinary recovery has no admitted platform proof.
                            return Err(AppError::AssistantTurnRequired);
                        }
                        let authority = authority_in_session(db, &conversation, session).await?;
                        let mut revoked_children = Vec::new();
                        if let Some(key_id) = replace_key_id.as_deref() {
                            if let Some(fence) = attempt.as_ref() {
                                db.collection::<bson::Document>(KEYS)
                                    .find_one(valid_key_hash_filter(user_id, key_id, &fence.key_hash))
                                    .projection(doc! {"_id": 1})
                                    .session(&mut *session)
                                    .await?
                                    .ok_or(AppError::AssistantTurnRequired)?;
                            } else {
                                require_ordinary_key(db, user_id.as_str(), key_id, Some(&mut *session)).await?;
                            }
                            match key_service::delete_api_key_in_session(
                                db, user_id.as_str(), key_id, None, Some(&mut *session),
                            ).await {
                                Ok(children) => revoked_children = children,
                                Err(AppError::NotFound(_)) => {
                                    invalidate_for_key(db, user_id.as_str(), key_id, Some(&mut *session)).await?;
                                }
                                Err(error) => return Err(error),
                            }
                        }
                        let mut credential = load_or_provision_in_session(
                            db, keys, user_id.as_str(), conversation_id.as_str(), &authority, session,
                        ).await?;
                        if let Some((turn, expected)) = platform.as_ref() {
                            let update = db
                                .collection::<AssistantConversation>(CONVERSATIONS)
                                .update_one(
                                    doc! {
                                        "_id": conversation_id.as_str(),
                                        "user_id": user_id.as_str(),
                                        "active_turn.turn_id": &turn.turn_id,
                                        "credential_api_key_id": &conversation.credential_api_key_id,
                                        "active_turn.stop_requested": false,
                                        "active_turn.platform_origin": bson::to_bson(
                                            &super::platform_personal_turn_service::model_origin(expected),
                                        ).map_err(|_| AppError::AssistantTurnRequired)?,
                                    },
                                    doc! {"$set": {
                                        "credential_api_key_id": &credential.api_key_id,
                                        "nyxagent_session_id": bson::Bson::Null,
                                        "nyxagent_instruction_binding": bson::Bson::Null,
                                        "nyxagent_last_response_id": bson::Bson::Null,
                                        "context_reset_at": bson::DateTime::now(),
                                        "context_reset_reason": "credential_replaced",
                                    }},
                                )
                                .session(&mut *session)
                                .await?;
                            if update.matched_count != 1 {
                                return Err(AppError::AssistantTurnRequired);
                            }
                            // KMS unwrap/wrap is finished. Fence the exact adopted key,
                            // turn and live origin before commit; denial rolls back both
                            // deletion of the predecessor and creation of the successor.
                            if super::platform_personal_turn_service::fence_execution_in_session(
                                db, session, &super::platform_personal_binding_service::IdentityProducer,
                                user_id.as_str(), &credential.api_key_id, turn, expected,
                            ).await? != super::platform_manager_contract::FenceOutcome::Authorized {
                                return Err(AppError::AssistantTurnRequired);
                            }
                        }
                        credential.revoked_children.extend(revoked_children);
                        Ok(credential)
                    }.await;
                    mutations::transaction_result(operation)
                })
            },
        )
        .await
        .map_err(mutations::map_transaction_error)?;
    audit_provision(
        &audit_db,
        &audit_user,
        &audit_conversation,
        &credential,
        true,
    )
    .await;
    Ok(credential)
}

pub async fn audit_provision(
    db: &Database,
    user_id: &str,
    conversation_id: &str,
    credential: &AssistantCredential,
    replaced: bool,
) {
    if credential.newly_provisioned {
        let _ = super::audit_service::log_actor_event(
            db.clone(),
            &super::audit_service::AuditActor {
                user_id: user_id.into(),
                api_key_id: Some(credential.api_key_id.clone()),
                api_key_name: None,
                ip_address: None,
                user_agent: None,
            },
            if replaced {
                "assistant_agent_credential_replaced"
            } else {
                "assistant_agent_credential_provisioned"
            },
            Some(serde_json::json!({
                "conversation_id": conversation_id,
                "api_key_id": credential.api_key_id,
            })),
        )
        .await;
    }
}

#[cfg(test)]
pub async fn replace(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    user_id: &str,
    conversation_id: &str,
    old_key_id: &str,
) -> AppResult<AssistantCredential> {
    recover_or_replace(
        db,
        keys,
        user_id,
        conversation_id,
        Some(old_key_id),
        None,
        None,
    )
    .await
}

/// Personal recovery adopts its successor before the next typed request. Its
/// old turn/origin and live consent are revalidated before revoking any key.
pub(crate) async fn replace_for_turn(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    row: &AssistantConversation,
    admitted: &AssistantCredential,
) -> AppResult<AssistantCredential> {
    let turn = row
        .active_turn
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let platform = turn
        .platform_origin
        .as_ref()
        .map(|origin| {
            Ok::<_, AppError>((
                super::platform_manager_contract::TurnRef {
                    conversation_id: row.id.clone(),
                    turn_id: turn.turn_id.clone(),
                },
                super::platform_personal_turn_service::contract_origin(origin)?,
            ))
        })
        .transpose()?;
    let fence = ReplacementFence {
        worker: super::assistant_nyxagent::WorkerFence::capture(row)?,
        key_hash: hash_token(&admitted.raw_key),
    };
    recover_or_replace(
        db,
        keys,
        &row.user_id,
        &row.id,
        Some(&admitted.api_key_id),
        Some(fence),
        platform,
    )
    .await
}

fn valid_key_filter(user_id: &str, key_id: &str, raw: &str) -> bson::Document {
    valid_key_hash_filter(user_id, key_id, &hash_token(raw))
}

fn valid_key_hash_filter(user_id: &str, key_id: &str, key_hash: &str) -> bson::Document {
    doc! {
        "_id": key_id, "user_id": user_id, "key_hash": key_hash, "is_active": true,
        "$and": [
            {"$or": [{"expires_at": bson::Bson::Null}, {"expires_at": {"$gt": bson::DateTime::now()}}]},
            {"$or": [{"purpose": "general"}, {"purpose": {"$exists": false}}]},
        ],
    }
}

pub(crate) async fn validate_claimed(
    db: &Database,
    row: &AssistantConversation,
    credential: &AssistantCredential,
) -> AppResult<()> {
    if super::guild::requires_authority(row) {
        Box::pin(super::guild::worker::check_turn(db, row)).await?;
    }
    let mut filter = super::assistant_nyxagent::WorkerFence::capture(row)?.filter();
    if let Some(turn) = row
        .active_turn
        .as_ref()
        .filter(|turn| turn.restart_admission.is_some())
    {
        filter.insert(
            "active_turn.restart_admission.credential_id",
            &credential.api_key_id,
        );
        filter.insert(
            "active_turn.restart_admission.credential_ended",
            doc! {"$ne": true},
        );
        filter.insert("active_turn.stop_requested", false);
        if turn.restart_offer.is_some() {
            let worker = turn
                .worker_instance
                .as_ref()
                .ok_or(AppError::AssistantTurnRequired)?;
            if !super::assistant_turn_restart::owns_subscriber(row, &worker.id) {
                return Err(AppError::AssistantTurnRequired);
            }
            filter.insert("active_turn.restart_offer.claimed_by", &worker.id);
        } else {
            filter.insert("active_turn.restart_offer", bson::Bson::Null);
        }
    }
    filter.insert("credential_api_key_id", &credential.api_key_id);
    let live = db
        .collection::<bson::Document>(CONVERSATIONS)
        .find_one(filter)
        .projection(doc! {"_id": 1})
        .await?;
    if live.is_none() {
        return Err(AppError::AssistantTurnRequired);
    }
    db.collection::<bson::Document>(CREDENTIALS)
        .find_one(doc! {"user_id": &row.user_id, "conversation_id": &row.id, "api_key_id": &credential.api_key_id})
        .projection(doc! {"_id": 1})
        .await?
        .ok_or_else(|| AppError::NotFound("Assistant credential not found".into()))?;
    let active = db
        .collection::<bson::Document>(KEYS)
        .find_one(valid_key_filter(
            &row.user_id,
            &credential.api_key_id,
            &credential.raw_key,
        ))
        .projection(doc! {"_id": 1})
        .await?;
    active
        .map(|_| ())
        .ok_or_else(|| AppError::NotFound("Assistant credential not found".into()))
}

async fn decrypt(
    keys: &EncryptionKeys,
    row: &AssistantAgentCredential,
) -> AppResult<Zeroizing<String>> {
    super::assistant_record_service::decrypt_credential(keys, row).await
}

/// Account metadata never borrows a hidden execution lane or provisions a key.
/// Prefer the owner's NyxBot home, then the most recently used ordinary thread.
pub async fn load_existing(
    db: &Database,
    keys: &EncryptionKeys,
    user_id: &str,
) -> AppResult<Option<AssistantCredential>> {
    let filter = doc! {"user_id": user_id, "collaboration": {"$ne": true}};
    let home = db
        .collection::<AssistantAgent>(AGENTS)
        .find_one(doc! {"user_id": user_id, "kind": "nyxbot", "destroyed_at": null})
        .await?
        .and_then(|agent| agent.home_conversation_id);
    if let Some(home) = home {
        let mut home_filter = filter.clone();
        home_filter.insert("conversation_id", home);
        if let Some(key) = load_existing_filtered(db, keys, user_id, home_filter, true).await? {
            return Ok(Some(key));
        }
    }
    load_existing_filtered(db, keys, user_id, filter, true).await
}

/// Metadata-only checks: turn-specific loads retain their existing authority path.
async fn ordinary_private_thread(
    db: &Database,
    user_id: &str,
    credential: &AssistantAgentCredential,
) -> AppResult<bool> {
    let row = db
        .collection::<bson::Document>(CONVERSATIONS)
        .find_one(doc! {
            "_id": &credential.conversation_id, "user_id": user_id,
            "credential_api_key_id": &credential.api_key_id,
            "collaboration": null, "group_id": null, "group_request_id": null,
            "shared_agent_thread": {"$ne": true}, "guest_turn": {"$ne": true},
            "guest_model_setup": {"$ne": true}, "automation_thread": {"$ne": true},
            "guild_run_id": null, "active_turn.guild": null,
            "active_turn.events.guild_input": {"$exists": false},
            "voice_parent_conversation_id": null,
            "channel": null, "platform_thread": null,
            "platform_cleanup_pending": {"$ne": true},
            "active_turn.stop_requested": {"$ne": true},
            "$or": [{"agent_owner_id": null}, {"agent_owner_id": user_id}],
        })
        .projection(doc! {"agent_id": 1})
        .await?;
    let Some(row) = row else { return Ok(false) };
    match row.get("agent_id") {
        None | Some(bson::Bson::Null) => Ok(true), // Legacy private NyxBot thread.
        Some(bson::Bson::String(id)) => Ok(db
            .collection::<bson::Document>(AGENTS)
            .find_one(doc! {"_id": id, "user_id": user_id, "destroyed_at": null})
            .projection(doc! {"_id": 1})
            .await?
            .is_some()),
        _ => Ok(false),
    }
}

pub async fn load_for_conversation(
    db: &Database,
    keys: &EncryptionKeys,
    user_id: &str,
    conversation_id: &str,
) -> AppResult<Option<AssistantCredential>> {
    load_existing_filtered(
        db,
        keys,
        user_id,
        doc! {"user_id": user_id, "conversation_id": conversation_id},
        false,
    )
    .await
}

async fn load_existing_filtered(
    db: &Database,
    keys: &EncryptionKeys,
    user_id: &str,
    filter: bson::Document,
    ordinary_private: bool,
) -> AppResult<Option<AssistantCredential>> {
    let mut cursor = db
        .collection::<AssistantAgentCredential>(CREDENTIALS)
        .find(filter)
        .sort(doc! {"last_used_at": -1})
        .await
        .map_err(|_| unavailable())?;
    while let Some(row) = cursor.try_next().await.map_err(|_| unavailable())? {
        if ordinary_private && !ordinary_private_thread(db, user_id, &row).await? {
            continue;
        }
        require_ordinary_key(db, user_id, &row.api_key_id, None).await?;
        let raw = decrypt(keys, &row).await?;
        if db
            .collection::<ApiKey>(KEYS)
            .find_one(valid_key_filter(user_id, &row.api_key_id, &raw))
            .await?
            .is_some()
        {
            return Ok(Some(AssistantCredential {
                api_key_id: row.api_key_id,
                raw_key: raw,
                newly_provisioned: false,
                revoked_children: Vec::new(),
            }));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        models::user::{COLLECTION_NAME as USERS, UserType},
        services::assistant_nyxagent as engine,
        test_utils::{connect_transaction_test_database, test_app_state, test_user},
    };

    async fn fixture(name: &str) -> (crate::AppState, String, AssistantConversation) {
        let db = connect_transaction_test_database(name).await;
        engine::ensure_indexes(&db).await.unwrap();
        let owner = Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let row = new_chat(&state, &owner).await;
        (state, owner, row)
    }

    async fn new_chat(state: &crate::AppState, owner: &str) -> AssistantConversation {
        engine::begin_turn(
            &state.db,
            owner,
            &engine::TurnRequest {
                acknowledgement_id: None,
                retry_of: None,
                attachment_ids: Vec::new(),
                agent_id: None,
                conversation_id: None,
                text: "hello".into(),
                model: None,
                access_mode: None,
            },
            &state.encryption_keys,
        )
        .await
        .unwrap()
    }

    #[test]
    fn ordinary_purpose_accepts_only_general_and_legacy_absence() {
        assert!(require_ordinary_purpose(&doc! {}).is_ok());
        assert!(require_ordinary_purpose(&doc! {"purpose": "general"}).is_ok());
        for purpose in [
            bson::Bson::Null,
            bson::Bson::Int32(1),
            "public_nyxbot".into(),
            "scheduled_invocation".into(),
            "permission_bound".into(),
            "unknown".into(),
        ] {
            assert!(require_ordinary_purpose(&doc! {"purpose": purpose}).is_err());
        }
    }

    async fn watch_initialize(state: &crate::AppState, raw: &str) -> axum::response::Response {
        thread_mcp(state, raw, r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"nyxagent","version":"0.1.0"}}}"#).await
    }

    async fn thread_mcp(
        state: &crate::AppState,
        raw: &str,
        message: &'static str,
    ) -> axum::response::Response {
        use crate::services::billing::{BillingIngress, route_inventory::BillingRoutePolicy};
        use axum::{Extension, body::Body, extract::State, http::Request};
        let request = Request::post("/mcp")
            .header("x-api-key", raw)
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .header("mcp-protocol-version", "2025-11-25")
            .body(Body::from(message))
            .unwrap();
        Box::pin(crate::handlers::mcp_transport::mcp_post(
            State(state.clone()),
            Extension(BillingRoutePolicy::Metered(BillingIngress::Mcp)),
            request,
        ))
        .await
    }

    #[tokio::test]
    async fn revoked_thread_secret_loses_the_initialize_used_by_reattach_cancel() {
        use axum::http::StatusCode;
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{Arc, Mutex};

        let commands = Arc::new(Mutex::new(Vec::new()));
        let capture = commands.clone();
        let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
            "nyxa_reattach_revoked_cancel",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event {
                    capture.lock().unwrap().push(event.command_name);
                }
            }),
        )
        .await;
        let owner = Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db);
        let row = new_chat(&state, &owner).await;
        let credential = load_for_conversation(&state.db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap()
            .unwrap();
        let initialize = || watch_initialize(&state, &credential.raw_key);
        commands.lock().unwrap().clear();
        let initialized = Box::pin(initialize()).await;
        let baseline = std::mem::take(&mut *commands.lock().unwrap());
        assert_eq!(baseline, ["find", "update", "find", "find", "find", "find"]);
        assert_eq!(initialized.status(), StatusCode::OK);
        assert!(!initialized.headers().contains_key("mcp-session-id"));
        let bytes = axum::body::to_bytes(initialized.into_body(), 65536)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["result"]["protocolVersion"],
            "2025-11-25"
        );
        let threads = state.db.collection::<bson::Document>(CONVERSATIONS);
        assert_eq!(
            state
                .db
                .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {"event_type":"mcp_session_created"})
                .await
                .unwrap(),
            0
        );
        let now = bson::DateTime::now();
        for transition in [
            doc! {"active_turn.running_response":null,"active_turn.continuations":1},
            doc! {"active_turn.model_refusal":{"code":"model_policy_denied","attempt_id":"attempt","at":now}},
            doc! {"active_turn.restart_offer":{"from_worker":"first","reason":"shutdown","offered_at":now,"due_at":now},"active_turn.lease_expires_at":bson::DateTime::from_millis(0)},
            doc! {"active_turn.restart_offer.claimed_by":"second","active_turn.worker_instance":{"id":"second"},"active_turn.heartbeat_at":now,"active_turn.lease_expires_at":bson::DateTime::from_millis(now.timestamp_millis()+60_000)},
            doc! {"active_turn":null},
        ] {
            threads
                .update_one(doc! {"_id": &row.id}, doc! {"$set":transition})
                .await
                .unwrap();
            commands.lock().unwrap().clear();
            let response = Box::pin(initialize()).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!response.headers().contains_key("mcp-session-id"));
            assert_eq!(std::mem::take(&mut *commands.lock().unwrap()), baseline);
            let bytes = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["result"]["protocolVersion"],
                "2025-11-25"
            );
        }
        threads
            .update_one(
                doc! {"_id": &row.id},
                doc! {"$set":{"active_turn": "malformed"}},
            )
            .await
            .unwrap();
        assert!(Box::pin(initialize()).await.status().is_server_error());
        threads
            .update_one(doc! {"_id": &row.id}, doc! {"$unset":{"active_turn": ""}})
            .await
            .unwrap();
        key_service::delete_api_key(&state.db, &owner, &credential.api_key_id)
            .await
            .unwrap();
        assert_eq!(
            Box::pin(initialize()).await.status(),
            StatusCode::UNAUTHORIZED
        );
        assert!(
            load_for_conversation(&state.db, &state.encryption_keys, &owner, &row.id)
                .await
                .unwrap()
                .is_none()
        );
        state.db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn credential_watch_terminal_after_thread_delete_and_specialist_destroy() {
        use crate::services::{assistant_authority_tests, assistant_team_service};
        use axum::http::StatusCode;
        for destroy in [false, true] {
            let fixture =
                Box::pin(assistant_authority_tests::fixture("nyxa_watch_lifecycle")).await;
            let credential = load_for_conversation(
                &fixture.state.db,
                &fixture.state.encryption_keys,
                &fixture.owner,
                &fixture.row.id,
            )
            .await
            .unwrap()
            .unwrap();
            let refusal = Box::pin(assistant_authority_tests::account_gate(
                &fixture.state.db,
                &fixture.chat,
            ))
            .await
            .unwrap()
            .unwrap();
            assert!(refusal["acknowledgement_id"].is_string());
            fixture.state.shutdown.begin_drain().unwrap();
            assert_eq!(
                watch_initialize(&fixture.state, &credential.raw_key)
                    .await
                    .status(),
                StatusCode::OK
            );
            let survivor = test_app_state(fixture.state.db.clone());
            let check = || watch_initialize(&survivor, &credential.raw_key);
            let response = check().await;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!response.headers().contains_key("mcp-session-id"));
            let bytes = axum::body::to_bytes(response.into_body(), 65536)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["result"]["protocolVersion"],
                "2025-11-25"
            );
            if destroy {
                Box::pin(assistant_team_service::destroy(
                    &fixture.state.db,
                    &fixture.owner,
                    &fixture.chat.agent_id,
                ))
                .await
                .unwrap();
            } else {
                Box::pin(engine::delete(
                    &fixture.state.db,
                    &fixture.owner,
                    &fixture.row.id,
                ))
                .await
                .unwrap();
            }
            assert_eq!(check().await.status(), StatusCode::UNAUTHORIZED);
            fixture.state.db.drop().await.unwrap();
        }
    }

    #[tokio::test]
    async fn admission_after_unconfirmed_stop_replaces_only_the_thread_secret() {
        let (state, owner, row) = fixture("nyxa_stopped_window_admission").await;
        let db = &state.db;
        let old = load_for_conversation(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap()
            .unwrap();
        let turn = row.active_turn.as_ref().unwrap();
        let (_, predecessor, _) = key_service::validate_api_key(db, &old.raw_key)
            .await
            .unwrap();
        let in_flight = Box::pin(crate::mw::auth::api_key_auth_user(
            db,
            &predecessor,
            None,
            None,
            None,
        ))
        .await
        .unwrap();
        assert_eq!(
            in_flight.assistant_chat.as_ref().unwrap().turn_id.as_ref(),
            Some(&turn.turn_id)
        );
        db.collection::<bson::Document>(CONVERSATIONS).update_one(
            doc! {"_id": &row.id, "active_turn.turn_id": &turn.turn_id},
            doc! {"$set": {"active_turn": bson::Bson::Null, "stopped_window": {
                "turn_id": &turn.turn_id, "credential_id": &old.api_key_id, "window_key": Uuid::new_v4().to_string()
            }}},
        ).await.unwrap();
        let mut pending = db.client().start_session().await.unwrap();
        pending.start_transaction().await.unwrap();
        assert!(matches!(
            Box::pin(crate::services::assistant_acknowledgement_service::fence(
                db,
                in_flight.assistant_chat.as_deref().unwrap(),
                &mut pending,
            ))
            .await,
            Err(AppError::AssistantTurnRequired)
        ));
        pending.abort_transaction().await.unwrap();
        let tool_request = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#;
        assert_eq!(
            thread_mcp(&state, &old.raw_key, tool_request)
                .await
                .status(),
            axum::http::StatusCode::CONFLICT
        );
        assert_eq!(
            watch_initialize(&state, &old.raw_key).await.status(),
            axum::http::StatusCode::OK
        );
        let (_, authenticated_before_admission, _) =
            key_service::validate_api_key(db, &old.raw_key)
                .await
                .unwrap();
        let mut input = engine::parse_turn(br#"{"text":"next"}"#).unwrap();
        input.conversation_id = Some(row.id.clone());
        let next = Box::pin(engine::claim_turn(
            db,
            &owner,
            &input,
            &state.encryption_keys,
            None,
            None,
        ))
        .await
        .unwrap();
        assert_eq!(next.credential.api_key_id, old.api_key_id);
        assert!(next.credential.raw_key != old.raw_key);
        assert!(next.conversation.stopped_window.is_none());
        let committed = engine::get(db, &owner, &row.id).await.unwrap();
        assert!(committed.stopped_window.is_none());
        assert!(committed.credential_version_floor() > in_flight.thread_key_version());
        let mut session = db.client().start_session().await.unwrap();
        session.start_transaction().await.unwrap();
        assert!(matches!(
            Box::pin(crate::services::assistant_acknowledgement_service::fence(
                db,
                in_flight.assistant_chat.as_deref().unwrap(),
                &mut session
            ))
            .await,
            Err(AppError::Unauthorized(_))
        ));
        session.abort_transaction().await.unwrap();
        assert!(matches!(
            Box::pin(crate::handlers::mcp::get_mcp_config(
                axum::extract::State(state.clone()),
                in_flight
            ))
            .await,
            Err(AppError::Unauthorized(_))
        ));
        let (_, successor, _) = key_service::validate_api_key(db, &next.credential.raw_key)
            .await
            .unwrap();
        let successor_auth = Box::pin(crate::mw::auth::api_key_auth_user(
            db, &successor, None, None, None,
        ))
        .await
        .unwrap();
        assert_eq!(
            successor_auth.assistant_chat.as_ref().unwrap().turn_id,
            committed
                .active_turn
                .as_ref()
                .map(|turn| turn.turn_id.clone())
        );
        let config = Box::pin(crate::handlers::mcp::get_mcp_config(
            axum::extract::State(state.clone()),
            successor_auth,
        ))
        .await
        .unwrap();
        assert_eq!(config.user_id, owner);
        assert!(matches!(
            super::super::assistant_acknowledgement_service::chat_for_authenticated_key(
                db,
                &authenticated_before_admission,
                None
            )
            .await,
            Err(AppError::Unauthorized(_))
        ));
        assert_eq!(
            thread_mcp(&state, &old.raw_key, tool_request)
                .await
                .status(),
            axum::http::StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            watch_initialize(&state, &old.raw_key).await.status(),
            axum::http::StatusCode::UNAUTHORIZED
        );
        assert!(next.conversation.nyxagent_session_id.is_none());
        assert_eq!(
            next.conversation.context_reset_reason.as_deref(),
            Some("credential_replaced")
        );
        assert!(matches!(
            key_service::validate_api_key(db, &old.raw_key).await,
            Err(AppError::Unauthorized(_))
        ));
        assert!(
            key_service::validate_api_key(db, &next.credential.raw_key)
                .await
                .is_ok()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn committed_driver_keeps_its_admitted_credential_across_rotation() {
        let (state, owner, _) = fixture("nyxa_committed_driver_credential").await;
        let db = &state.db;
        let start = engine::parse_turn(br#"{"text":"hello"}"#).unwrap();
        let claim = Box::pin(engine::claim_turn(
            db,
            &owner,
            &start,
            &state.encryption_keys,
            None,
            None,
        ))
        .await
        .unwrap();
        validate_claimed(db, &claim.conversation, &claim.credential)
            .await
            .unwrap();
        let successor = key_service::rotate_api_key(
            db,
            &state.encryption_keys,
            &owner,
            &claim.credential.api_key_id,
        )
        .await
        .unwrap();
        assert!(
            validate_claimed(db, &claim.conversation, &claim.credential)
                .await
                .is_err()
        );
        assert!(matches!(
            replace_for_turn(
                db,
                &state.encryption_keys,
                &claim.conversation,
                &claim.credential
            )
            .await,
            Err(AppError::AssistantTurnRequired)
        ));
        let retained =
            load_for_conversation(db, &state.encryption_keys, &owner, &claim.conversation.id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(retained.api_key_id, successor.id);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn committed_credential_check_keeps_the_reload_command_budget() {
        use mongodb::event::{EventHandler, command::CommandEvent};
        use std::sync::{Arc, Mutex};

        let commands = Arc::new(Mutex::new(Vec::new()));
        let capture = commands.clone();
        let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
            "nyxa_claimed_key_cost",
            EventHandler::callback(move |event| {
                if let CommandEvent::Started(event) = event {
                    capture.lock().unwrap().push(event.command_name);
                }
            }),
        )
        .await;
        let owner = Uuid::new_v4().to_string();
        db.collection(USERS)
            .insert_one(test_user(&owner, UserType::Person))
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let start = engine::parse_turn(br#"{"text":"hello"}"#).unwrap();
        let claim = Box::pin(engine::claim_turn(
            &db,
            &owner,
            &start,
            &state.encryption_keys,
            None,
            None,
        ))
        .await
        .unwrap();
        commands.lock().unwrap().clear();
        load_for_conversation(&db, &state.encryption_keys, &owner, &claim.conversation.id)
            .await
            .unwrap()
            .unwrap();
        let reload = std::mem::take(&mut *commands.lock().unwrap());
        validate_claimed(&db, &claim.conversation, &claim.credential)
            .await
            .unwrap();
        let claimed = std::mem::take(&mut *commands.lock().unwrap());
        assert_eq!(reload, ["find", "find", "find"]);
        assert_eq!(claimed, reload);
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn credential_recovery_requires_the_running_turn_and_its_exact_secret() {
        let (state, owner, row) = fixture("nyxa_recover_live_secret").await;
        let db = &state.db;
        let mut credential = load_for_conversation(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap()
            .unwrap();
        let original = std::mem::replace(
            &mut credential.raw_key,
            Zeroizing::new(Uuid::new_v4().to_string()),
        );
        assert!(matches!(
            replace_for_turn(db, &state.encryption_keys, &row, &credential).await,
            Err(AppError::AssistantTurnRequired)
        ));
        credential.raw_key = original;
        engine::request_stop(db, &owner, &row.id).await.unwrap();
        assert!(matches!(
            replace_for_turn(db, &state.encryption_keys, &row, &credential).await,
            Err(AppError::AssistantTurnRequired)
        ));
        let retained = load_for_conversation(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.api_key_id, credential.api_key_id);
        assert!(retained.raw_key.as_str() == credential.raw_key.as_str());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn nonordinary_key_cannot_be_loaded_converged_replaced_or_adopted() {
        let (state, owner, row) = fixture("nyxa_nonordinary_credentials").await;
        let db = &state.db;
        let keys = db.collection::<bson::Document>(KEYS);
        let credentials = db.collection::<AssistantAgentCredential>(CREDENTIALS);
        let before = credentials
            .find_one(doc! {"conversation_id": &row.id})
            .await
            .unwrap()
            .unwrap();
        for purpose in [
            "public_nyxbot",
            "scheduled_invocation",
            "permission_bound",
            "unknown",
        ] {
            keys.update_one(
                doc! {"_id": &row.credential_api_key_id},
                doc! {"$set": {"purpose": purpose}},
            )
            .await
            .unwrap();
            assert!(
                load_for_conversation(db, &state.encryption_keys, &owner, &row.id)
                    .await
                    .is_err()
            );
            assert!(
                load_or_provision(db, &state.encryption_keys, &owner, &row.id)
                    .await
                    .is_err()
            );
            assert!(
                replace(
                    db,
                    &state.encryption_keys,
                    &owner,
                    &row.id,
                    &row.credential_api_key_id
                )
                .await
                .is_err()
            );
            let mut session = db.client().start_session().await.unwrap();
            session.start_transaction().await.unwrap();
            assert!(
                apply_authority(
                    db,
                    &owner,
                    &row.credential_api_key_id,
                    &KeyAuthority::Orchestrator,
                    &mut session
                )
                .await
                .is_err()
            );
            assert!(
                adopt_rotated_key(
                    db,
                    &state.encryption_keys,
                    &owner,
                    &row.credential_api_key_id,
                    &row.credential_api_key_id,
                    "unusable-successor",
                    &mut session
                )
                .await
                .is_err()
            );
            session.abort_transaction().await.unwrap();
            let key = keys
                .find_one(doc! {"_id": &row.credential_api_key_id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(key.get_str("purpose").unwrap(), purpose);
            assert!(key.get_bool("is_active").unwrap());
            assert_eq!(
                keys.count_documents(doc! {"user_id": &owner})
                    .await
                    .unwrap(),
                1
            );
            let after = credentials
                .find_one(doc! {"conversation_id": &row.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after.api_key_id, before.api_key_id);
            assert_eq!(after.key_ciphertext, before.key_ciphertext);
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn foreign_restricted_pointer_cannot_be_recovered_as_an_owner_key() {
        let (state, owner, row) = fixture("nyxa_foreign_public_credential").await;
        let db = &state.db;
        let keys = db.collection::<bson::Document>(KEYS);
        let mut foreign = keys
            .find_one(doc! {"_id": &row.credential_api_key_id})
            .await
            .unwrap()
            .unwrap();
        foreign.insert("_id", "foreign-restricted-key");
        foreign.insert("user_id", "sponsor-owner");
        foreign.insert("purpose", "public_nyxbot");
        keys.insert_one(foreign).await.unwrap();
        db.collection::<bson::Document>(CREDENTIALS)
            .update_one(
                doc! {"conversation_id": &row.id},
                doc! {"$set": {"api_key_id": "foreign-restricted-key"}},
            )
            .await
            .unwrap();
        db.collection::<bson::Document>(CONVERSATIONS)
            .update_one(
                doc! {"_id": &row.id},
                doc! {"$set": {"credential_api_key_id": "foreign-restricted-key"}},
            )
            .await
            .unwrap();
        assert!(
            load_for_conversation(db, &state.encryption_keys, &owner, &row.id)
                .await
                .is_err()
        );
        assert!(
            load_or_provision(db, &state.encryption_keys, &owner, &row.id)
                .await
                .is_err()
        );
        assert!(
            replace(
                db,
                &state.encryption_keys,
                &owner,
                &row.id,
                "foreign-restricted-key"
            )
            .await
            .is_err()
        );
        assert_eq!(keys.count_documents(doc! {}).await.unwrap(), 2);
        let foreign = keys
            .find_one(doc! {"_id": "foreign-restricted-key"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(foreign.get_str("purpose").unwrap(), "public_nyxbot");
        assert!(foreign.get_bool("is_active").unwrap());
        let stored = db
            .collection::<AssistantAgentCredential>(CREDENTIALS)
            .find_one(doc! {"conversation_id": &row.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.api_key_id, "foreign-restricted-key");
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn replacement_authority_failure_rolls_back_key_revocation() {
        let (state, owner, row) = fixture("nyxa_replace_authority_rollback").await;
        let db = &state.db;
        db.collection::<bson::Document>(AGENTS)
            .update_one(
                doc! {"_id": &row.agent_id},
                doc! {"$set": {"destroyed_at": bson::DateTime::now()}},
            )
            .await
            .unwrap();
        assert!(
            replace(
                db,
                &state.encryption_keys,
                &owner,
                &row.id,
                &row.credential_api_key_id
            )
            .await
            .is_err()
        );
        let key = db
            .collection::<ApiKey>(KEYS)
            .find_one(doc! {"_id": &row.credential_api_key_id})
            .await
            .unwrap()
            .unwrap();
        assert!(key.is_active);
        let stored = db
            .collection::<AssistantAgentCredential>(CREDENTIALS)
            .find_one(doc! {"conversation_id": &row.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.api_key_id, key.id);
        assert!(
            load_for_conversation(db, &state.encryption_keys, &owner, &row.id)
                .await
                .unwrap()
                .is_some()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_provisioning_is_stable_encrypted_and_scoped_for_mcp_and_llm() {
        let (state, owner, row) = fixture("nyxa_credentials").await;
        let db = &state.db;
        let (a, b) = tokio::join!(
            load_or_provision(db, &state.encryption_keys, &owner, &row.id),
            load_or_provision(db, &state.encryption_keys, &owner, &row.id),
        );
        let a = a.unwrap();
        let b = b.unwrap();
        assert_eq!(a.api_key_id, b.api_key_id);
        assert_eq!(a.raw_key.as_str(), b.raw_key.as_str());
        assert!(a.raw_key.starts_with("nyxid_ag_"));
        let stored = db
            .collection::<AssistantAgentCredential>(CREDENTIALS)
            .find_one(doc! {"conversation_id": &row.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.user_id, owner);
        assert_ne!(stored.key_ciphertext, a.raw_key.as_bytes());
        assert_eq!(
            super::super::assistant_record_service::decrypt_credential(
                &state.encryption_keys,
                &stored
            )
            .await
            .unwrap()
            .as_bytes(),
            a.raw_key.as_bytes()
        );
        assert!(!format!("{stored:?} {a:?}").contains(a.raw_key.as_str()));
        assert!(!format!("{stored:?} {a:?}").contains(&a.api_key_id));
        let bson = bson::to_document(&stored).unwrap();
        assert!(matches!(
            bson.get("created_at"),
            Some(bson::Bson::DateTime(_))
        ));
        assert!(matches!(
            bson.get("last_used_at"),
            Some(bson::Bson::DateTime(_))
        ));
        assert!(matches!(
            bson.get("key_ciphertext"),
            Some(bson::Bson::Binary(_))
        ));
        let key = key_service::get_api_key(db, &owner, &a.api_key_id)
            .await
            .unwrap();
        assert_eq!(key.key_hash, hash_token(&a.raw_key));
        assert_eq!(key.platform.as_deref(), Some(ASSISTANT_PLATFORM));
        assert_eq!(key.name, format!("NyxID Assistant chat {}", &row.id[5..13]));
        // New chats are NyxBot orchestrators: Full access.
        assert!(key.allow_all_services && key.allow_all_nodes && key.allow_auto_connected_services);
        assert!(key.allowed_service_ids.is_empty() && key.allowed_node_ids.is_empty());
        assert!(key.expires_at.is_none());
        assert_eq!(key.scopes, format!("proxy {ASSISTANT_ACCOUNT_SCOPE}"));
        assert!(crate::mw::auth::scope_allows_rest_proxy(&key.scopes));
        assert!(crate::mw::auth::scope_allows_llm_proxy(&key.scopes));
        let second = new_chat(&state, &owner).await;
        assert_ne!(second.credential_api_key_id, a.api_key_id);
        assert_eq!(
            db.collection::<ApiKey>(KEYS)
                .count_documents(doc! {"user_id": &owner})
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            db.collection::<AssistantAgentCredential>(CREDENTIALS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            2
        );
        assert!(
            load_for_conversation(db, &state.encryption_keys, "other", &row.id)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn unchanged_turn_authority_preserves_security_fence_but_changes_invalidate() {
        let (state, owner, row) = fixture("nyxa_authority_noop").await;
        let db = &state.db;
        let original = key_service::get_api_key(db, &owner, &row.credential_api_key_id)
            .await
            .unwrap();
        let fence = |id: String| async move {
            db.collection::<bson::Document>(KEYS)
                .find_one(doc! {"_id": id})
                .await
                .unwrap()
                .unwrap()
                .get_i64("machine_external_fence")
                .unwrap_or(0)
        };
        let original_fence = fence(row.credential_api_key_id.clone()).await;
        load_or_provision(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap();
        let same = key_service::get_api_key(db, &owner, &row.credential_api_key_id)
            .await
            .unwrap();
        assert_eq!(
            fence(row.credential_api_key_id.clone()).await,
            original_fence
        );
        assert!(same.state_version > original.state_version);

        mutations::update_one(
            db,
            doc! {"_id": &row.credential_api_key_id},
            doc! {"$set": {"allow_all_services": false}},
            None,
        )
        .await
        .unwrap();
        let changed_fence = fence(row.credential_api_key_id.clone()).await;
        assert!(changed_fence > original_fence);
        load_or_provision(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap();
        let restored = key_service::get_api_key(db, &owner, &row.credential_api_key_id)
            .await
            .unwrap();
        assert!(restored.allow_all_services);
        assert!(fence(row.credential_api_key_id.clone()).await > changed_fence);
    }

    #[tokio::test]
    async fn existing_conversation_keys_converge_to_their_role_authority() {
        let (state, owner, row) = fixture("nyxa_restore_nodes").await;
        let db = &state.db;
        db.collection::<ApiKey>(KEYS)
            .update_one(
                doc! {"_id": &row.credential_api_key_id},
                doc! {"$set": {"allow_all_nodes": false, "allow_all_services": false,
                "scopes": "proxy"}},
            )
            .await
            .unwrap();
        let credential = load_or_provision(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap();
        assert_eq!(credential.api_key_id, row.credential_api_key_id);
        assert!(!credential.newly_provisioned);
        let key = key_service::get_api_key(db, &owner, &credential.api_key_id)
            .await
            .unwrap();
        assert!(key.allow_all_nodes && key.allow_all_services);
        assert_eq!(key.scopes, format!("proxy {ASSISTANT_ACCOUNT_SCOPE}"));
        // A subagent's key never widens beyond its recorded grants.
        let (_, subagent) = crate::services::assistant_team_service::create_specialist(
            db,
            &state.encryption_keys,
            &owner,
            crate::services::assistant_team_service::CreateRequest {
                machines: None,
                logins: None,
                name: "reader".into(),
                description: "Read things".into(),
                display_name: None,
                persona: None,
                voice_instructions: None,
                targets: Default::default(),
                account_read: false,
                specialty: None,
                created_by: "user",
            },
        )
        .await
        .unwrap()
        .unwrap();
        mutations::update_one(
            db,
            doc! {"_id": &subagent.credential_api_key_id},
            doc! {"$set": {"allow_all_services": true, "scopes": "proxy assistant:account"}},
            None,
        )
        .await
        .unwrap();
        let credential = load_or_provision(db, &state.encryption_keys, &owner, &subagent.id)
            .await
            .unwrap();
        let key = key_service::get_api_key(db, &owner, &credential.api_key_id)
            .await
            .unwrap();
        assert!(!key.allow_all_services && !key.allow_auto_connected_services);
        assert!(key.allow_all_nodes && key.allowed_service_ids.is_empty());
        assert_eq!(key.scopes, "proxy");
    }

    #[tokio::test]
    async fn revoke_expire_and_hash_change_remove_ciphertext_and_rebind() {
        let (state, owner, row) = fixture("nyxa_key_lifecycle").await;
        let db = &state.db;
        let mut credential = load_for_conversation(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap()
            .unwrap();
        let other = new_chat(&state, &owner).await;
        for action in ["revoke", "expire", "hash", "missing"] {
            db.collection::<AssistantConversation>(CONVERSATIONS).update_one(doc! {"_id": &row.id},
                doc! {"$set": {"credential_api_key_id": &credential.api_key_id, "nyxagent_session_id": "old-session"}}).await.unwrap();
            match action {
                "revoke" => key_service::delete_api_key(db, &owner, &credential.api_key_id)
                    .await
                    .unwrap(),
                "expire" => {
                    db.collection::<ApiKey>(KEYS)
                        .update_one(
                            doc! {"_id": &credential.api_key_id},
                            doc! {"$set": {"expires_at": bson::DateTime::from_millis(0)}},
                        )
                        .await
                        .unwrap();
                }
                "hash" => {
                    db.collection::<ApiKey>(KEYS)
                        .update_one(
                            doc! {"_id": &credential.api_key_id},
                            doc! {"$set": {"key_hash": "different"}},
                        )
                        .await
                        .unwrap();
                }
                _ => {
                    db.collection::<ApiKey>(KEYS)
                        .delete_one(doc! {"_id": &credential.api_key_id})
                        .await
                        .unwrap();
                }
            }
            let replacement = load_or_provision(db, &state.encryption_keys, &owner, &row.id)
                .await
                .unwrap();
            assert_ne!(replacement.api_key_id, credential.api_key_id, "{action}");
            let saved = engine::get(db, &owner, &row.id).await.unwrap();
            assert!(saved.nyxagent_session_id.is_none(), "{action}");
            assert_eq!(
                saved.context_reset_reason.as_deref(),
                Some("credential_replaced")
            );
            let key = key_service::get_api_key(db, &owner, &replacement.api_key_id)
                .await
                .unwrap();
            assert!(key.allowed_service_ids.is_empty());
            assert!(key.allow_all_nodes && key.allow_all_services);
            assert_eq!(key.scopes, format!("proxy {ASSISTANT_ACCOUNT_SCOPE}"));
            assert_eq!(
                load_for_conversation(db, &state.encryption_keys, &owner, &other.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .api_key_id,
                other.credential_api_key_id
            );
            credential = replacement;
        }
    }

    #[tokio::test]
    async fn account_disable_and_delete_remove_assistant_ciphertext() {
        let (state, owner, row) = fixture("nyxa_owner_cleanup").await;
        let db = &state.db;
        let other = new_chat(&state, &owner).await;
        crate::services::admin_user_service::set_user_active(db, "admin", &owner, false)
            .await
            .unwrap();
        assert!(!exists(db, &owner).await.unwrap());
        for row in [&row, &other] {
            assert_eq!(
                engine::get(db, &owner, &row.id)
                    .await
                    .unwrap()
                    .context_reset_reason
                    .as_deref(),
                Some("credential_replaced")
            );
        }
        crate::services::admin_user_service::set_user_active(db, "admin", &owner, true)
            .await
            .unwrap();
        load_or_provision(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap();
        crate::test_utils::accept_and_process_admin_erasure(db, "admin", &owner)
            .await
            .unwrap();
        for collection in [
            CREDENTIALS,
            CONVERSATIONS,
            crate::models::assistant_message::COLLECTION_NAME,
            crate::models::assistant_acknowledgement::COLLECTION_NAME,
        ] {
            assert_eq!(
                db.collection::<bson::Document>(collection)
                    .count_documents(doc! {"user_id": &owner})
                    .await
                    .unwrap(),
                0
            );
        }
    }

    #[tokio::test]
    async fn rotation_adopts_the_successor_without_minting_or_disclosing_another_key() {
        let (state, owner, row) = fixture("nyxa_rotation").await;
        let db = &state.db;
        let old = load_for_conversation(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap()
            .unwrap();
        db.collection::<AssistantConversation>(CONVERSATIONS)
            .update_one(
                doc! {"_id": &row.id},
                doc! {"$set": {"nyxagent_session_id": "old"}},
            )
            .await
            .unwrap();
        // Prior acknowledgements must not survive a credential generation change.
        mutations::update_one(
            db,
            doc! {"_id": &old.api_key_id},
            doc! {"$set": {"scopes": "proxy assistant:account", "allow_all_nodes": true}},
            None,
        )
        .await
        .unwrap();
        let successor =
            key_service::rotate_api_key(db, &state.encryption_keys, &owner, &old.api_key_id)
                .await
                .unwrap();
        assert!(successor.full_key.is_empty());
        let current = load_or_provision(db, &state.encryption_keys, &owner, &row.id)
            .await
            .unwrap();
        assert_eq!(current.api_key_id, successor.id);
        assert_ne!(current.raw_key.as_str(), old.raw_key.as_str());
        let key = key_service::get_api_key(db, &owner, &successor.id)
            .await
            .unwrap();
        assert_eq!(key.key_hash, hash_token(&current.raw_key));
        assert_eq!(key.scopes, format!("proxy {ASSISTANT_ACCOUNT_SCOPE}"));
        assert!(key.allow_all_nodes && key.allow_all_services);
        assert!(key.allowed_service_ids.is_empty());
        assert_eq!(
            db.collection::<ApiKey>(KEYS)
                .count_documents(doc! {"user_id": &owner})
                .await
                .unwrap(),
            2
        );
        assert_eq!(
            db.collection::<ApiKey>(KEYS)
                .count_documents(doc! {"user_id": &owner, "is_active": true})
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.collection::<AssistantAgentCredential>(CREDENTIALS)
                .count_documents(doc! {"user_id": &owner})
                .await
                .unwrap(),
            1
        );
        let saved = engine::get(db, &owner, &row.id).await.unwrap();
        assert!(saved.nyxagent_session_id.is_none());
        assert_eq!(
            saved.context_reset_reason.as_deref(),
            Some("credential_replaced")
        );
    }

    #[tokio::test]
    async fn live_provision_rotate_and_read_support_staging_then_strict_contextual_storage() {
        for staged in [true, false] {
            let (mut state, owner, _) = fixture("assistant_credential_cutover").await;
            let mut keys = crate::test_utils::test_encryption_keys();
            keys.set_contextual_record_writes(!staged);
            state.encryption_keys = std::sync::Arc::new(keys);
            let thread = new_chat(&state, &owner).await;
            let before =
                load_for_conversation(&state.db, &state.encryption_keys, &owner, &thread.id)
                    .await
                    .unwrap()
                    .unwrap();
            let raw = state
                .db
                .collection::<bson::Document>(CREDENTIALS)
                .find_one(doc! {"conversation_id":&thread.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                super::super::record_field_service::stored_versions(&raw)
                    .unwrap()
                    .contains_key("key_ciphertext"),
                !staged
            );
            // Migration is enabled only after the reader-compatible writer
            // cutover. Keep the initial staged write/read assertion above.
            let mut migration_keys = crate::test_utils::test_encryption_keys();
            migration_keys.set_contextual_record_writes(true);
            super::super::assistant_record_service::migrate_credential_snapshot(
                &state.db,
                &migration_keys,
                &raw,
            )
            .await
            .unwrap();
            let mut strict = crate::test_utils::test_encryption_keys();
            strict.set_contextual_record_writes(true);
            strict.set_allow_legacy_record_reads(false);
            state.encryption_keys = std::sync::Arc::new(strict);
            let current =
                load_for_conversation(&state.db, &state.encryption_keys, &owner, &thread.id)
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(before.raw_key.as_str(), current.raw_key.as_str());
            let successor = key_service::rotate_api_key(
                &state.db,
                &state.encryption_keys,
                &owner,
                &before.api_key_id,
            )
            .await
            .unwrap();
            assert!(successor.full_key.is_empty());
            let rotated = load_or_provision(&state.db, &state.encryption_keys, &owner, &thread.id)
                .await
                .unwrap();
            assert_eq!(rotated.api_key_id, successor.id);
            assert_ne!(rotated.raw_key.as_str(), before.raw_key.as_str());
            for key_id in [&before.api_key_id, &successor.id] {
                let key = state
                    .db
                    .collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME)
                    .find_one(doc! {"_id": key_id, "user_id": &owner})
                    .projection(doc! {"assistant_usage": 1})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(key.get_bool("assistant_usage"), Ok(true));
            }
            let raw = state
                .db
                .collection::<bson::Document>(CREDENTIALS)
                .find_one(doc! {"conversation_id":&thread.id})
                .await
                .unwrap()
                .unwrap();
            super::super::assistant_record_service::verify_current_credential(
                &state.db,
                &state.encryption_keys,
                &raw,
            )
            .await
            .unwrap();
            state.db.drop().await.unwrap();
        }
    }

    #[tokio::test]
    async fn models_prefer_home_and_skip_hidden_or_foreign_threads_without_provisioning() {
        let (state, owner, first) = fixture("nyxa_metadata_private").await;
        let db = &state.db;
        let second = new_chat(&state, &owner).await;
        db.collection::<AssistantAgentCredential>(CREDENTIALS).update_one(
            doc! {"conversation_id": &second.id},
            doc! {"$set": {"last_used_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::seconds(1))}},
        ).await.unwrap();
        // The home wins even though another ordinary thread was used later.
        assert_eq!(
            load_existing(db, &state.encryption_keys, &owner)
                .await
                .unwrap()
                .unwrap()
                .api_key_id,
            first.credential_api_key_id
        );
        db.collection::<AssistantAgent>(AGENTS)
            .update_one(
                doc! {"_id": &first.agent_id},
                doc! {"$set": {"home_conversation_id": null}},
            )
            .await
            .unwrap();
        assert_eq!(
            load_existing(db, &state.encryption_keys, &owner)
                .await
                .unwrap()
                .unwrap()
                .api_key_id,
            second.credential_api_key_id
        );

        // The credential marker alone is sufficient, including rolling rows.
        db.collection::<AssistantAgentCredential>(CREDENTIALS)
            .update_one(
                doc! {"conversation_id": &second.id},
                doc! {"$set": {"collaboration": true}},
            )
            .await
            .unwrap();
        assert_eq!(
            load_existing(db, &state.encryption_keys, &owner)
                .await
                .unwrap()
                .unwrap()
                .api_key_id,
            first.credential_api_key_id
        );
        db.collection::<AssistantAgentCredential>(CREDENTIALS)
            .update_one(
                doc! {"conversation_id": &second.id},
                doc! {"$unset": {"collaboration": ""}},
            )
            .await
            .unwrap();
        let original = db
            .collection::<bson::Document>(CONVERSATIONS)
            .find_one(doc! {"_id": &second.id})
            .await
            .unwrap()
            .unwrap();
        for hidden in [
            doc! {"group_id": "crew"},
            doc! {"group_id": "org-group", "agent_owner_id": "org"},
            doc! {"collaboration": {"version": 1}},
            doc! {"shared_agent_thread": true},
            doc! {"agent_owner_id": "someone-else"},
            doc! {"guest_turn": true},
            doc! {"guest_model_setup": true},
            doc! {"automation_thread": true},
            doc! {"voice_parent_conversation_id": "call"},
            doc! {"platform_thread": {"platform": "telegram"}},
            doc! {"channel": {"bot_id": "bot"}},
            doc! {"active_turn.stop_requested": true},
            doc! {"agent_id": "missing-agent"},
            doc! {"credential_api_key_id": "replaced-key"},
        ] {
            db.collection::<bson::Document>(CONVERSATIONS)
                .update_one(doc! {"_id": &second.id}, doc! {"$set": hidden.clone()})
                .await
                .unwrap();
            assert_eq!(
                load_existing(db, &state.encryption_keys, &owner)
                    .await
                    .unwrap()
                    .unwrap()
                    .api_key_id,
                first.credential_api_key_id,
                "hidden lane: {hidden:?}"
            );
            db.collection::<bson::Document>(CONVERSATIONS)
                .replace_one(doc! {"_id": &second.id}, original.clone())
                .await
                .unwrap();
        }
        // An invocation can run in an ordinary home. Its persistent turn gate
        // does not prohibit metadata discovery after that invocation settles.
        db.collection::<bson::Document>(CONVERSATIONS)
            .update_one(
                doc! {"_id": &second.id},
                doc! {"$set": {"invocation_controlled": true, "active_turn": null}},
            )
            .await
            .unwrap();
        assert_eq!(
            load_existing(db, &state.encryption_keys, &owner)
                .await
                .unwrap()
                .unwrap()
                .api_key_id,
            second.credential_api_key_id
        );
        // Legacy rows without agent markers remain eligible.
        db.collection::<bson::Document>(CONVERSATIONS)
            .update_one(doc! {"_id": &second.id}, doc! {"$unset": {"agent_id": ""}})
            .await
            .unwrap();
        assert_eq!(
            load_existing(db, &state.encryption_keys, &owner)
                .await
                .unwrap()
                .unwrap()
                .api_key_id,
            second.credential_api_key_id
        );
        db.collection::<bson::Document>(CONVERSATIONS)
            .replace_one(doc! {"_id": &second.id}, original)
            .await
            .unwrap();
        // Ownership and destruction are checked on the live agent too, even
        // when the thread's denormalized markers are missing.
        for change in [
            doc! {"user_id": "foreign-owner"},
            doc! {"destroyed_at": bson::DateTime::now()},
        ] {
            db.collection::<AssistantAgent>(AGENTS)
                .update_one(doc! {"_id": &first.agent_id}, doc! {"$set": change})
                .await
                .unwrap();
            assert!(
                load_existing(db, &state.encryption_keys, &owner)
                    .await
                    .unwrap()
                    .is_none()
            );
            db.collection::<AssistantAgent>(AGENTS)
                .update_one(
                    doc! {"_id": &first.agent_id},
                    doc! {"$set": {"user_id": &owner, "destroyed_at": null}},
                )
                .await
                .unwrap();
        }
        db.collection::<bson::Document>(CONVERSATIONS)
            .update_many(
                doc! {"user_id": &owner},
                vec![doc! {"$set": {"group_id": {"$concat": ["crew-", "$_id"]}}}],
            )
            .await
            .unwrap();
        assert!(
            load_existing(db, &state.encryption_keys, &owner)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.collection::<ApiKey>(KEYS)
                .count_documents(doc! {"user_id": &owner})
                .await
                .unwrap(),
            2
        );
        // Group-specific credential loading is unchanged.
        assert!(
            load_for_conversation(db, &state.encryption_keys, &owner, &second.id)
                .await
                .unwrap()
                .is_some()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn models_select_latest_valid_credential_and_conversation_delete_revokes_only_its_key() {
        let (state, owner, first) = fixture("nyxa_latest_delete").await;
        let db = &state.db;
        let second = new_chat(&state, &owner).await;
        // Exercise the recency fallback when no home is selected.
        db.collection::<AssistantAgent>(AGENTS)
            .update_one(
                doc! {"_id": &first.agent_id},
                doc! {"$set": {"home_conversation_id": null}},
            )
            .await
            .unwrap();
        db.collection::<AssistantAgentCredential>(CREDENTIALS).update_one(doc! {"conversation_id": &second.id},
            doc! {"$set": {"last_used_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::seconds(1))}}).await.unwrap();
        assert_eq!(
            load_existing(db, &state.encryption_keys, &owner)
                .await
                .unwrap()
                .unwrap()
                .api_key_id,
            second.credential_api_key_id
        );
        db.collection::<ApiKey>(KEYS)
            .update_one(
                doc! {"_id": &second.credential_api_key_id},
                doc! {"$set": {"expires_at": bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        assert_eq!(
            load_existing(db, &state.encryption_keys, &owner)
                .await
                .unwrap()
                .unwrap()
                .api_key_id,
            first.credential_api_key_id
        );
        db.collection::<AssistantConversation>(CONVERSATIONS)
            .update_one(
                doc! {"_id": &first.id},
                doc! {"$set": {"active_turn": bson::Bson::Null}},
            )
            .await
            .unwrap();
        engine::delete(db, &owner, &first.id).await.unwrap();
        assert!(
            key_service::get_api_key(db, &owner, &first.credential_api_key_id)
                .await
                .is_err()
        );
        assert!(
            load_for_conversation(db, &state.encryption_keys, &owner, &first.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(engine::get(db, &owner, &second.id).await.is_ok());
    }
}

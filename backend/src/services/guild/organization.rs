//! Organization authority exists only for an admitted workspace execution.
//! No membership, channel identity or ordinary API key can construct a payer.
pub(crate) mod model;
pub(crate) mod skills;
use super::{asks, registration, worker};
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_agent::{self, AssistantAgent},
        assistant_conversation::{self, AssistantConversation},
        guild_answer::{self, Job},
        guild_run::{self, Run},
        guild_share::{self, OwnerKind, Share},
        usage_meter::WorkspaceUsage,
        user_service::UserService,
    },
    services::{feature_flag_service as flags, org_agent_service::RequestAccess},
};
use mongodb::{
    Database,
    bson::{Document, doc},
};
use std::sync::Arc;

// Database-only callback paths must agree with the validated configuration
// of this replica. The process has exactly one immutable workspace runtime.
static RUNTIME: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub(super) fn configure(runtime: &str) {
    let _ = RUNTIME.set(runtime.to_owned());
}

pub(super) async fn ready(db: &Database, runtime: &str) -> AppResult<bool> {
    let configured = RUNTIME.get().is_some_and(|id| id == runtime);
    #[cfg(test)]
    let configured = configured || registration::TEST_READY.try_with(|_| ()).is_ok();
    if !configured || runtime.is_empty() {
        return Ok(false);
    }
    for capability in [
        super::ORG_STORAGE_READINESS,
        super::ORG_EXECUTION_READINESS,
        super::ORG_CONSENT_READINESS,
    ] {
        if !registration::capability_ready(db, capability).await? {
            return Ok(false);
        }
    }
    registration::ready(db).await
}

fn denied() -> AppError {
    AppError::AssistantTurnRequired
}

pub(super) fn select(kind: OwnerKind, filter: &mut Document) {
    if kind.is_person() {
        filter.insert("organization", bson::Bson::Null);
    } else {
        filter.extend(doc! {"organization.requires_confirmation":false,"member_id":""});
    }
}

// The publication records this selection. Changes to bindings or operation
// scopes require fresh approval. Membership and private notes are irrelevant.
pub(super) fn grant_digest(agent: &AssistantAgent) -> AppResult<String> {
    let approved = serde_json::to_string(&(
        &agent.grants.service_ids,
        &agent.grants.platform_service_ids,
        &agent.operation_scopes,
        &agent.model,
        &agent.model_choice,
        &agent.owner_model_route,
    ))
    .map_err(|_| denied())?;
    Ok(super::routing::digest(&approved))
}

pub(super) fn runtime() -> Option<&'static str> {
    RUNTIME.get().map(String::as_str)
}

pub(crate) async fn enabled(db: &Database, owner: &str, runtime: &str) -> AppResult<bool> {
    Ok(ready(db, runtime).await? && features(db, owner).await?.is_some())
}

// None withdraws this organization. A missing model feature only delays
// specialists using it, without withdrawing their publication.
async fn features(db: &Database, owner: &str) -> AppResult<Option<Vec<String>>> {
    if db.collection::<Document>("users")
        .find_one(doc!{"_id":owner,"user_type":"org","is_active":true,"credit_funding_deleting":{"$ne":true}})
        .projection(doc!{"_id":1}).await?.is_none() {
        return Ok(None);
    }
    let features = flags::resolve_enabled_features(
        db,
        owner,
        "",
        crate::models::org_membership::OrgRole::Member,
    )
    .await?;
    Ok([
        flags::WORKSPACE_ORG_AGENTS_FLAG_KEY,
        "assistant:org-agents",
        flags::NYXAGENT_ENGINE_FLAG_KEY,
    ]
    .iter()
    .all(|k| features.iter().any(|f| f == k))
    .then_some(features))
}

pub(super) enum Publication {
    Available(Box<AssistantAgent>),
    Withdrawn,
    Deferred,
    Confirmation,
}

pub(super) async fn publication(db: &Database, share: &Share) -> AppResult<Publication> {
    use Publication::*;
    let Some(choice) = share.organization.as_ref() else {
        return Ok(Withdrawn);
    };
    if !share.desired
        || !share.member_id.is_empty()
        || share.generation <= 0
        || choice
            .publication_id
            .as_deref()
            .is_none_or(|id| uuid::Uuid::parse_str(id).is_err())
    {
        return Ok(Withdrawn);
    }
    let Some(features) = features(db, &share.user_id).await? else {
        return Ok(Withdrawn);
    };
    if !ready(db, &share.runtime_id).await? {
        return Ok(Deferred);
    }
    let Some(mut agent)=db.collection::<AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .find_one(doc!{"_id":&share.agent_id,"user_id":&share.user_id,"kind":"specialist","destroyed_at":null}).await? else {return Ok(Withdrawn)};
    if choice.requires_confirmation
        || choice.grant_digest.as_deref() != Some(&grant_digest(&agent)?)
        || choice.model_route.is_none()
    {
        return Ok(Confirmation);
    }
    let Ok(profile) = model::profile(db, &agent).await else {
        return Ok(Deferred);
    };
    if profile.starts_with("nyxid/")
        && !features
            .iter()
            .any(|f| f == crate::services::platform_model_service::FLAG)
    {
        return Ok(Deferred);
    }
    let automatic = model::automatic(&agent);
    let approved = choice.model_route.as_ref();
    match Box::pin(model::resolve_profile(db, &agent, profile.clone())).await {
        Ok(current) if model::matches_choice(automatic, approved, current.as_ref()) => {}
        // A policy change can temporarily point at an unavailable default.
        Ok(None) if automatic && approved.is_some_and(|r| r.profile != profile) => {
            return Ok(Deferred);
        }
        Ok(_) => return Ok(Confirmation),
        Err(_) => return Ok(Deferred),
    }
    agent.memory.clear();
    agent.grants.account_read = false;
    agent.machine_node_ids.clear();
    agent.machine_access = None;
    agent.saved_login_ids.clear();
    agent.guest_access.clear();
    agent.home_conversation_id = None;
    agent.access_mode_override = Some(choice.mode);
    skills::restrict(&mut agent, &choice.public_skills);
    agent.skillsets.clear();
    agent.skill_metadata.clear();
    agent.skillset_metadata.clear();
    Ok(Available(Box::new(agent)))
}

pub(super) async fn specialist(db: &Database, share: &Share) -> AppResult<Option<AssistantAgent>> {
    Ok(match Box::pin(publication(db, share)).await? {
        Publication::Available(agent) => Some(*agent),
        _ => None,
    })
}

// Re-read the same generation without the active-only predicates before
// deciding that an execution has permanently lost authority.
pub(super) async fn pending(db: &Database, mut filter: Document) -> AppResult<bool> {
    filter.remove("status");
    filter.remove("observed_generation");
    filter.remove("organization.requires_confirmation");
    let Some(share) = db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .find_one(filter)
        .await?
    else {
        return Ok(false);
    };
    match Box::pin(publication(db, &share)).await? {
        Publication::Withdrawn => Ok(false),
        Publication::Confirmation => {
            confirmation(db, &share).await?;
            Ok(true)
        }
        Publication::Deferred => Ok(true),
        // Authority returned between the two reads. Retry the whole gate.
        Publication::Available(_) => Ok(matches!(
            share.status,
            guild_share::Status::Pending
                | guild_share::Status::Active
                | guild_share::Status::Retrying
                | guild_share::Status::Paused
        )),
    }
}

pub(super) async fn confirmation(db: &Database, share: &Share) -> AppResult<()> {
    if share
        .organization
        .as_ref()
        .is_some_and(|c| c.requires_confirmation)
    {
        return Ok(());
    }
    super::capacity::confirmation_notice(db, share).await
}

pub(crate) fn bind_model(
    row: &AssistantConversation,
    agent: &AssistantAgent,
    selected: &str,
    continuing: bool,
) -> AppResult<()> {
    use crate::services::assistant_model_policy::{automatic, preference};
    // Built-in defaults predate saved model choices. Treat only those
    // defaults as automatic, just as the admission policy does.
    let choice = preference(&agent.model, agent.model_choice.as_deref(), true, true);
    if row.agent_id.as_ref() != Some(&agent.id)
        || row.user_id != agent.user_id
        || (continuing && row.model != selected)
        || (!automatic(choice) && choice != row.model)
        || row
            .policy_notice_turn
            .as_ref()
            .is_some_and(|id| row.active_turn.as_ref().is_some_and(|t| &t.turn_id == id))
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) async fn eligible(db: &Database, share: &Share) -> AppResult<bool> {
    if share.organization.is_some() {
        return Ok(specialist(db, share).await?.is_some());
    }
    Ok(registration::enabled(db, &share.user_id).await?
        && registration::agent(db, &share.user_id, &share.agent_id)
            .await?
            .is_some())
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Payer {
    owner: String,
    identity: WorkspaceUsage,
    share: String,
    publication: String,
    runtime: String,
    remote: String,
    credential: Option<String>,
    epoch: i64,
    fence: i64,
}
impl std::fmt::Debug for Payer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Workspace execution")
    }
}
pub(crate) struct Access {
    pub(crate) payer: Arc<Payer>,
    pub(crate) agent: AssistantAgent,
    pub(crate) route: guild_share::ModelRoute,
}
impl std::fmt::Debug for Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Workspace access")
    }
}
impl Access {
    pub(crate) fn allows(&self, s: &UserService) -> bool {
        s.user_id == self.payer.owner
            && s.is_active
            && s.node_id.is_none()
            && !s.forward_access_token
            && !s.inject_delegation_token
            && s.service_type == "http"
            && s.deleted_at.is_none()
            && self.agent.grants.service_ids.contains(&s.id)
    }
    pub(crate) fn check(&self, row: &AssistantConversation) -> AppResult<()> {
        let p = &self.payer;
        if row.user_id != p.owner
            || row.agent_id.as_ref() != Some(&self.agent.id)
            || row.guild_run_id.as_ref() != Some(&p.identity.receipt)
            || row.active_turn.as_ref().map(|t| &t.turn_id) != Some(&p.identity.turn)
            || !p.bound(&row.id, &p.identity.turn, &row.credential_api_key_id)
        {
            return Err(denied());
        }
        Ok(())
    }
}

pub(crate) async fn conversation(
    db: &Database,
    row: &AssistantConversation,
) -> AppResult<Option<Arc<RequestAccess>>> {
    if !super::execution_thread(row)
        || row
            .active_turn
            .as_ref()
            .and_then(|t| t.guild.as_ref())
            .is_some_and(|m| m.owner_kind.is_person())
    {
        return Ok(None);
    }
    let Some(execution) = run(db, row).await? else {
        return Ok(None);
    };
    Ok(Some(RequestAccess::from_workspace(execution)))
}

async fn run(db: &Database, row: &AssistantConversation) -> AppResult<Option<Access>> {
    let share = worker::execution_share(db, row, None).await?;
    if share.organization.is_none() {
        return Ok(None);
    }
    if !row.automation_thread
        || row.channel.is_some()
        || row.guest_turn
        || row.group_id.is_some()
        || row.agent_owner_id.is_some()
        || row.credential_api_key_id.is_empty()
    {
        return Err(denied());
    }
    let agent = specialist(db, &share).await?.ok_or_else(denied)?;
    let route = share
        .organization
        .as_ref()
        .and_then(|c| c.model_route.clone())
        .filter(|r| r.profile == row.model)
        .ok_or_else(denied)?;
    // A new default takes effect on the next admission. A turn in flight
    // still needs the original exact route and current grants.
    if model::automatic(&agent)
        && model::profile(db, &agent).await? != route.profile
        && Box::pin(model::resolve_profile(db, &agent, route.profile.clone()))
            .await?
            .as_ref()
            != Some(&route)
    {
        return Err(denied());
    }
    let turn = row.active_turn.as_ref().ok_or_else(denied)?;
    let marker = turn.guild.as_ref().ok_or_else(denied)?;
    let mut filter = worker::live(&marker.run_id, marker.worker_epoch, marker.share_generation);
    filter.extend(doc!{"phase":"running","user_id":&share.user_id,"owner_kind":"organization","agent_id":&agent.id,
        "workspace_id":&share.workspace_id,"runtime_id":&share.runtime_id,"remote_id":&share.remote_id,
        "conversation_id":&row.id,"turn_id":&turn.turn_id,"stop_check":null});
    let current = db
        .collection::<Run>(guild_run::COLLECTION_NAME)
        .find_one(filter)
        .await?
        .ok_or_else(denied)?;
    let payer = Payer {
        owner: share.user_id,
        share: share.id,
        publication: share
            .organization
            .and_then(|c| c.publication_id)
            .ok_or_else(denied)?,
        runtime: share.runtime_id,
        remote: current.remote_id,
        epoch: current.epoch,
        fence: current.fence.ok_or_else(denied)?,
        credential: Some(row.credential_api_key_id.clone()),
        identity: WorkspaceUsage {
            workspace: share.workspace_id,
            agent: current.agent_id,
            generation: current.generation,
            receipt: current.id,
            turn: turn.turn_id.clone(),
            thread: Some(row.id.clone()),
            item: Some(current.item),
            requester_hash: current.creator_hash,
            question: None,
        },
    };
    Ok(Some(Access {
        payer: Arc::new(payer),
        route,
        agent,
    }))
}

impl Payer {
    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }
    pub(crate) fn usage(&self) -> Box<WorkspaceUsage> {
        Box::new(self.identity.clone())
    }
    pub(crate) fn bound(&self, thread: &str, turn: &str, key: &str) -> bool {
        self.identity.thread.as_deref() == Some(thread)
            && self.identity.turn == turn
            && self.credential.as_deref() == Some(key)
    }
    pub(crate) async fn waiting(&self, db: &Database) -> AppResult<bool> {
        let (collection, mut filter) = self.job();
        filter.insert("credit_wait", true);
        if collection == guild_run::COLLECTION_NAME {
            filter.insert("reason", worker::authorization::WAIT);
        }
        Ok(db
            .collection::<Document>(collection)
            .find_one(filter)
            .projection(doc! {"_id":1})
            .await?
            .is_some())
    }

    pub(super) fn job(&self) -> (&str, Document) {
        let u = &self.identity;
        let (collection, mut filter) = if let Some(ask) = &u.question {
            (
                guild_answer::COLLECTION_NAME,
                doc! {"_id":&u.receipt,"ask":ask,"revision":self.fence,
                "phase":asks::ORG_ANSWER,"credit_wait":{"$ne":true},"admitted_epoch":self.epoch,"epoch":self.epoch,"generation":u.generation,
                "$expr":{"$and":[{"$gt":["$lease_until","$$NOW"]},{"$gt":["$deadline","$$NOW"]},
                {"$eq":[{"$arrayElemAt":["$turns",-1]},&u.turn]}]}},
            )
        } else {
            let mut f = worker::live(&u.receipt, self.epoch, u.generation);
            f.extend(doc!{"phase":"running","fence":self.fence,"conversation_id":&u.thread,"turn_id":&u.turn});
            (guild_run::COLLECTION_NAME, f)
        };
        filter.extend(doc!{"agent_id":&u.agent,"workspace_id":&u.workspace,"runtime_id":&self.runtime,
        "remote_id":&self.remote,"item":&u.item,"user_id":&self.owner,"owner_kind":"organization","stop_check":null});
        (collection, filter)
    }
    pub(in crate::services::guild) async fn question(
        db: &Database,
        row: &Job,
    ) -> AppResult<Option<Arc<Self>>> {
        if row.owner_kind.is_person() {
            return Ok(None);
        }
        let mut filter = asks::share(row);
        filter.insert("status", "active");
        let share = db
            .collection::<Share>(guild_share::COLLECTION_NAME)
            .find_one(filter)
            .await?
            .ok_or_else(denied)?;
        specialist(db, &share).await?.ok_or_else(denied)?;
        let proof = Self {
            owner: row.user_id.clone(),
            share: share.id,
            publication: share
                .organization
                .and_then(|c| c.publication_id)
                .ok_or_else(denied)?,
            runtime: row.runtime_id.clone(),
            remote: row.remote_id.clone(),
            epoch: row.epoch,
            fence: row.revision,
            credential: None,
            identity: WorkspaceUsage {
                workspace: row.workspace_id.clone(),
                agent: row.agent_id.clone(),
                generation: row.generation,
                receipt: row.id.clone(),
                turn: row.turns.last().ok_or_else(denied)?.clone(),
                thread: None,
                item: row.item.clone(),
                question: Some(row.ask.clone()),
                requester_hash: row.requester_hash.clone(),
            },
        };
        let (name, filter) = proof.job();
        db.collection::<Document>(name)
            .find_one(filter)
            .projection(doc! {"_id":1})
            .await?
            .ok_or_else(denied)?;
        Ok(Some(Arc::new(proof)))
    }
    pub(crate) async fn validate(&self, db: &Database, actor: &str, owner: &str) -> AppResult<()> {
        Box::pin(self.recheck(db, actor, owner)).await.map(|_| ())
    }
    async fn recheck(
        &self,
        db: &Database,
        actor: &str,
        owner: &str,
    ) -> AppResult<Option<Box<Access>>> {
        if actor != self.owner || owner != self.owner {
            return Err(denied());
        }
        let (name, filter) = self.job();
        if let Some(thread) = &self.identity.thread {
            let row = db
                .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
                .find_one(doc! {"_id":thread,"user_id":owner,"guild_run_id":&self.identity.receipt})
                .await?
                .ok_or_else(denied)?;
            let current = Box::pin(run(db, &row)).await?.ok_or_else(denied)?;
            if current.payer.as_ref() != self {
                return Err(denied());
            }
            return Ok(Some(Box::new(current)));
        }
        {
            let row = db
                .collection::<Job>(name)
                .find_one(filter)
                .await?
                .ok_or_else(denied)?;
            if Self::question(db, &row).await?.as_deref() != Some(self) {
                return Err(denied());
            }
        }
        Ok(None)
    }
}

pub(crate) async fn owned_thread(
    db: &Database,
    row: &AssistantConversation,
    tx: &mut mongodb::ClientSession,
) -> AppResult<bool> {
    // A thread can outlive its receipt. Never infer personal authority from
    // an expired job while refreshing the agent's keys.
    Ok(db
        .collection::<Document>("users")
        .find_one(doc! {"_id":&row.user_id,"user_type":"org"})
        .projection(doc! {"_id":1})
        .session(tx)
        .await?
        .is_some())
}

impl Payer {
    // A job can end while prices and entitlements are being resolved.
    // Check this exact claim and its consent in the reservation snapshot.
    pub(crate) async fn check_snapshot(
        &self,
        db: &Database,
        tx: &mut mongodb::ClientSession,
    ) -> AppResult<()> {
        if !ready(db, &self.runtime).await? {
            return Err(denied());
        }
        let (name, filter) = self.job();
        let u = &self.identity;
        let share = doc! {"_id":&self.share,"user_id":&self.owner,"workspace_id":&u.workspace,
        "agent_id":&u.agent,"runtime_id":&self.runtime,"remote_id":&self.remote,
        "generation":u.generation,"observed_generation":u.generation,"desired":true,
        "member_id":"","organization.requires_confirmation":false,
        "organization.publication_id":&self.publication,"status":"active"};
        for (collection, query) in [(name, filter), (guild_share::COLLECTION_NAME, share)] {
            if db
                .collection::<Document>(collection)
                .find_one(query)
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await?
                .is_none()
            {
                return Err(denied());
            }
        }
        Ok(())
    }

    pub(crate) async fn check_route(
        &self,
        db: &Database,
        ctx: &crate::services::billing::BillingRouteContext,
    ) -> AppResult<()> {
        let u = &self.identity;
        if let Some(thread) = &u.thread {
            if ctx.api_key_id != self.credential
                || ctx.turn_usage.as_ref().is_none_or(|t| {
                    t.turn_id != u.turn
                        || t.conversation_id != *thread
                        || t.agent_id.as_ref() != Some(&u.agent)
                })
            {
                return Err(denied());
            }
        } else if ctx.api_key_id.is_some()
            || ctx.credential_class
                != crate::models::usage_meter::CredentialClass::NyxidManagedMaster
            || ![
                u.turn.clone(),
                format!("models-{}", u.turn),
                format!("retry-models-{}", u.turn),
            ]
            .contains(&ctx.billing_request_id)
        {
            return Err(denied());
        }
        use crate::{
            models::usage_meter::CredentialClass,
            services::billing::{BillingIngress, NodeIntent},
        };
        if ctx.node_intent != NodeIntent::Direct
            || ctx.credential_class == CredentialClass::NodeManaged
        {
            return Err(denied());
        }
        let Some(access) =
            Box::pin(self.recheck(db, &ctx.actor_user_id, &ctx.billing_owner_id)).await?
        else {
            // The only grant-free utility access is a server-created answer.
            return if ctx.ingress == BillingIngress::LlmProvider && ctx.user_service_id.is_none() {
                Ok(())
            } else {
                Err(denied())
            };
        };
        let approved = &access.route;
        if ctx.assistant_source.as_deref() == Some("model")
            || ctx.catalog_service_id.as_ref() == Some(&approved.catalog)
        {
            let platform = approved.profile.starts_with("nyxid/");
            if ctx.catalog_service_id.as_ref() != Some(&approved.catalog)
                || ctx.user_service_id != approved.connection
                || ctx.credential_class != approved.credential
                || ctx.pool_attempt.is_some()
                || if platform {
                    ctx.ingress != BillingIngress::LlmGateway
                        || ctx.model_tariff.as_ref().is_none_or(|t| {
                            approved
                                .binding
                                .split_once(':')
                                .is_none_or(|(id, _)| id != t.tariff().model_id)
                                || t.tariff().public_model != approved.profile
                        })
                } else {
                    ctx.ingress != BillingIngress::Proxy
                        || ctx.service_slug.as_ref() != Some(&approved.slug)
                }
            {
                return Err(denied());
            }
            return Ok(());
        }
        if let Some(id) = &ctx.user_service_id {
            let service = db
                .collection::<UserService>(crate::models::user_service::COLLECTION_NAME)
                .find_one(doc! {"_id":id,"user_id":&self.owner,"is_active":true})
                .await?
                .ok_or_else(denied)?;
            if !access.allows(&service)
                || service
                    .catalog_service_id
                    .as_ref()
                    .is_some_and(|c| Some(c) != ctx.catalog_service_id.as_ref())
                || (service.credential_binding.as_deref() == Some("user")
                    && ctx.credential_class == CredentialClass::NyxidManagedMaster)
            {
                return Err(denied());
            }
        } else if !(ctx.ingress == BillingIngress::Proxy
            && ctx.service_slug.as_deref()
                == Some(crate::services::assistant_nyxagent::SERVICE_SLUG))
            && (ctx
                .catalog_service_id
                .as_ref()
                .is_none_or(|id| !access.agent.grants.platform_service_ids.contains(id))
                || !matches!(
                    ctx.credential_class,
                    CredentialClass::NyxidManagedMaster | CredentialClass::NoAuth
                ))
        {
            return Err(denied());
        }
        Ok(())
    }
}

/// The deletion marker, share withdrawal and revocation of every live lease
/// commit together. Retain the accounting receipts without runnable inputs.
pub(crate) async fn retire_in_session(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    org: &str,
) -> AppResult<()> {
    let filter = doc! {"user_id":org,"owner_kind":"organization","phase":{"$ne":"ended"}};
    let mut fields = doc! {"phase":"ended","credit_wait":false,"credit_need":null,"local_wait":null,"due_at":null,"lease_until":null,
    "sealed":null,"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()+super::limits::RECEIPT_TTL)};
    db.collection::<Document>(guild_answer::COLLECTION_NAME)
        .update_many(filter.clone(), doc! {"$set":&fields})
        .session(&mut *tx)
        .await?;
    fields.extend(doc! {"active":false,"revoked":true,"pending_arguments":null,"reason":"lost"});
    db.collection::<Document>(guild_run::COLLECTION_NAME)
        .update_many(filter, doc! {"$set":fields})
        .session(tx)
        .await?;
    Ok(())
}

//! Recipient consent for a single opaque slot on an accepted handover.
use super::*;
use crate::{
    models::{
        agent_operation_scope::AgentOperationScope,
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS, GuestAccess},
        connect_link::{COLLECTION_NAME as LINKS, ConnectLink, HandoverBinding},
        ownership_transfer::{ReconnectGrant, ReconnectSlot},
        trigger::COLLECTION_NAME as TRIGGERS,
        user_service::UserService,
    },
    services::{
        audit_service::{self, AuditActor},
        connect_link_service as links, erasure_admission, org_membership_authority,
        scope_catalog::canonical_scope,
        security_effect_service, security_readiness_service, user_service_service,
    },
};

pub(crate) const READINESS: &str = "handovers:reconnect-v1";
pub(crate) async fn gate(db: &Database, actor: &str) -> AppResult<()> {
    handover::gate(db, actor).await?;
    security_readiness_service::require_serving(db, READINESS).await
}
fn user_bound(service: &UserService) -> bool {
    matches!(service.credential_binding.as_deref(), None | Some("user"))
        && !matches!(
            service.source.as_deref(),
            Some("platform_key" | "auto_provision")
        )
}

fn stale() -> AppError {
    AppError::Conflict(
        "The handover or connection changed. Review this checklist item again.".into(),
    )
}

fn scopes(value: Option<&str>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub(super) async fn snapshot(
    db: &Database,
    tx: &mut ClientSession,
    id: &str,
    slug: &str,
) -> AppResult<Option<ReconnectSlot>> {
    let Some(service) = db
        .collection::<UserService>(USER_SERVICES)
        .find_one(doc! {"_id":id,"slug":slug,"is_active":true,"deleted_at":null})
        .session(&mut *tx)
        .await?
    else {
        return Ok(None);
    };
    let Some(catalog) = service.catalog_service_id else {
        return Ok(None);
    };
    let Some(svc) = db
        .collection::<DownstreamService>(SERVICES)
        .find_one(doc! {"_id":&catalog,"is_active":true})
        .session(&mut *tx)
        .await?
    else {
        return Ok(None);
    };
    let provider = svc.provider_config_id;
    let mut required = Vec::new();
    if let Some(key_id) = service.api_key_id {
        let Some(key) = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! {"_id":key_id,"user_id":&service.user_id})
            .session(&mut *tx)
            .await?
        else {
            return Ok(None);
        };
        if key.provider_config_id != provider {
            return Ok(None);
        }
        required = scopes(key.token_scopes.as_deref());
    }
    let mut requirements = db
        .collection::<Document>(crate::models::service_provider_requirement::COLLECTION_NAME)
        .find(doc! {"service_id":&catalog,"provider_config_id":&provider,"required":true})
        .session(&mut *tx)
        .await?;
    while requirements.advance(&mut *tx).await? {
        if let Ok(values) = requirements.deserialize_current()?.get_array("scopes") {
            for value in values {
                required.extend(scopes(value.as_str()));
            }
        }
    }
    required.sort();
    required.dedup();
    Ok(Some(ReconnectSlot {
        slot: String::new(),
        slug: slug.into(),
        catalog,
        provider,
        scopes: required,
        grants: vec![],
        automations: vec![],
        installed: None,
        reserved_service: None,
    }))
}

#[derive(Serialize)]
pub(crate) struct Review {
    guest_policy_blocked: bool,
    version: String,
    owner: String,
    dropped: Vec<String>,
    blocked_by: Option<String>,
    unsupported: bool,
    slug: String,
    grants: Vec<ReconnectGrant>,
    automations: Vec<String>,
    choices: Vec<Choice>,
}
#[derive(Serialize)]
struct Choice {
    id: String,
    version: String,
    key_label: String,
    endpoint_label: String,
    existing: Vec<GrantState>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Confirm {
    pub version: String,
    pub connection_id: Option<String>,
}

struct Plan {
    row: OwnershipTransfer,
    slot: ReconnectSlot,
    actor: String,
    invitation: String,
    catalog: links::CatalogConnectInfo,
    resolved: bool,
    reserved_service: Option<String>,
    dropped: Vec<String>,
    agents: HashMap<String, AssistantAgent>,
}
impl Plan {
    async fn guest_policy_blocked(&self, db: &Database, tx: &mut ClientSession) -> AppResult<bool> {
        if self.row.new_owner_user_id == self.actor {
            return Ok(false);
        }
        // Guest authority belongs to the organization and actor, common to the whole slot.
        let Some(grant) = self.slot.grants.iter().find(|grant| {
            crate::services::assistant_team_service::restore_changes_guest_policy(grant)
        }) else {
            return Ok(false);
        };
        match crate::services::org_agent_service::check_guest_change(
            db,
            &self.actor,
            &self.agents[&grant.specialist],
            tx,
            false,
        )
        .await
        {
            Ok(()) => Ok(false),
            Err(
                AppError::Forbidden(_)
                | AppError::ValidationError(_)
                | AppError::SecurityReadinessUnavailable,
            ) => Ok(true),
            Err(error) => Err(error),
        }
    }

    async fn require_guest_policy(&self, db: &Database, tx: &mut ClientSession) -> AppResult<()> {
        if self.guest_policy_blocked(db, tx).await? {
            return Err(AppError::Forbidden(
                "Restoring guest restrictions requires organization specialist channel access."
                    .into(),
            ));
        }
        Ok(())
    }

    fn version(&self, key: Option<&Credential>) -> AppResult<String> {
        let bytes = serde_json::to_vec(&(
            &self.row.id,
            &self.invitation,
            &self.row.preview_version,
            &self.row.new_owner_user_id,
            &self.actor,
            &self.slot,
            &self.catalog.service_slug,
            self.catalog.connect_method(),
            key,
        ))
        .map_err(|_| stale())?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }

    async fn load(
        db: &Database,
        tx: &mut ClientSession,
        actor: &str,
        invitation: &str,
        slot: &str,
        write: bool,
    ) -> AppResult<Self> {
        gate(db, actor).await?;
        let row = db
            .collection::<OwnershipTransfer>(TRANSFERS)
            .find_one(
                doc! {"resource_kind":"handover","invitation_id":invitation,"accepted_by":actor},
            )
            .session(&mut *tx)
            .await?
            .ok_or(AppError::ConnectLinkNotFound)?;
        let owner = &row.new_owner_user_id;
        if write {
            for party in [row.previous_owner_user_id.as_str(), actor, owner.as_str()] {
                erasure_admission::fence_in_session(db, party, tx).await?;
            }
            consent::fence_recipient(db, tx, actor, owner).await?;
        }
        access::authorize(
            db,
            tx,
            actor,
            None,
            owner,
            write,
            access::OwnershipPlatformAccess::Absent,
        )
        .await?;
        let data = row.handover.as_ref().ok_or_else(stale)?;
        let mut slot = data
            .reconnect
            .iter()
            .find(|s| s.slot == slot)
            .cloned()
            .ok_or_else(stale)?;
        let action = data
            .checklist
            .iter()
            .find(|action| {
                action.slot == slot.slot
                    && action.action == "reconnect"
                    && action.slug.as_ref() == Some(&slot.slug)
            })
            .ok_or_else(stale)?;
        if action.affected.len() != slot.grants.len() + slot.automations.len()
            || !slot
                .grants
                .iter()
                .all(|g| action.affected.contains(&g.specialist))
            || !slot.automations.iter().all(|a| action.affected.contains(a))
        {
            return Err(stale());
        }
        let destination = |source: &str| {
            data.items
                .iter()
                .find(|i| i.slot == source)
                .and_then(|i| i.destination_id.clone())
                .ok_or_else(stale)
        };
        let mut dropped = Vec::new();
        let mut agents = HashMap::new();
        let mut grants = Vec::new();
        for mut grant in std::mem::take(&mut slot.grants) {
            let id = destination(&grant.specialist)?;
            let agent = db
                .collection::<AssistantAgent>(AGENTS)
                .find_one(doc! {"_id":&id,"destroyed_at":null})
                .session(&mut *tx)
                .await?;
            let Some(agent) = agent else {
                dropped.push(id);
                continue;
            };
            if agent.user_id != *owner {
                return Err(stale());
            }
            if owner != actor {
                crate::services::org_agent_service::require_maintain(db, actor, &agent).await?;
            }
            grant.specialist = id.clone();
            agents.insert(id, agent);
            grants.push(grant);
        }
        slot.grants = grants;
        for source in std::mem::take(&mut slot.automations) {
            let id = destination(&source)?;
            let trigger = db
                .collection::<Document>(TRIGGERS)
                .find_one(doc! {"_id":&id})
                .projection(doc! {"user_id":1,"schedule_state.transfer_setup":1})
                .session(&mut *tx)
                .await?;
            let Some(trigger) = trigger else {
                dropped.push(id);
                continue;
            };
            if trigger.get_str("user_id").ok() != Some(owner.as_str()) {
                return Err(stale());
            }
            if slot.installed.is_some()
                && trigger
                    .get_document("schedule_state")
                    .and_then(|d| d.get_document("transfer_setup"))
                    .is_err()
            {
                // Activation ended setup. A later reconnect never edits live delivery.
                dropped.push(id);
                continue;
            }
            slot.automations.push(id);
        }
        let resolved = if let Some(id) = &slot.installed {
            db.collection::<Document>(USER_SERVICES)
                .find_one(doc! {"_id":id,"user_id":owner,"is_active":true,"deleted_at":null})
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await?
                .is_some()
        } else {
            false
        };
        let reserved_service = slot.reserved_service.take();
        let service = db
            .collection::<DownstreamService>(SERVICES)
            .find_one(
                doc! {"_id":&slot.catalog,"provider_config_id":&slot.provider,"is_active":true},
            )
            .session(&mut *tx)
            .await?
            .ok_or_else(stale)?;
        crate::services::catalog_service::require_connection_access(db, owner, &service).await?;
        let catalog = links::catalog_info(db, service).await?;
        if catalog.provider_id != slot.provider
            || (owner != actor && catalog.connect_method() == "device_code")
        {
            return Err(stale());
        }
        Ok(Self {
            row,
            slot,
            actor: actor.into(),
            invitation: invitation.into(),
            catalog,
            resolved,
            reserved_service,
            dropped,
            agents,
        })
    }

    async fn candidates(&self, db: &Database) -> AppResult<Vec<UserService>> {
        Ok(
            user_service_service::list_user_services_with_sources(db, &self.actor)
                .await?
                .into_iter()
                .map(|entry| entry.service)
                .filter(|s| {
                    s.user_id == self.row.new_owner_user_id
                        && s.is_active
                        && s.deleted_at.is_none()
                        && s.slug == self.slot.slug
                        && s.catalog_service_id.as_ref() == Some(&self.slot.catalog)
                        && s.node_id.is_none()
                        && user_bound(s)
                })
                .collect(),
        )
    }
    async fn credential(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        service: &UserService,
    ) -> AppResult<Option<Credential>> {
        let Some(key_id) = service.api_key_id.as_ref() else {
            return Ok(None);
        };
        let Some(key)=db.collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc!{"_id":key_id,"user_id":&self.row.new_owner_user_id,"provider_config_id":&self.slot.provider,"status":"active"})
            .session(&mut *tx).await? else {return Ok(None)};
        let provider = self.catalog.provider_slug.as_deref().unwrap_or_default();
        let granted = scopes(key.token_scopes.as_deref());
        if key.credential_epoch < 1
            || key.expires_at.is_some_and(|t| t <= Utc::now())
            || self.slot.scopes.iter().any(|scope| {
                let required = canonical_scope(provider, scope);
                !granted
                    .iter()
                    .any(|held| canonical_scope(provider, held) == required)
            })
            || (matches!(self.catalog.connect_method(), "oauth" | "device_code")
                && key.access_token_encrypted.is_none())
            || (self.catalog.connect_method() == "api_key" && key.credential_encrypted.is_none())
        {
            return Ok(None);
        }
        Ok(Some(Credential {
            service: service.id.clone(),
            endpoint: service.endpoint_id.clone(),
            key: key.id,
            epoch: key.credential_epoch,
            key_label: key.label,
            endpoint_label: db
                .collection::<Document>(crate::models::user_endpoint::COLLECTION_NAME)
                .find_one(doc! {"_id":&service.endpoint_id,"user_id":&service.user_id})
                .projection(doc! {"label":1})
                .session(&mut *tx)
                .await?
                .ok_or_else(stale)?
                .get_str("label")
                .map_err(|_| stale())?
                .to_owned(),
            existing: self
                .slot
                .grants
                .iter()
                .filter_map(|g| grant_state(&self.agents[&g.specialist], &service.id, g))
                .collect(),
        }))
    }
}

#[derive(Serialize)]
struct Credential {
    service: String,
    endpoint: String,
    key: String,
    epoch: i64,
    key_label: String,
    endpoint_label: String,
    existing: Vec<GrantState>,
}

#[derive(Serialize)]
struct GrantState {
    specialist: String,
    broader: bool,
}

fn within(current: Option<&AgentOperationScope>, reviewed: Option<&AgentOperationScope>) -> bool {
    match (current, reviewed) {
        (_, None) => true,
        (None, Some(_)) => false,
        (Some(a), Some(b)) => {
            a.catalog_service_id == b.catalog_service_id
                && a.operations.iter().all(|op| b.operations.contains(op))
        }
    }
}

fn grant_state(agent: &AssistantAgent, id: &str, grant: &ReconnectGrant) -> Option<GrantState> {
    if !agent.grants.service_ids.iter().any(|s| s == id) {
        return None;
    }
    let rank = |access| match access {
        GuestAccess::Read => 0,
        GuestAccess::Use => 1,
        GuestAccess::All => 2,
    };
    let broader = rank(agent.guest_access.get(id).copied().unwrap_or_default())
        > rank(grant.guest_level)
        || !within(agent.operation_scopes.get(id), grant.operations.as_ref())
        || !within(
            agent.guest_operation_scopes.get(id),
            grant.guest_operations.as_ref(),
        );
    Some(GrantState {
        specialist: agent.id.clone(),
        broader,
    })
}

fn unsupported() -> AppError {
    AppError::Conflict(
        "Unsupported reconnect. The provider cannot confirm the required scopes.".into(),
    )
}

#[derive(Default)]
struct Setup {
    blocked_by: Option<String>,
    unsupported: bool,
    reusable: Option<(String, i64)>,
}
impl Setup {
    fn require(&self) -> AppResult<()> {
        if self.unsupported {
            return Err(unsupported());
        }
        if self.blocked_by.is_some() {
            return Err(AppError::Conflict(
                "Finish or delete the connection occupying this slug before connecting.".into(),
            ));
        }
        Ok(())
    }
}

impl Plan {
    async fn setup(&self, db: &Database, tx: &mut ClientSession) -> AppResult<Setup> {
        let mut setup = Setup::default();
        match links::validate_scopes(db, &self.catalog, &self.slot.scopes).await {
            Err(AppError::ValidationError(_)) => setup.unsupported = true,
            other => other?,
        }
        let owner = &self.row.new_owner_user_id;
        let Some(service) = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(
                doc! {"user_id":owner,"slug":&self.slot.slug,"deleted_at":null,"is_active":true},
            )
            .session(&mut *tx)
            .await?
        else {
            return Ok(setup);
        };
        let visible = user_service_service::list_user_services_with_sources(db, &self.actor)
            .await?
            .into_iter()
            .any(|s| s.service.id == service.id);
        setup.blocked_by = Some(service.slug.clone());
        if !visible {
            return Ok(setup);
        }
        let Some(key_id) = service.api_key_id.as_ref() else {
            return Ok(setup);
        };
        let Some(key) = db
            .collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! {"_id":key_id,"user_id":owner})
            .session(&mut *tx)
            .await?
        else {
            return Ok(setup);
        };
        setup.blocked_by = Some(key.label);
        if !user_bound(&service)
            || service.node_id.is_some()
            || service.catalog_service_id.as_ref() != Some(&self.slot.catalog)
            || key.provider_config_id != self.slot.provider
        {
            return Ok(setup);
        }
        if key.status == "active"
            && !self.slot.scopes.is_empty()
            && scopes(key.token_scopes.as_deref()).is_empty()
        {
            setup.unsupported = true;
        }
        if self.reserved_service.as_ref() != Some(&service.id)
            || !matches!(key.status.as_str(), "pending_auth" | "failed")
            || key.access_token_encrypted.is_some()
            || key.refresh_token_encrypted.is_some()
            || key.credential_encrypted.is_some()
            || key.last_authorized_at.is_some()
            || key.connection_id.is_none()
            || key.credential_epoch != 1
            || !matches!(self.catalog.connect_method(), "oauth" | "device_code")
        {
            return Ok(setup);
        }
        let deps = connection::dependents(db, tx, &service, &mut vec![]).await?;
        if [
            &deps.specialists,
            &deps.model_routes,
            &deps.agent_consents,
            &deps.key_read_grants,
            &deps.execution_permissions,
            &deps.agent_bindings,
            &deps.triggers,
            &deps.api_keys,
        ]
        .into_iter()
        .any(|v| !v.is_empty())
        {
            return Ok(setup);
        }
        if db
            .collection::<Document>(USER_SERVICES)
            .find_one(doc! {"_id":{"$ne":&service.id},
            "$or":[{"api_key_id":key_id},{"endpoint_id":&service.endpoint_id}]})
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await?
            .is_some()
        {
            return Ok(setup);
        }
        setup.blocked_by = None;
        setup.reusable = Some((key.id, key.credential_epoch + 1));
        Ok(setup)
    }
}

pub(crate) async fn review(
    db: &Database,
    actor: &str,
    invitation: &str,
    slot: &str,
) -> AppResult<Review> {
    let mut tx = db.client().start_session().await?;
    let plan = Plan::load(db, &mut tx, actor, invitation, slot, false).await?;
    if plan.resolved {
        return Err(stale());
    }
    let Setup {
        blocked_by,
        unsupported,
        ..
    } = plan.setup(db, &mut tx).await?;
    let mut choices = Vec::new();
    for svc in plan.candidates(db).await? {
        if let Some(key) = plan.credential(db, &mut tx, &svc).await? {
            choices.push(Choice {
                id: svc.id,
                version: plan.version(Some(&key))?,
                key_label: key.key_label,
                endpoint_label: key.endpoint_label,
                existing: key.existing,
            });
        }
    }
    Ok(Review {
        guest_policy_blocked: plan.guest_policy_blocked(db, &mut tx).await?,
        version: plan.version(None)?,
        owner: db
            .collection::<User>(USERS)
            .find_one(doc! {"_id":&plan.row.new_owner_user_id})
            .await?
            .and_then(|u| u.display_name)
            .filter(|n| !n.trim().is_empty())
            .unwrap_or(plan.row.new_owner_user_id),
        dropped: plan.dropped,
        blocked_by,
        unsupported,
        slug: plan.slot.slug,
        grants: plan.slot.grants,
        automations: plan.slot.automations,
        choices,
    })
}

pub(crate) async fn confirm(
    db: &Database,
    actor: &str,
    session: &str,
    invitation: &str,
    slot: &str,
    input: Confirm,
) -> AppResult<Option<links::CreatedLink>> {
    let mut tx = db.client().start_session().await?;
    tx.start_transaction().await?;
    let result = async {
        handover::session_fence(db, &mut tx, actor, session).await?;
        let plan = Plan::load(db, &mut tx, actor, invitation, slot, true).await?;
        if plan.resolved {
            return if input.connection_id==plan.slot.installed {
                Ok(None)
            } else {
                Err(stale())
            };
        }
        plan.require_guest_policy(db,&mut tx).await?;
        if let Some(id) = input.connection_id {
            install(db, &mut tx, &plan, &id, &input.version, None).await?;
            return Ok(None);
        }
        if input.version != plan.version(None)? {
            return Err(stale());
        }
        let setup=plan.setup(db,&mut tx).await?;
        setup.require()?;
        let reserved=match plan.reserved_service.as_ref() {
            Some(id) if setup.reusable.is_some()=>id.clone(),
            Some(id) if db.collection::<Document>(USER_SERVICES).find_one(doc!{"_id":id}).session(&mut tx).await?.is_none()=>id.clone(),
            _=>Uuid::new_v4().to_string(),
        };
        if db.collection::<Document>(TRANSFERS).update_one(doc!{"_id":&plan.row.id,"handover.reconnect":{"$elemMatch":{"slot":slot,"installed":&plan.slot.installed}}},
            doc!{"$set":{"handover.reconnect.$.reserved_service":&reserved}}).session(&mut tx).await?.matched_count!=1{return Err(stale())}
        db.collection::<Document>(LINKS).update_many(doc!{"handover.receipt":&plan.row.id,"handover.slot":slot,"status":"handover_pending"},
            doc!{"$set":{"status":"cancelled"},"$unset":{"handover":"","completion_claim_at":"","completion_claim_id":""}}).session(&mut tx).await?;
        let binding = HandoverBinding {
            receipt: plan.row.id,
            invitation: invitation.into(),
            slot: slot.into(),
            actor: actor.into(),
            sender: plan.row.previous_owner_user_id,
            version: input.version,
            key_id: setup.reusable.as_ref().map(|(id,_)|id.clone()),
            epoch: setup.reusable.map(|(_,epoch)|epoch),
            reserved_service:reserved,
        };
        let link = links::create_bound(
            db,
            &mut tx,
            plan.row.new_owner_user_id,
            plan.catalog,
            plan.slot.scopes,
            binding,
        )
        .await?;
        Ok(Some(link))
    }
    .await;
    org_membership_authority::finish(tx, result).await
}

async fn fence(
    db: &Database,
    tx: &mut ClientSession,
    collection: &str,
    filter: Document,
) -> AppResult<()> {
    if db
        .collection::<Document>(collection)
        .update_one(filter, doc! {"$inc":{"ownership_transfer_revision":1_i64}})
        .session(tx)
        .await?
        .matched_count
        != 1
    {
        return Err(stale());
    }
    Ok(())
}

async fn install(
    db: &Database,
    tx: &mut ClientSession,
    plan: &Plan,
    id: &str,
    version: &str,
    binding: Option<&HandoverBinding>,
) -> AppResult<()> {
    let svc = plan
        .candidates(db)
        .await?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(stale)?;
    let key = plan.credential(db, tx, &svc).await?.ok_or_else(stale)?;
    if let Some(b) = binding {
        if b.key_id.as_ref() != Some(&key.key)
            || b.epoch != Some(key.epoch)
            || version != plan.version(None)?
        {
            return Err(stale());
        }
    } else if version != plan.version(Some(&key))? {
        return Err(stale());
    }
    let owner = &plan.row.new_owner_user_id;
    let slot = &plan.slot;
    fence(db,tx,SERVICES,doc!{"_id":&slot.catalog,"is_active":true,"provider_config_id":&slot.provider,"slug":&plan.catalog.service_slug}).await?;
    if let Some(provider) = &slot.provider {
        fence(
            db,
            tx,
            PROVIDERS,
            doc! {"_id":provider,"is_active":true,"provider_type":&plan.catalog.provider_type},
        )
        .await?;
    }
    fence(db,tx,USER_SERVICES,doc!{"_id":id,"user_id":owner,"is_active":true,"deleted_at":null,"slug":&slot.slug,
        "api_key_id":&key.key,"endpoint_id":&key.endpoint,"catalog_service_id":&slot.catalog,
        "credential_binding":{"$in":[null,"user"]},"source":{"$nin":["platform_key","auto_provision"]},"node_id":null}).await?;
    fence(db,tx,USER_API_KEYS,doc!{"_id":&key.key,"user_id":owner,"credential_epoch":key.epoch,"status":"active","provider_config_id":&slot.provider}).await?;
    for grant in &slot.grants {
        let agent = &plan.agents[&grant.specialist];
        // Older deletions could leave the last installation on the agent.
        if let Some(previous) = &slot.installed
            && previous != id
            && agent.grants.service_ids.contains(previous)
        {
            Box::pin(
                crate::services::assistant_team_service::remove_deleted_connections(
                    db,
                    tx,
                    std::slice::from_ref(previous),
                    Some(&agent.id),
                ),
            )
            .await?;
        }
        if grant_state(agent, id, grant).is_some() {
            // Even a no-op must serialize with revocation or ownership loss.
            crate::services::org_agent_service::fence_maintenance(db, tx, &plan.actor, agent)
                .await?;
            fence(db,tx,AGENTS,doc!{"_id":&grant.specialist,"user_id":owner,"destroyed_at":null,"grants.service_ids":id}).await?;
            continue;
        }
        if [&grant.operations, &grant.guest_operations]
            .into_iter()
            .flatten()
            .any(|s| {
                s.catalog_service_id
                    .as_ref()
                    .is_some_and(|c| c != &slot.catalog)
            })
        {
            return Err(stale());
        }
        Box::pin(
            crate::services::assistant_team_service::restore_grant_in_session(
                db,
                &plan.actor,
                id,
                grant,
                tx,
            ),
        )
        .await?;
    }
    for automation in &slot.automations {
        if db.collection::<Document>(TRIGGERS).update_one(doc!{"_id":automation,"user_id":owner,"status":"disabled",
            "user_service_id":{"$in":[null,&slot.installed]},
            "schedule_state.transfer_setup.handover_invitation":&plan.invitation,
            "schedule_state.transfer_setup.connection_slug":&slot.slug},
            doc!{"$set":{"user_service_id":id,"schedule_state.transfer_setup.connection_missing":false},"$currentDate":{"updated_at":true}})
            .session(&mut *tx).await?.matched_count!=1 {return Err(stale())}
    }
    if db.collection::<Document>(TRANSFERS).update_one(doc!{"_id":&plan.row.id,"handover.reconnect":{"$elemMatch":{"slot":&slot.slot,"installed":&slot.installed}}},
        doc!{"$set":{"handover.reconnect.$.installed":id},"$unset":{"handover.reconnect.$.reserved_service":""}}).session(&mut *tx).await?.matched_count!=1 {return Err(stale())}
    db.collection::<Document>(LINKS).update_many(doc!{"handover.receipt":&plan.row.id,"handover.slot":&slot.slot,"status":"handover_pending"},
        doc!{"$set":{"status":"cancelled"},"$unset":{"handover":""}}).session(&mut *tx).await?;
    let actor = AuditActor {
        user_id: owner.clone(),
        api_key_id: None,
        api_key_name: None,
        ip_address: None,
        user_agent: None,
    };
    let intent = audit_service::required::intent_preserving_actor(
        &actor,
        "handover_reconnect_installed",
        Some(serde_json::json!({
            "actor_user_id":plan.actor,"handover_id":plan.row.id,"slot":slot.slot,"slug":slot.slug,
            "grants":slot.grants.len(),"automations":slot.automations.len(),"outcome":"installed"
        })),
    )?;
    security_effect_service::enqueue_in_session(db, tx, &[intent]).await
}

async fn bound_plan(
    db: &Database,
    tx: &mut ClientSession,
    link: &ConnectLink,
    write: bool,
) -> AppResult<Plan> {
    let b = link.handover.as_ref().ok_or_else(stale)?;
    if link.expires_at
        + chrono::Duration::seconds(if link.completed_user_service_id.is_some() {
            links::PINNED_GRACE_SECS
        } else {
            0
        })
        <= Utc::now()
    {
        return Err(AppError::ConnectLinkExpired);
    }
    let plan = Plan::load(db, tx, &b.actor, &b.invitation, &b.slot, write).await?;
    if plan.row.id != b.receipt
        || plan.row.previous_owner_user_id != b.sender
        || plan.row.new_owner_user_id != link.user_id
        || plan.resolved
        || plan.reserved_service.as_ref() != Some(&b.reserved_service)
        || link
            .completed_user_service_id
            .as_ref()
            .is_some_and(|id| id != &b.reserved_service)
        || plan.slot.catalog != link.service_id
        || plan.catalog.service_slug != link.service_slug
        || b.version != plan.version(None)?
    {
        return Err(stale());
    }
    Ok(plan)
}

pub(crate) async fn exact_slug(db: &Database, link: &ConnectLink) -> AppResult<String> {
    let mut tx = db.client().start_session().await?;
    let plan = bound_plan(db, &mut tx, link, false).await?;
    plan.require_guest_policy(db, &mut tx).await?;
    if link.completed_user_service_id.is_none() {
        let setup = plan.setup(db, &mut tx).await?;
        setup.require()?;
        if let Some((key, epoch)) = setup.reusable {
            // Claim takeover after a crash between provisioning and pinning.
            let binding = link.handover.as_ref().ok_or_else(stale)?;
            let mut filter =
                doc! {"_id":&link.id,"status":"handover_pending","completed_user_service_id":null};
            filter.extend(links::claim_available_filter(Utc::now()));
            db.collection::<Document>(LINKS).update_one(filter,
                doc!{"$set":{"completed_user_service_id":&binding.reserved_service,"handover.key_id":key,"handover.epoch":epoch},
                    "$unset":{"completion_claim_id":"","completion_claim_at":""}}).await?;
        }
    }
    Ok(plan.slot.slug)
}

pub(crate) async fn finish_bound(db: &Database, link: &ConnectLink) -> AppResult<ConnectLink> {
    let mut tx = db.client().start_session().await?;
    tx.start_transaction().await?;
    let result=async {
        let current=db.collection::<ConnectLink>(LINKS).find_one_and_update(
            doc!{"_id":&link.id,"status":"handover_pending","expires_at":{"$gt":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(links::PINNED_GRACE_SECS))},
                "completed_user_service_id":&link.completed_user_service_id,"completion_claim_id":null},
            // The general completion audit reads scopes from the terminal view.
            doc!{"$set":{"status":"completed","completed_at":bson::DateTime::now(),"scopes":[]},"$unset":{"handover":"","last_error":"","last_error_at":""}})
            .session(&mut tx).await?.ok_or(AppError::ConnectLinkAlreadyCompleted)?;
        let plan=bound_plan(db,&mut tx,&current,true).await?;
        let binding=current.handover.as_ref().ok_or_else(stale)?;
        if plan.setup(db,&mut tx).await?.unsupported{return Err(unsupported())}
        let service=current.completed_user_service_id.as_deref().ok_or_else(stale)?;
        install(db,&mut tx,&plan,service,&binding.version,Some(binding)).await?;
        db.collection::<ConnectLink>(LINKS).find_one(doc!{"_id":&link.id}).session(&mut tx).await?.ok_or_else(stale)
    }.await;
    org_membership_authority::finish(tx, result).await
}

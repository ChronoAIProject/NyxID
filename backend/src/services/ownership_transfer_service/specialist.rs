//! Specialist-specific review and publication inside the ownership transaction.
use super::*;
use crate::{
    AppState,
    models::{
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
        nyxbot_channel::{COLLECTION_NAME as CHANNELS, NyxbotChannel},
        org_membership::{COLLECTION_NAME as MEMBERS, OrgRole},
        user_service::UserService,
    },
    services::{
        assistant_model_policy as policy, assistant_team_service as team,
        coordination_service::{LeaseStore, LeaseToken, cluster_lease_runtime},
        feature_flag_service as flags, org_channel_service as org,
        security_readiness_service as readiness,
        service_history::transaction::Transaction,
    },
};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) type PinCheck = for<'a> fn(
    &'a AppState,
    &'a AssistantAgent,
    &'a str,
) -> futures::future::BoxFuture<'a, Vec<Pin>>;

#[derive(Default, Clone)]
pub(crate) struct Options {
    pub state: Option<std::sync::Arc<AppState>>,
    pub memory: Option<bool>,
    pub handover_exclusions: Option<BTreeSet<String>>,
    pub takeover: bool,
    pub cancel: Option<Cancel>,
    pub pin_check: Option<PinCheck>,
    pub mappings: BTreeMap<String, String>,
}

type Cancel = for<'a> fn(&'a AppState, &'a str, &'a str) -> futures::future::BoxFuture<'a, ()>;

impl Options {
    pub(super) fn include_memory(&self) -> bool {
        self.memory.unwrap_or(true)
    }

    pub(super) fn accept_digest(
        &self,
        kind: ResourceKind,
        decision: &TransferDecision,
    ) -> AppResult<Option<String>> {
        if kind != ResourceKind::Specialist {
            if self.memory.is_some() || !self.mappings.is_empty() {
                return Err(AppError::ValidationError(
                    "Specialist options are unavailable for this asset".into(),
                ));
            }
            return Ok(None);
        }
        if let TransferDecision::Accept { recipient, .. } = decision {
            let bytes =
                serde_json::to_vec(&(&recipient.user_id, &self.mappings)).map_err(|_| invalid())?;
            return Ok(Some(hex::encode(Sha256::digest(bytes))));
        }
        Ok(None)
    }
}

fn invalid() -> AppError {
    AppError::Conflict("Specialist authority changed. Review a fresh transfer preview".into())
}

pub(crate) async fn replay(
    db: &Database,
    invitation: &str,
    recipient: &str,
    mappings: &BTreeMap<String, String>,
) -> AppResult<Option<OwnershipTransfer>> {
    let Some(receipt) = db
        .collection::<OwnershipTransfer>(TRANSFERS)
        .find_one(doc! {"invitation_id":invitation,"resource_kind":"specialist"})
        .await?
    else {
        return Ok(None);
    };
    if receipt.new_owner_user_id != recipient
        && !crate::services::org_service::is_admin(db, recipient, &receipt.new_owner_user_id)
            .await?
    {
        return Err(AppError::NotFound("Transfer unavailable".into()));
    }
    let bytes = serde_json::to_vec(&(recipient, mappings)).map_err(|_| invalid())?;
    let digest = hex::encode(Sha256::digest(bytes));
    if receipt.accepted_by.as_deref() != Some(recipient) {
        return Err(consent::receipt_conflict(&receipt, Some(recipient)));
    }
    if receipt.mapping_digest.as_deref() != Some(&digest) {
        return Err(AppError::Conflict(
            "This transfer has already been accepted".into(),
        ));
    }
    Ok(Some(receipt))
}

pub(crate) async fn gate(db: &Database, actor: &str) -> AppResult<()> {
    if !flags::personal_flag_enabled(db, actor, flags::SPECIALIST_TRANSFER).await? {
        return Err(AppError::Forbidden(
            "Specialist transfers are unavailable".into(),
        ));
    }
    readiness::require_serving(db, flags::SPECIALIST_TRANSFER).await
}

#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct Manifest {
    pub name: String,
    display_name: Option<String>,
    description: String,
    specialty: Option<String>,
    persona: Option<String>,
    voice_instructions: Option<String>,
    avatar: Option<serde_json::Value>,
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_fallback: Option<bool>,
    pub include_memory: bool,
    memory_count: usize,
    skills: Vec<Pin>,
    grants: Vec<Grant>,
    pub bots: Vec<Bot>,
    #[serde(skip)]
    pub(super) incomplete: Vec<NyxbotChannel>,
    organization: bool,
    #[serde(skip)]
    pub owner: String,
    #[serde(skip)]
    recipient_revision: Option<i64>,
    #[serde(skip)]
    pub(super) source: Box<AssistantAgent>,
}
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct Pin {
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visible: Option<bool>,
}
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
struct Target {
    id: String,
    slug: String,
    #[serde(skip)]
    catalog: Option<String>,
    #[serde(skip)]
    endpoint: String,
    #[serde(skip)]
    binding: Option<String>,
}
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
struct Grant {
    id: String,
    name: String,
    outcome: &'static str,
    platform: bool,
    operations: Option<usize>,
    guest_operations: Option<usize>,
    guest_level: Option<&'static str>,
    targets: Vec<Target>,
}
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct Bot {
    pub(super) id: String,
    pub(super) label: String,
    platform: String,
    pub routes_to_retire: u64,
    pub(super) blockers: Vec<String>,
    moves_oauth_credential: bool,
    #[serde(skip)]
    pub(super) setup_only: bool,
    #[serde(skip)]
    row: Box<NyxbotChannel>,
    #[serde(skip)]
    pub(super) asset: Box<TransferPreview>,
    #[serde(skip)]
    binding: Option<crate::models::org_channel::Binding>,
}
// Consent binds only the offered fields. Transient model notices, counters,
// approval refusals and timestamps change during routine execution.
pub(super) fn source_version(raw: &Document) -> Document {
    let mut version = Document::new();
    for key in [
        "_id",
        "user_id",
        "kind",
        "name",
        "display_name",
        "description",
        "specialty",
        "persona",
        "voice_instructions",
        "avatar",
        "model",
        "model_choice",
        "reasoning_effort",
        "owner_model_route",
        "channel_checking_notice",
        "memory",
        "skills",
        "skills_revision",
        "system_skill_overrides",
        "skill_metadata",
        "skillsets",
        "skillset_metadata",
        "grants",
        "guest_access",
        "operation_scopes",
        "guest_operation_scopes",
        "operation_scope_revisions",
        "guest_operation_scope_revisions",
        "machine_node_ids",
        "machine_access",
        "saved_login_ids",
    ] {
        if let Some(value) = raw.get(key) {
            version.insert(key, value.clone());
        }
    }
    version
}

// Bind identity and authority, including non-secret credential generations.
// Token bytes and transport observations do not identify the account.
pub(super) fn linked_bot_version(raw: &Document) -> Document {
    let mut version = Document::new();
    for key in [
        "_id",
        "user_id",
        "ownership_version",
        "guest_access_v1",
        "guest_access_v1_revision",
        "guest_skill_selection",
        "platform",
        "label",
        "credential_source",
        "connection_id",
        "forward_origin",
        "manager_instance",
        "x_events",
        "managed_setup",
        "platform_bot_id",
        "platform_bot_username",
        "webhook_registered",
        "app_id",
        "public_key",
        "status",
        "is_active",
    ] {
        if let Some(value) = raw.get(key) {
            version.insert(key, value.clone());
        }
    }
    for (field, keys) in [
        (
            "credential_continuity",
            &["generations", "shared_producers"][..],
        ),
        (
            "meta_binding",
            &[
                "operator_suspended",
                "grant_reconnect_required",
                "provider_revoked",
                "erasure_requested",
                "grant_id",
                "generation",
                "grant_start_generation",
                "grant_actor_id",
                "grant_subject_id",
                "app_id",
                "exclusive_routing_verified",
                "subscription",
            ][..],
        ),
    ] {
        if let Ok(data) = raw.get_document(field) {
            let mut identity = Document::new();
            for key in keys {
                if let Some(value) = data.get(*key) {
                    identity.insert(*key, value.clone());
                }
            }
            version.insert(field, identity);
        }
    }
    version
}

// Assignment authority always belongs to the specialist, even for a bot left behind.
enum LinkBlocker {
    Incomplete,
    PlatformBot,
}
impl LinkBlocker {
    fn message(self) -> &'static str {
        match self {
            Self::Incomplete => "Resolve the incomplete channel assignment or unlink it",
            Self::PlatformBot => "Unlink the platform bot before transferring",
        }
    }
}

fn link_filter(agent: &str) -> Document {
    doc! {"agent_id":agent,"status":{"$ne":"disconnected"}}
}

pub(super) async fn eligible(
    db: &Database,
    tx: &mut ClientSession,
    target: &UserService,
) -> AppResult<bool> {
    if target.credential_binding.as_deref() != Some("platform")
        && target.credential_binding.as_deref() != Some("platform_key")
    {
        return Ok(true);
    }
    let Some(id) = target.catalog_service_id.as_ref() else {
        return Ok(false);
    };
    let Some(service) = db
        .collection::<DownstreamService>(SERVICES)
        .find_one(doc! {"_id":id,"is_active":true})
        .session(tx)
        .await?
    else {
        return Ok(false);
    };
    crate::services::platform_key_service::available(db, &service, &target.user_id).await
}

fn outcome_for(id: &str, targets: &[Target]) -> &'static str {
    if targets.iter().any(|t| t.id == id) {
        "keep"
    } else if targets.is_empty() {
        "drop"
    } else {
        "map"
    }
}

async fn grants(
    db: &Database,
    tx: &mut ClientSession,
    a: &AssistantAgent,
    destination: Option<&str>,
    material: &mut Vec<Document>,
) -> AppResult<Vec<Grant>> {
    let mut result = Vec::new();
    let services = db.collection::<UserService>(USER_SERVICES);
    let grant = |id: &str, name: String, outcome, platform, targets| Grant {
        id: id.into(),
        name,
        outcome,
        platform,
        targets,
        operations: a.operation_scopes.get(id).map(|s| s.operations.len()),
        guest_operations: a.guest_operation_scopes.get(id).map(|s| s.operations.len()),
        guest_level: Some(a.guest_access.get(id).copied().unwrap_or_default().as_str()),
    };
    for id in &a.grants.service_ids {
        let Some(source) = services
            .find_one(doc! {"_id":id,"is_active":true})
            .session(&mut *tx)
            .await?
        else {
            result.push(grant(id, id.clone(), "drop", false, vec![]));
            continue;
        };
        material.push(doc!{"source":id,"owner":&source.user_id,"catalog":&source.catalog_service_id,"slug":&source.slug});
        let Some(destination) = destination else {
            result.push(grant(id, source.slug, "recipient", false, vec![]));
            continue;
        };
        let mut filter = doc! {"user_id":destination,"is_active":true};
        if let Some(catalog) = &source.catalog_service_id {
            filter.insert("catalog_service_id", catalog);
        } else {
            filter.extend(doc! {"catalog_service_id":null,"slug":&source.slug});
        }
        let mut cursor = services
            .find(filter)
            .sort(doc! {"_id":1})
            .session(&mut *tx)
            .await?;
        let rows: Vec<_> = cursor.stream(&mut *tx).try_collect().await?;
        let mut targets = Vec::new();
        for row in rows {
            if eligible(db, tx, &row).await? {
                targets.push(Target {
                    id: row.id,
                    slug: row.slug,
                    catalog: row.catalog_service_id,
                    endpoint: row.endpoint_id,
                    binding: row.credential_binding,
                });
            }
        }
        let outcome = outcome_for(id, &targets);
        result.push(grant(id, source.slug, outcome, false, targets));
    }
    for id in &a.grants.platform_service_ids {
        let catalog = db
            .collection::<DownstreamService>(SERVICES)
            .find_one(doc! {"_id":id,"is_active":true})
            .session(&mut *tx)
            .await?;
        let Some(destination) = destination else {
            result.push(grant(
                id,
                catalog.map(|s| s.name).unwrap_or_else(|| id.clone()),
                "recipient",
                true,
                vec![],
            ));
            continue;
        };
        let keep = if let Some(service) = &catalog {
            crate::services::platform_key_service::available(db, service, destination).await?
        } else {
            false
        };
        result.push(grant(
            id,
            catalog.map(|s| s.name).unwrap_or_else(|| id.clone()),
            if keep { "keep" } else { "drop" },
            true,
            vec![],
        ));
    }
    for (present, id) in [
        (a.grants.account_read, "account_read"),
        (
            !a.machine_node_ids.is_empty() || a.machine_access.is_some(),
            "machines",
        ),
        (!a.saved_login_ids.is_empty(), "saved_logins"),
    ] {
        if present {
            let mut dropped = grant(id, id.into(), "drop", false, vec![]);
            dropped.guest_level = None;
            result.push(dropped);
        }
    }
    Ok(result)
}

pub(crate) async fn pins(
    a: &AssistantAgent,
    reader: Option<&impl crate::services::agent_skill_service::OrnnReader>,
) -> Vec<Pin> {
    let mut result = Vec::new();
    for skill in &a.skills {
        let visible = if let Some(reader) = reader {
            crate::services::agent_skill_service::preview_pinned(reader, skill)
                .await
                .is_ok()
        } else {
            false
        };
        result.push(Pin {
            name: skill.name.clone(),
            version: skill.version.clone(),
            visible: Some(visible),
        });
    }
    for set in &a.skillsets {
        let visible = if let Some(reader) = reader {
            crate::services::agent_skillset_service::preview(
                reader,
                &set.skillset_id,
                &set.version,
                Some((&set.digest, &set.instructions_sha256)),
                true,
            )
            .await
            .is_ok_and(|p| p.reference == *set)
        } else {
            false
        };
        result.push(Pin {
            name: set.name.clone(),
            version: set.version.clone(),
            visible: Some(visible),
        });
    }
    result
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn review(
    db: &Database,
    tx: &mut ClientSession,
    raw: &Document,
    dest: &User,
    options: &Options,
    leases: &[LeaseToken],
    material: &mut Vec<Document>,
    blockers: &mut Vec<String>,
) -> AppResult<Manifest> {
    let a: AssistantAgent = bson::from_document(raw.clone()).map_err(|_| invalid())?;
    let organization = dest.user_type == UserType::Org;
    material.push(doc! {"include_memory":options.include_memory(),"organization":organization});
    if organization {
        let member = db
            .collection::<Document>(MEMBERS)
            .find_one(doc! {"org_user_id":&dest.id,"member_user_id":&a.user_id,"revoked_at":null})
            .projection(doc! {"_id":1,"joined_at":1,"role":1,"eligibility_revision":1})
            .session(&mut *tx)
            .await?
            .ok_or_else(|| AppError::Forbidden("Active organization membership required".into()))?;
        material.push(member);
    }
    let skills = a
        .skills
        .iter()
        .map(|s| Pin {
            name: s.name.clone(),
            version: s.version.clone(),
            visible: None,
        })
        .chain(a.skillsets.iter().map(|s| Pin {
            name: s.name.clone(),
            version: s.version.clone(),
            visible: None,
        }))
        .collect();
    let grants = grants(db, tx, &a, None, material).await?;
    let choice = a.model_choice.as_deref().unwrap_or(&a.model);
    let mut bots = Vec::new();
    let mut incomplete = Vec::new();
    let mut cursor = db
        .collection::<Document>(CHANNELS)
        .find(link_filter(&a.id))
        .sort(doc! {"_id":1})
        .session(&mut *tx)
        .await?;
    let links: Vec<_> = cursor.stream(&mut *tx).try_collect().await?;

    for raw_link in links {
        let row: NyxbotChannel = bson::from_document(raw_link.clone()).map_err(|_| invalid())?;
        let id = &row.channel_bot_id;
        if row.status != "active" && !options.takeover {
            blockers.push(
                "Finish setup or unlink incomplete channel assignments before transferring".into(),
            );
            continue;
        }
        material.push(doc!{"link":&row.id,"agent":&row.agent_id,"user":&row.user_id,"bot":id,"status":&row.status,
            "owner":&row.bot_owner_id,"generation":raw_link.get_i64("bot_ownership_version").unwrap_or(0),
            "org_specialist":row.org_specialist.is_some()});
        if row.user_id != a.user_id
            || row
                .bot_owner_id
                .as_ref()
                .is_some_and(|owner| owner != &a.user_id)
        {
            blockers.push("Unlink bots owned by another account before transferring".into());
            continue;
        }
        if options.takeover && row.status != "active" && row.org_specialist.is_none() {
            material.push(doc! {"route":&row.route_id, "policy":row.execution_policy_revision});
            incomplete.push(row);
            continue;
        }
        let Some(bot) = db
            .collection::<ChannelBot>(BOTS)
            .find_one(doc! {"_id":id,"user_id":&a.user_id})
            .session(&mut *tx)
            .await?
        else {
            blockers.push("Unlink missing or externally owned bots before transferring".into());
            continue;
        };
        if !bot.is_active {
            blockers.push("Unlink inactive bots before transferring".into());
            continue;
        }
        let asset = Box::pin(inspect(
            db,
            tx,
            None,
            ResourceKind::ChannelBot,
            id,
            &dest.id,
            None,
            options,
            leases,
        ))
        .await?;
        if raw_link.get_i64("bot_ownership_version").unwrap_or(0) != bot.ownership_version
            || row.org_specialist.is_some()
        {
            blockers.push(LinkBlocker::Incomplete.message().into());
        }

        if crate::services::platform_bot_authority::refuse_platform_bot(db, id)
            .await
            .is_err()
        {
            blockers.push(LinkBlocker::PlatformBot.message().into());
        }
        if options.handover_exclusions.is_none() {
            blockers.extend(asset.blockers.iter().cloned());
        }
        // An excluded bot only participates in assignment and unlink checks.
        material.push(
            doc! {"active":bot.is_active,"owner":&bot.user_id,"generation":bot.ownership_version},
        );
        let setup_only = options.takeover && super::takeover::personal_oauth(&bot.platform, &asset);
        if !setup_only
            && !options
                .handover_exclusions
                .as_ref()
                .is_some_and(|excluded| excluded.contains(id))
        {
            material.push(doc! {"bot_version":&asset.version,"route":&row.route_id,
            "transport":&row.transport,"policy":row.execution_policy_revision});
        }
        bots.push(Bot {
            setup_only,
            id: id.clone(),
            label: asset.name.clone(),
            platform: row.platform.clone(),
            routes_to_retire: asset.routes_to_retire,
            blockers: asset.blockers.clone(),
            moves_oauth_credential: asset.moves_oauth_credential,
            row: Box::new(row),
            asset: Box::new(asset),
            binding: None,
        });
    }
    let plan = Manifest {
        name: a.name.clone(),
        display_name: a.display_name.clone(),
        description: a.description.clone(),
        specialty: a.specialty.clone(),
        persona: a.persona.clone(),
        voice_instructions: a.voice_instructions.clone(),
        avatar: a
            .avatar
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| invalid())?,
        model: choice.into(),
        model_fallback: None,
        include_memory: options.include_memory(),
        memory_count: a.memory.len(),
        skills,
        grants,
        bots,
        incomplete,
        organization,
        owner: a.user_id.clone(),
        recipient_revision: None,
        source: Box::new(a),
    };

    Ok(plan)
}

#[derive(Clone, Copy)]
pub(super) struct Demand {
    pub specialists: u64,
    pub bots: u64,
}
impl Demand {
    fn single(plan: &Manifest) -> Self {
        Self {
            specialists: 1,
            bots: plan.bots.len() as u64,
        }
    }
}

pub(super) async fn capacity_blockers(
    db: &Database,
    tx: &mut ClientSession,
    dest: &str,
    capacity: u32,
    demand: Demand,
) -> AppResult<Vec<String>> {
    use crate::models::assistant_settings::{AssistantSettings, COLLECTION_NAME as SETTINGS};
    let mut blockers = vec![];
    let limit = db
        .collection::<AssistantSettings>(SETTINGS)
        .find_one(doc! {"_id":dest})
        .session(&mut *tx)
        .await?
        .unwrap_or_else(|| AssistantSettings::defaults(dest))
        .max_live_subagents;
    let agents = db.collection::<AssistantAgent>(AGENTS);
    if agents
        .count_documents(team::live_specialists_filter(dest))
        .session(&mut *tx)
        .await?
        + demand.specialists
        > limit.max(0) as u64
    {
        blockers.push("The destination has reached its specialist limit".into());
    }
    if demand.bots > 0 {
        let bots = db
            .collection::<Document>(BOTS)
            .count_documents(doc! {"user_id":dest,"is_active":true})
            .session(tx)
            .await?;
        if bots + demand.bots > u64::from(capacity) {
            blockers.push("The destination has insufficient bot capacity".into());
        }
    }
    Ok(blockers)
}

async fn check_name(
    db: &Database,
    tx: &mut ClientSession,
    dest: &str,
    name: &str,
    blockers: &mut Vec<String>,
) -> AppResult<()> {
    if db
        .collection::<AssistantAgent>(AGENTS)
        .find_one(doc! {"user_id":dest,"kind":"specialist","name":name,"destroyed_at":null})
        .session(tx)
        .await?
        .is_some()
    {
        blockers.push("A specialist with this name already exists at the destination".into());
    }
    Ok(())
}

// Run all external checks once, after matching the exact invitation. Only
// source consent and the selected local authorities are fenced by the write.
pub(crate) async fn recipient_review(
    db: &Database,
    offer: &crate::models::ownership_transfer::PendingTransfer,
    recipient: &str,
    options: &Options,
    capacity: u32,
) -> AppResult<TransferPreview> {
    let mut preview = Box::pin(preview_with_platform(
        db,
        None,
        &offer.actor_user_id,
        None,
        offer.first_party_human,
        ResourceKind::Specialist,
        &offer.resource_id,
        &offer.new_owner_user_id,
        capacity,
        access::OwnershipPlatformAccess::Absent,
        options,
    ))
    .await?;
    if preview.version != offer.preview_version {
        return Err(invalid());
    }
    let demand = Demand::single(preview.specialist.as_ref().ok_or_else(invalid)?);
    prepare_recipient(
        db,
        &mut preview,
        recipient,
        options,
        Some((capacity, demand)),
    )
    .await?;
    Ok(preview)
}

pub(super) async fn prepare_recipient(
    db: &Database,
    preview: &mut TransferPreview,
    recipient: &str,
    options: &Options,
    limits: Option<(u32, Demand)>,
) -> AppResult<()> {
    let dest = &preview.new_owner_user_id;
    let plan = preview.specialist.as_mut().ok_or_else(invalid)?;
    if plan.organization {
        if !crate::services::org_service::is_admin(db, recipient, dest).await? {
            return Err(invalid());
        }
        crate::services::org_agent_service::require_creation_enabled(db, recipient).await?;
    } else if recipient != dest {
        return Err(invalid());
    }
    let mut session = db.client().start_session().await?;
    if let Some((capacity, demand)) = limits {
        preview
            .blockers
            .extend(capacity_blockers(db, &mut session, dest, capacity, demand).await?);
    }
    check_name(db, &mut session, dest, &plan.name, &mut preview.blockers).await?;
    plan.grants = grants(db, &mut session, &plan.source, Some(dest), &mut Vec::new()).await?;
    if plan.organization {
        let acl = crate::services::org_agent_service::access(db, recipient, dest).await?;
        plan.recipient_revision = Some(acl.eligibility_revision());
        for grant in &mut plan.grants {
            grant.targets.retain(|t| acl.allows_resource(&t.id));
            if !grant.platform {
                grant.outcome = outcome_for(&grant.id, &grant.targets);
            }
        }
    }
    let candidate = destination_agent(plan, recipient, dest, &options.mappings)?;
    if plan.organization {
        Box::pin(crate::services::org_agent_service::validate_grants(
            db, recipient, &candidate,
        ))
        .await?;
    }
    if !plan.skills.is_empty() {
        if let (Some(check), Some(state)) = (options.pin_check, options.state.as_deref()) {
            plan.skills = check(state, &candidate, recipient).await;
        }
        if plan.skills.iter().any(|s| s.visible != Some(true)) {
            preview
                .blockers
                .push("Publish or remove skills unavailable to the destination".into());
        }
    }
    let fallback = candidate.owner_model_route.as_ref().is_some_and(|route| {
        route
            .connection_id
            .as_ref()
            .is_some_and(|id| !candidate.grants.service_ids.contains(id))
    }) || team::validate_agent_model(db, recipient, &candidate, &plan.model)
        .await
        .is_err();
    plan.model_fallback = Some(fallback);
    if plan.organization && !plan.bots.is_empty() {
        let enabled = flags::resolve_enabled_features(db, dest, recipient, OrgRole::Admin)
            .await?
            .iter()
            .any(|k| k == org::FLAG)
            && readiness::require_serving(db, org::FLAG).await.is_ok();
        for bot in &mut plan.bots {
            let mut moved = db
                .collection::<ChannelBot>(BOTS)
                .find_one(doc! {"_id":&bot.id,"user_id":&plan.owner,"is_active":true})
                .await?
                .ok_or_else(invalid)?;
            moved.user_id = dest.clone();
            if enabled {
                bot.binding = org::link_target(db, recipient, &moved, &candidate)
                    .await
                    .ok()
                    .flatten();
            }
            if bot.binding.is_none() {
                preview
                    .blockers
                    .push("Organization specialist channels are unavailable".into());
            }
        }
    }
    Ok(())
}

pub(super) async fn prepare_acceptance(
    db: &Database,
    options: &Options,
    decision: &TransferDecision,
    request_id: &str,
    capacity: u32,
    version: &str,
) -> AppResult<Manifest> {
    let TransferDecision::Accept {
        invitation_id,
        recipient,
        ..
    } = decision
    else {
        return Err(invalid());
    };
    let recipient = &recipient.user_id;
    let offer = consent::for_recipient(db, invitation_id, recipient).await?;
    if offer.request_id != request_id
        || offer.resource_kind != "specialist"
        || offer.preview_version != version
    {
        return Err(invalid());
    }
    let preview = Box::pin(recipient_review(db, &offer, recipient, options, capacity)).await?;
    if !preview.blockers.is_empty() {
        return Err(AppError::Conflict(preview.blockers.join(". ")));
    }
    preview.specialist.ok_or_else(invalid)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn cancel_after_leasing(
    db: &Database,
    options: &Options,
    decision: &TransferDecision,
    request_id: &str,
    destination: &str,
    version: &str,
    plan: &Manifest,
    leases: &[LeaseToken],
) -> AppResult<()> {
    let TransferDecision::Accept {
        invitation_id,
        recipient,
        enforce_admin_mfa,
        ..
    } = decision
    else {
        return Err(invalid());
    };
    let mut check = db.client().start_session().await?;
    check.start_transaction().await?;
    let current = Box::pin(inspect(
        db,
        &mut check,
        None,
        ResourceKind::Specialist,
        &plan.source.id,
        destination,
        None,
        options,
        leases,
    ))
    .await?;
    if current.version != version || !current.blockers.is_empty() {
        return Err(invalid());
    }
    require_leases(&current, leases)?;
    // This claim only validates live consent. Publication makes the real claim.
    let claim = consent::claim(
        db,
        &mut check,
        request_id,
        invitation_id,
        &recipient.user_id,
        destination,
        *enforce_admin_mfa,
    )
    .await;
    if let Err(error) = claim {
        return Err(match error {
            AppError::DatabaseError(e) if e.contains_label("TransientTransactionError") => {
                invalid()
            }
            AppError::NotFound(_) => invalid(),
            other => other,
        });
    }
    check.abort_transaction().await?;
    let cancel = options.cancel.ok_or_else(invalid)?;
    cancel(
        options.state.as_deref().ok_or_else(invalid)?,
        &plan.owner,
        &plan.source.id,
    )
    .await;
    Ok(())
}

fn destination_agent(
    plan: &Manifest,
    recipient: &str,
    destination: &str,
    mappings: &BTreeMap<String, String>,
) -> AppResult<AssistantAgent> {
    let old = &plan.source;
    let mut a = old.as_ref().clone();
    a.id = Uuid::new_v4().to_string();
    a.user_id = destination.into();
    a.created_by = recipient.into();
    a.home_conversation_id = None;
    a.org_maintainer_user_ids = plan.organization.then(|| vec![recipient.to_owned()]);
    a.org_user_ids = a.org_maintainer_user_ids.clone();
    a.channel_link_revision = 0;
    a.coordinator_workspaces.clear();
    a.org_access_revision = 0;
    a.org_use_revision = 0;
    a.org_maintain_revision = 0;
    a.skills_revision = 0;
    a.guest_model_notices.clear();
    a.guest_approval_refusals.clear();
    a.access_mode_override = None;
    a.machine_node_ids.clear();
    a.machine_access = None;
    a.saved_login_ids.clear();
    a.grants = Default::default();
    a.operation_scopes.clear();
    a.guest_access.clear();
    a.guest_operation_scopes.clear();
    a.guest_operation_scope_revisions.clear();
    a.operation_scope_revisions.clear();
    if !plan.include_memory {
        a.memory.clear();
    }
    a.created_at = Utc::now();
    a.updated_at = a.created_at;
    let mut used = BTreeSet::new();
    let mut selected = 0;
    for grant in &plan.grants {
        let id = &grant.id;
        let target = match grant.outcome {
            "keep" => id,
            "map" => {
                let Some(target) = mappings.get(id) else {
                    continue;
                };
                if !grant.targets.iter().any(|r| r.id == *target) {
                    return Err(invalid());
                }
                selected += 1;
                target
            }
            _ => continue,
        };
        if !used.insert(target) {
            return Err(invalid());
        }
        if grant.platform {
            a.grants.platform_service_ids.push(target.clone())
        } else {
            a.grants.service_ids.push(target.clone())
        }
        if let Some(level) = old.guest_access.get(id) {
            a.guest_access.insert(target.clone(), *level);
        }
        for (from, to) in [
            (&old.operation_scopes, &mut a.operation_scopes),
            (&old.guest_operation_scopes, &mut a.guest_operation_scopes),
        ] {
            if let Some(scope) = from.get(id) {
                let mut scope = scope.clone();
                scope.revision = 0;
                to.insert(target.clone(), scope);
            }
        }
    }
    if selected != mappings.len() {
        return Err(invalid());
    }
    if plan.model_fallback == Some(true) {
        a.model = policy::legacy_default(policy::AUTO).into();
        a.model_choice = None;
        a.reasoning_effort = None;
        a.owner_model_route = None;
    }
    Ok(a)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn stage(
    db: &Database,
    tx: &mut Transaction,
    plan: &Manifest,
    current: &Manifest,
    options: &Options,
    decision: &TransferDecision,
    dest: &str,
    keys: Option<&crate::crypto::aes::EncryptionKeys>,
    now: bson::DateTime,
    capacity: u32,
) -> AppResult<String> {
    let TransferDecision::Accept { recipient, .. } = decision else {
        return Err(invalid());
    };
    // The ownership transaction already wrote the destination User. Ordinary
    // creation and every competing acceptance also write that same document.
    let mut blockers = capacity_blockers(db, tx, dest, capacity, Demand::single(plan)).await?;
    check_name(db, tx, dest, &plan.name, &mut blockers).await?;
    if !blockers.is_empty() {
        return Err(AppError::Conflict(blockers.join(". ")));
    }
    let recipient = &recipient.user_id;
    let agent = destination_agent(plan, recipient, dest, &options.mappings)?;
    if plan.organization {
        for person in [&plan.owner, recipient] {
            let mut filter = doc! {"member_user_id":person,"org_user_id":dest,"revoked_at":null};
            if person == recipient {
                let revision = plan.recipient_revision.ok_or_else(invalid)?;
                filter.insert("role", "admin");
                if revision == 0 {
                    filter.insert(
                        "$or",
                        vec![
                            doc! {"eligibility_revision":0_i64},
                            doc! {"eligibility_revision":{"$exists":false}},
                        ],
                    );
                } else {
                    filter.insert("eligibility_revision", revision);
                }
            }
            if db
                .collection::<Document>(MEMBERS)
                .update_one(filter, doc! {"$inc":{"ownership_transfer_revision":1_i64}})
                .session(&mut **tx)
                .await?
                .matched_count
                != 1
            {
                return Err(invalid());
            }
        }
    }
    for id in &agent.grants.service_ids {
        let target = plan
            .grants
            .iter()
            .flat_map(|grant| &grant.targets)
            .find(|target| target.id == *id)
            .ok_or_else(invalid)?;
        if db
            .collection::<Document>(USER_SERVICES)
            .update_one(
                doc! {"_id":id,"user_id":dest,"is_active":true,"slug":&target.slug,"catalog_service_id":&target.catalog,"endpoint_id":&target.endpoint,"credential_binding":&target.binding},
                doc! {"$inc":{"ownership_transfer_revision":1_i64}},
            )
            .session(&mut **tx)
            .await?
            .matched_count
            != 1
        {
            return Err(invalid());
        }
    }
    Box::pin(team::retire_specialist_in_session(db, tx, &current.source)).await?;
    crate::services::channel_thread_follow_service::release_agent_in_session(
        db,
        &plan.owner,
        &plan.source.id,
        tx,
    )
    .await?;
    db.collection::<AssistantAgent>(AGENTS)
        .insert_one(&agent)
        .session(&mut **tx)
        .await?;
    // Retire the keys and gateway registration in this transaction's snapshot.
    for link in &current.incomplete {
        let state = options.state.as_deref().ok_or_else(invalid)?;
        Box::pin(
            crate::services::nyxbot_channel_connection_service::retire_transfer_assignment(
                state, tx, link,
            ),
        )
        .await?;
    }
    for bot in &current.bots {
        let prepared = plan
            .bots
            .iter()
            .find(|b| b.id == bot.id && b.row.id == bot.row.id);
        let state = options.state.as_deref().ok_or_else(invalid)?;
        if prepared.is_some() && bot.setup_only {
            return Err(invalid());
        }
        if prepared.is_some() {
            super::move_asset(db, tx, &bot.asset, keys, None, now).await?;
        }
        Box::pin(
            crate::services::nyxbot_channel_connection_service::stage_transfer(
                state,
                tx,
                &bot.row,
                recipient,
                &agent,
                prepared.and_then(|b| b.binding.clone()),
                prepared.is_some(),
            ),
        )
        .await?;
    }
    Ok(agent.id)
}

pub(super) fn connection_slug(plan: &Manifest, id: &str) -> Option<String> {
    plan.grants
        .iter()
        .find(|g| !g.platform && g.id == id && g.name != id)
        .map(|g| g.name.clone())
}

pub(super) fn kept_connection(plan: &Manifest, id: &str) -> bool {
    plan.grants
        .iter()
        .any(|g| !g.platform && g.id == id && g.outcome == "keep")
}

pub(super) fn show_selected_grants(
    plan: &mut Manifest,
    items: &[crate::models::ownership_transfer::HandoverItem],
    recipient_preview: Option<&str>,
) {
    plan.bots.retain(|bot| {
        items
            .iter()
            .any(|i| i.kind == "channel_bot" && i.source_id == bot.id)
    });
    for grant in &mut plan.grants {
        if !grant.platform && plan.source.grants.service_ids.contains(&grant.id) {
            grant.targets.clear();
            grant.outcome = if grant.outcome == "keep" {
                "keep"
            } else if items
                .iter()
                .any(|i| i.kind == "connection" && i.source_id == grant.id)
            {
                "map"
            } else {
                "drop"
            };
            if let Some(preview) = recipient_preview
                && grant.outcome != "map"
            {
                if grant.name == grant.id {
                    grant.name.clear();
                }
                grant.id = super::handover::opaque_connection(preview, &grant.id);
            }
        }
    }
}

pub(super) async fn map_moved_grants(
    db: &Database,
    tx: &mut ClientSession,
    plan: &mut Manifest,
    recipient: &str,
    dest: &str,
    moved: &HashMap<String, String>,
) -> AppResult<BTreeMap<String, String>> {
    let acl = if plan.organization {
        Some(crate::services::org_agent_service::access(db, recipient, dest).await?)
    } else {
        None
    };
    let mut mapped = BTreeMap::new();
    for grant in &mut plan.grants {
        if grant.platform
            || grant.outcome == "keep"
            || !plan.source.grants.service_ids.contains(&grant.id)
        {
            continue;
        }
        grant.targets.clear();
        grant.outcome = "drop";
        let Some(id) = moved.get(&grant.id) else {
            continue;
        };
        if acl.as_ref().is_some_and(|a| {
            !a.allows_resource(id) || Some(a.eligibility_revision()) != plan.recipient_revision
        }) {
            return Err(invalid());
        }
        let row = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! {"_id":id,"user_id":dest,"slug":&grant.name,"is_active":true})
            .session(&mut *tx)
            .await?
            .ok_or_else(invalid)?;
        grant.targets.push(Target {
            id: id.clone(),
            slug: row.slug,
            catalog: row.catalog_service_id,
            endpoint: row.endpoint_id,
            binding: row.credential_binding,
        });
        grant.outcome = "map";
        mapped.insert(grant.id.clone(), id.clone());
    }
    Ok(mapped)
}

pub(super) async fn audit(
    db: &Database,
    tx: &mut ClientSession,
    receipt: &OwnershipTransfer,
    plan: &Manifest,
    options: &Options,
    sender: &crate::services::audit_service::AuditActor,
    accepting: &crate::services::audit_service::AuditActor,
) -> AppResult<()> {
    use crate::services::audit_service;
    let kept = plan.grants.iter().filter(|g| g.outcome == "keep").count();
    let mapped = options.mappings.len();
    for (owner, actor) in [
        (&receipt.previous_owner_user_id, sender),
        (&receipt.new_owner_user_id, accepting),
    ] {
        audit_service::log_actor_event_in_transaction(db,tx,actor,"admin_ownership_transferred",serde_json::json!({
            "owner_user_id":owner,"transfer_id":receipt.id,"resource_kind":"specialist","resource_id":receipt.resource_id,
            "previous_owner_user_id":receipt.previous_owner_user_id,"new_owner_user_id":receipt.new_owner_user_id,
            "accepted_by":receipt.accepted_by,"destination_agent_id":receipt.destination_agent_id,
            "retired_routes":receipt.retired_routes,"bots":plan.bots.len(),"skills":plan.skills.len(),
            "memory_count":if plan.include_memory{plan.memory_count}else{0},"kept":kept,"mapped":mapped,
            "dropped":plan.grants.len()-kept-mapped,"outcome":"accepted"
        })).await?;
    }
    Ok(())
}

pub(crate) async fn acquire_leases(
    db: &Database,
    kind: ResourceKind,
    id: &str,
    _owner: &str,
) -> AppResult<Vec<LeaseToken>> {
    let ids = match kind {
        ResourceKind::Automation | ResourceKind::Service | ResourceKind::Connection => {
            return Ok(vec![]);
        }
        ResourceKind::ChannelBot => vec![id.to_owned()],
        ResourceKind::Specialist => {
            db.collection::<NyxbotChannel>(CHANNELS)
                .find(link_filter(id))
                .await?
                .map_ok(|r| r.channel_bot_id)
                .try_collect()
                .await?
        }
    };
    let keys: BTreeSet<_> = db
        .collection::<Document>(BOTS)
        .find(doc! {"_id":{"$in":ids},"is_active":true,"platform":"x"})
        .projection(doc! {"connection_id":1})
        .await?
        .try_filter_map(|r| async move { Ok(r.get_str("connection_id").ok().map(str::to_owned)) })
        .try_collect()
        .await?;
    let mut leases = Vec::new();
    let source = (kind == ResourceKind::Specialist).then(|| format!("ownership:specialist:{id}"));
    for name in source.into_iter().chain(
        keys.iter()
            .map(|key| crate::services::user_token_service::user_api_key_refresh_lease_name(key)),
    ) {
        match cluster_lease_runtime().acquire(db, &name).await {
            Ok(Some(lease)) => leases.push(lease),
            result => {
                for lease in &leases {
                    let _ = LeaseStore::release(db, lease).await;
                }
                result?;
                return Err(AppError::Conflict(
                    "The resource or its credential is busy. Retry the transfer shortly".into(),
                ));
            }
        }
    }
    Ok(leases)
}

pub(super) fn require_leases(review: &TransferPreview, leases: &[LeaseToken]) -> AppResult<()> {
    if let Some(plan) = &review.specialist {
        for bot in &plan.bots {
            require_leases(&bot.asset, leases)?;
        }
    }
    if let Some(id) = &review.oauth_credential_id
        && !leases.iter().any(|l| {
            l.name == crate::services::user_token_service::user_api_key_refresh_lease_name(id)
        })
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn renew<T: Send>(
    db: &Database,
    leases: &[LeaseToken],
    work: impl std::future::Future<Output = T> + Send,
) -> Option<T> {
    if let Some((lease, rest)) = leases.split_first() {
        cluster_lease_runtime()
            .run_while_renewed(db, lease, Box::pin(renew(db, rest, work)))
            .await
            .flatten()
    } else {
        Some(work.await)
    }
}

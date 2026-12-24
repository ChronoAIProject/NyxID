//! Resolve only owned agents and resources already visible to this person.
use super::{
    schema::{Agent, Kind},
    *,
};
use crate::{
    models::{
        api_key,
        assistant_agent::{AgentGrants, AgentKind, AssistantAgent},
        assistant_agent_credential,
        assistant_settings::AccessMode,
        catalog_skill_revision::SkillReference,
        guild_share, node,
    },
    services::{
        agent_operation_scope_service as scopes, agent_skill_service,
        assistant_continuation::canonical_digest, assistant_model_policy as policy,
        assistant_platform_model, assistant_settings_service,
        assistant_system_skills_service as system, assistant_team_service as team,
        machine_access_service, machine_service, mcp_service, platform_model_service as models,
    },
};
use std::collections::{BTreeMap, HashSet};

struct Inventory {
    agents: Vec<AssistantAgent>,
    keys: BTreeMap<String, api_key::ApiKey>,
    machines: BTreeMap<String, Value>,
    skills: BTreeMap<String, SkillReference>,
    services: BTreeMap<String, mcp_service::McpToolService>,
    models: BTreeMap<String, Value>,
    organizations: Vec<Value>,
    shares: BTreeMap<String, guild_share::Share>,
    system: Option<system::Context>,
    mode: AccessMode,
    model_policy: bool,
    worker_available: bool,
    remaining: usize,
}

fn named(id: &str, name: &str) -> Value {
    json!({"id":id,"name":name})
}

fn skill(pin: &SkillReference) -> Value {
    json!({"id":pin.skill_id,"name":pin.name,"version":pin.version,"disabled":pin.disabled})
}

fn service(
    s: &mcp_service::McpToolService,
    selected: Option<&[String]>,
    scope: Option<&crate::models::agent_operation_scope::OperationScopes>,
) -> Value {
    let mut operations: Vec<_> = s
        .endpoints
        .iter()
        .filter(|e| {
            selected.is_none_or(|ids| ids.contains(&e.endpoint_id))
                && scope.is_none_or(|rules| scopes::endpoint_visible(rules, s, e))
        })
        .map(|e| {
            json!({"id":e.endpoint_id,"name":e.name,"method":e.method,"path":e.path,
            "generation":mcp_service::producer_operation_generation(s,e)})
        })
        .collect();
    operations.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    let scoped = scope
        .is_some_and(|rules| scopes::is_scoped(rules, &s.service_id, scopes::mcp_catalog_id(s)));
    json!({"id":s.service_id,"name":s.service_name,"operations":operations,"all_operations":selected.is_none()&&!scoped})
}

async fn model_choices(
    db: &Database,
    owner: &str,
    active: bool,
) -> Result<BTreeMap<String, Value>> {
    let mut result = BTreeMap::new();
    let rules = if active {
        policy::for_agent(db, owner, owner).await?
    } else {
        vec![]
    };
    if active {
        for id in [policy::AUTO, policy::THINKING] {
            result.insert(id.to_owned(), named(id, id));
        }
    }
    for id in [assistant_nyxagent::DEFAULT_MODEL, "nyxagent/research"] {
        if policy::allowed(&rules, id) {
            result.insert(id.to_owned(), named(id, id));
        }
    }
    if flags::personal_flag_enabled(db, owner, models::FLAG).await?
        && assistant_platform_model::require_ready(db).await.is_ok()
    {
        let snapshot = models::EntitlementSnapshot::load(db, owner).await?;
        let allowed = rules.iter().find_map(|r| r.allowed_models.as_deref());
        for m in models::list_authorized(db, &snapshot, None, allowed, None, 100).await? {
            if let Some(offering) = m.billing_service_id {
                result.insert(m.public_id.clone(),json!({"id":m.public_id,"name":m.display_name,
                    "offering":offering,"revision":m.revision,"authorization_revision":m.authorization_revision}));
            }
        }
    }
    Ok(result)
}

async fn connected(db: &Database, owner: &str) -> Result<BTreeMap<String, api_key::ApiKey>> {
    let keys: Vec<_> = db
        .collection::<api_key::ApiKey>(api_key::COLLECTION_NAME)
        .find(
            doc! {"user_id":owner,"is_active":true,"purpose":{"$in":["general",null]},
            "assistant_group_id":null,"assistant_agent_owner_id":null,
            "$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::now()}}]},
        )
        .await?
        .try_collect()
        .await?;
    let reserved: Vec<_> = db
        .collection::<Document>(assistant_agent_credential::COLLECTION_NAME)
        .find(doc! {"user_id":owner})
        .projection(doc! {"api_key_id":1})
        .await?
        .try_collect()
        .await?;
    let reserved: HashSet<_> = reserved
        .iter()
        .filter_map(|r| r.get_str("api_key_id").ok())
        .collect();
    Ok(keys
        .into_iter()
        .filter(|k| {
            !reserved.contains(k.id.as_str())
                && !crate::mw::auth::is_assistant_conversation_key_candidate(k)
        })
        .map(|k| (k.id.clone(), k))
        .collect())
}

async fn load(state: &AppState, actor: Actor<'_>, with_orgs: bool) -> Result<Inventory> {
    let db = &state.db;
    let owner = &actor.owner();
    let agents: Vec<_> = team::agents(db, owner, false)
        .await?
        .into_iter()
        .filter(|a| a.user_id == *owner)
        .collect();
    let settings = assistant_settings_service::get(db, owner).await?;
    let remaining = (settings.max_live_subagents as usize)
        .saturating_sub(agents.iter().filter(|a| !a.is_nyxbot()).count());
    let system = system::for_person(db, owner, false).await?;
    let mut skills = BTreeMap::new();
    let mut ambiguous = HashSet::new();
    for a in &agents {
        for pin in system::read_view(a, system.as_ref())
            .skills
            .into_iter()
            .filter(|p| !p.disabled)
        {
            let id = pin.skill_id.clone();
            if skills.get(&id).is_some_and(|p| p != &pin) {
                ambiguous.insert(id.clone());
            }
            skills.insert(id, pin);
        }
    }
    skills.retain(|id, _| !ambiguous.contains(id));
    let services = Box::pin(team::grant_catalog(
        db,
        &state.node_ws_manager,
        owner,
        mcp_service::ServiceScope::Unrestricted,
        &[],
    ))
    .await?
    .into_iter()
    .filter(|s| s.executable)
    .map(|s| (s.service_id.clone(), s))
    .collect();
    let nodes: Vec<_> = db.collection::<node::Node>(node::COLLECTION_NAME)
        .find(doc!{"user_id":{"$in":machine_service::usable_owners(db,owner).await?},"is_active":true,
            "metadata.provisioning_source":{"$nin":crate::services::node_service::HOSTED_MACHINE_PROVISIONING_SOURCES.as_slice()},
            "machine.version":nyxid_machine::PROTOCOL_VERSION as i64}).await?.try_collect().await?;
    let machines = nodes
        .into_iter()
        .filter(|n| n.machine.as_ref().is_some_and(|m| m.enabled()))
        .map(|n| {
            let mut row = named(&n.id, &n.name);
            row["online"] = json!(n.status == node::NodeStatus::Online);
            (n.id, row)
        })
        .collect();
    let shares: Vec<_> = db
        .collection::<guild_share::Share>(guild_share::COLLECTION_NAME)
        .find(doc! {"user_id":owner})
        .await?
        .try_collect()
        .await?;
    let organizations = if with_orgs {
        let mut rows = super::super::operations::setup_organizations(state, actor).await?;
        rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        rows
    } else {
        vec![]
    };
    let model_policy = policy::active(db, owner).await?;
    Ok(Inventory {
        agents,
        keys: connected(db, owner).await?,
        services,
        skills,
        machines,
        organizations,
        models: model_choices(db, owner, model_policy).await?,
        system,
        model_policy,
        mode: settings.access_mode,
        shares: shares
            .into_iter()
            .map(|s| (s.agent_id.clone(), s))
            .collect(),
        remaining,
        worker_available: state.guild.is_some()
            && crate::services::guild::registration::enabled(db, owner).await?,
    })
}

const NO_WORKER: &str = "An agent key has no verified workspace worker.";
const NO_CMA: &str = "CMA cannot take workspace assignments yet.";

impl Inventory {
    fn reason(&self, id: &str) -> Option<&'static str> {
        if !self.worker_available {
            Some("Workspace agents are unavailable for this account.")
        } else if self
            .shares
            .get(id)
            .is_some_and(|s| s.desired || s.may_be_live)
        {
            Some("This agent already has a workspace connection.")
        } else {
            None
        }
    }
    fn model<'a>(&self, a: &'a AssistantAgent) -> &'a str {
        policy::preference(
            &a.model,
            a.model_choice.as_deref(),
            self.model_policy,
            false,
        )
    }
    fn existing(&self, a: &AssistantAgent) -> Value {
        let services: Vec<_> = self
            .services
            .values()
            .filter(|s| {
                a.is_nyxbot()
                    || a.grants.service_ids.contains(&s.service_id)
                    || a.grants.platform_service_ids.contains(&s.service_id)
            })
            .map(|s| service(s, None, Some(&a.operation_scopes)))
            .collect();
        let machines: Vec<_> = self
            .machines
            .iter()
            .filter(|(id, _)| a.is_nyxbot() || a.machine_node_ids.contains(id))
            .map(|(id, n)| {
                let mut row = n.clone();
                if let Some(assignment) = a
                    .machine_access
                    .as_ref()
                    .and_then(|p| p.assignments.get(id))
                {
                    row["capabilities"] = json!(assignment.capabilities);
                    row["mode"] = json!(assignment.mode);
                }
                row
            })
            .collect();
        let skills: Vec<_> = system::read_view(a, self.system.as_ref())
            .skills
            .iter()
            .map(skill)
            .collect();
        json!({"services":services,"machines":machines,"skills":skills,
            "account_read":a.is_nyxbot()||a.grants.account_read,"model":self.model(a),"mode":a.access_mode_override.unwrap_or(self.mode)})
    }
}

pub(super) async fn inspect(state: &AppState, actor: Actor<'_>) -> Result<Value> {
    let inv = Box::pin(load(state, actor, true)).await?;
    let mut agents: Vec<_> = inv.agents.iter().map(|a| {
        let reason = inv.reason(&a.id);
        json!({"id":a.id,"name":a.name,"kind":if a.is_nyxbot(){"nyxbot"}else{"specialist"},
            "mode":a.access_mode_override.unwrap_or(inv.mode),"model":inv.model(a),"ready":reason.is_none(),"reason":reason,
            "existing":inv.existing(a)})
    }).collect();
    agents.extend(inv.keys.values().map(
        |k| json!({"id":k.id,"name":k.name,"kind":"connected","ready":false,"reason":NO_WORKER}),
    ));
    Ok(json!({"agents":agents,"organizations":inv.organizations,
        "models":inv.models.values().collect::<Vec<_>>(),"skills":inv.skills.values().map(skill).collect::<Vec<_>>(),
        "machines":inv.machines.values().collect::<Vec<_>>(),"services":inv.services.values().map(|s|service(s,None,None)).collect::<Vec<_>>()}))
}

pub(super) fn assigners(plan: &Plan, agent: &Agent) -> Vec<String> {
    let mut result = vec![];
    if agent.reference != plan.coordinator {
        result.push(plan.coordinator.clone());
    }
    for department in &plan.departments {
        if department.agents.contains(&agent.reference) && !result.contains(&department.lead) {
            result.push(department.lead.clone());
        }
    }
    result
}

async fn resolve_agent(
    db: &Database,
    inv: &Inventory,
    owner: &str,
    plan: &Plan,
    a: &Agent,
    over_limit: bool,
) -> Result<(Value, Value)> {
    let id = a.id.as_deref().unwrap_or_default();
    let empty = json!({"services":[],"skills":[],"machines":[]});
    let mut row = json!({"ref":a.reference,"kind":a.kind,"id":a.id,"job":a.job,"assigners":assigners(plan,a),
        "existing":empty,"added":empty,"payer":owner,"ready":false,"mode":null,"model":null});
    if a.kind == Kind::Cma {
        row["name"] = json!(a.name);
        row["reason"] = json!(NO_CMA);
        return Ok((row, Value::Null));
    }
    if a.kind == Kind::Connected {
        let key = inv.keys.get(id).ok_or(Error::Invalid)?;
        row["name"] = json!(key.name);
        row["reason"] = json!(NO_WORKER);
        row["existing"]["all_services"] = json!(key.allow_all_services);
        row["existing"]["all_nodes"] = json!(key.allow_all_nodes);
        let allowed =
            crate::services::key_service::effective_allowed_service_ids_with_access(db, key, None)
                .await?;
        row["existing"]["services"] = json!(
            inv.services
                .values()
                .filter(|s| key.allow_all_services || allowed.contains(&s.service_id))
                .map(|s| service(s, None, Some(&key.assistant_operation_scopes)))
                .collect::<Vec<_>>()
        );
        row["existing"]["machines"] = json!(
            inv.machines
                .iter()
                .filter(|(id, _)| key.allow_all_nodes || key.allowed_node_ids.contains(id))
                .map(|(_, machine)| machine)
                .collect::<Vec<_>>()
        );
        return Ok((row, json!(key.state_version)));
    }
    let new = a.kind == Kind::NewSpecialist;
    let mut reason = inv.reason(id);
    let mut agent = if new {
        let mut template = inv
            .agents
            .iter()
            .find(|a| a.is_nyxbot())
            .ok_or(Error::Invalid)?
            .clone();
        let name = a
            .name
            .as_deref()
            .ok_or(Error::Invalid)?
            .to_ascii_lowercase();
        if inv.agents.iter().any(|a| a.name == name) {
            return Err(Error::Invalid);
        }
        if over_limit {
            reason = Some("The specialist limit would be exceeded.");
        }
        template.kind = AgentKind::Specialist;
        template.name = name;
        template.grants = AgentGrants::default();
        template.skills.clear();
        template.skills_revision = 0;
        template.system_skill_overrides.clear();
        template.operation_scopes.clear();
        template.machine_node_ids.clear();
        template.machine_access = None;
        template.saved_login_ids.clear();
        template.skillsets.clear();
        template.access_mode_override = Some(AccessMode::Nyxmode);
        template
    } else {
        let agent = inv
            .agents
            .iter()
            .find(|a| a.id == id)
            .ok_or(Error::Invalid)?;
        if agent.is_nyxbot() != (a.kind == Kind::Nyxbot) {
            return Err(Error::Invalid);
        }
        row["existing"] = inv.existing(agent);
        agent.clone()
    };
    row["name"] = json!(a.name.as_deref().unwrap_or(&agent.name));
    row["handle"] = json!(agent.name);
    let mut revision = json!({"share":inv.shares.get(id).map(|s|s.generation),
        "agent":(!new).then(||canonical_digest(&json!([agent.updated_at.timestamp_millis(),agent.grants,agent.operation_scopes,
            agent.skills_revision,agent.machine_access,agent.operation_scope_revisions])))});
    let mut additions = vec![];
    let mut contracts = BTreeMap::new();
    for grant in &a.services {
        let s = inv.services.get(&grant.id).ok_or(Error::Invalid)?;
        let platform = matches!(s.source, mcp_service::McpToolSource::Platform { .. });
        let grants = if platform {
            &mut agent.grants.platform_service_ids
        } else {
            &mut agent.grants.service_ids
        };
        if grants.contains(&grant.id) {
            return Err(Error::Invalid);
        }
        grants.push(grant.id.clone());
        let selected = grant.endpoint_ids.as_deref();
        let view = service(s, selected, None);
        if let Some(ids) = selected {
            if s.is_generic_proxy
                || view["operations"]
                    .as_array()
                    .is_none_or(|ops| ops.len() != ids.len())
            {
                return Err(Error::Invalid);
            }
            scopes::require_configuration_enabled(db, owner)
                .await
                .map_err(|_| Error::Invalid)?;
            let digest = scopes::preview_addition(db, &grant.id, platform, ids)
                .await
                .map_err(|_| Error::Invalid)?;
            contracts.insert(&grant.id, digest);
        }
        additions.push(view);
    }
    row["added"]["services"] = json!(additions);
    revision["contracts"] = json!(contracts);
    let mut pins = vec![];
    for id in &a.skill_ids {
        let pin = inv.skills.get(id).ok_or(Error::Invalid)?;
        if agent.skills.iter().any(|p| p.skill_id == *id) {
            return Err(Error::Invalid);
        }
        agent.skills.push(pin.clone());
        pins.push(pin);
    }
    if !pins.is_empty() {
        agent_skill_service::validate(&agent_skill_service::Selection {
            expected_revision: agent.skills_revision,
            skills: agent.skills.clone(),
        })
        .map_err(|_| Error::Invalid)?;
    }
    let mut skills: Vec<_> = pins.iter().map(|p| skill(p)).collect();
    if let Some(system) = &inv.system {
        let inherited = system::effective(&agent, system);
        if new {
            skills.extend(inherited.iter().map(|s| skill(&s.reference)));
        }
        revision["inherited"] = json!(inherited.iter().map(|s| &s.reference).collect::<Vec<_>>());
    }
    row["added"]["skills"] = json!(skills);
    revision["pins"] = json!(pins);
    if a.machine_ids.len() > 64 {
        return Err(Error::Invalid);
    }
    // As in membership_changed, re-adding a removed machine must retain
    // its disabled capabilities instead of silently restoring the defaults.
    let retained = agent.machine_access.as_ref().map(|p| &p.assignments);
    let new_nodes: Vec<_> = a
        .machine_ids
        .iter()
        .filter(|id| retained.is_none_or(|saved| !saved.contains_key(*id)))
        .cloned()
        .collect();
    if !new_nodes.is_empty() && new_nodes.len() + retained.map_or(0, BTreeMap::len) > 64 {
        return Err(Error::Invalid);
    }
    let assignments = machine_access_service::new_assignments(db, owner, &new_nodes, 1).await?;
    let mut machines = vec![];
    for id in &a.machine_ids {
        if agent.machine_node_ids.contains(id) {
            return Err(Error::Invalid);
        }
        let mut machine = inv.machines.get(id).ok_or(Error::Invalid)?.clone();
        let access = retained
            .and_then(|saved| saved.get(id))
            .or_else(|| assignments.get(id))
            .ok_or(Error::Invalid)?;
        machine["capabilities"] = json!(access.capabilities);
        machine["mode"] = json!(access.mode);
        if access.mode == crate::models::machine_access::SELECTION_REQUIRED {
            reason = Some("Choose a machine access mode first.");
        }
        machines.push(machine);
    }
    row["added"]["machines"] = json!(machines);
    let mode = a.mode.or(agent.access_mode_override).unwrap_or(inv.mode);
    let model = a
        .model
        .as_deref()
        .unwrap_or_else(|| inv.model(&agent))
        .to_owned();
    if let Some(choice) = inv.models.get(&model) {
        revision["model"] = choice.clone();
        if let Some(offering) = choice["offering"].as_str()
            && (new || a.model.is_some())
            && !agent.is_nyxbot()
            && !agent
                .grants
                .platform_service_ids
                .iter()
                .any(|s| s == offering)
        {
            agent.grants.platform_service_ids.push(offering.into());
            row["added"]["services"]
                .as_array_mut()
                .ok_or(Error::Invalid)?
                .push(json!({"id":offering,"name":choice["name"],"operations":[],"model":model}));
        }
    } else if a.model.is_some() {
        return Err(Error::Invalid);
    }
    if team::validate_agent_model(db, owner, &agent, &model)
        .await
        .is_err()
    {
        if a.model.is_some() {
            return Err(Error::Invalid);
        }
        reason = Some("The current model is unavailable.");
    }
    row["mode"] = json!(mode);
    row["model"] = json!(model);
    row["reason"] = json!(reason);
    row["ready"] = json!(reason.is_none());
    Ok((row, revision))
}

pub(super) async fn resolve(state: &AppState, actor: Actor<'_>, plan: &Plan) -> Result<Value> {
    plan.validate(true)?;
    let owner = actor.owner();
    let inv = Box::pin(load(state, actor, plan.organization_id.is_some())).await?;
    let audience = match &plan.organization_id {
        Some(id) => inv
            .organizations
            .iter()
            .find(|o| o["id"] == *id)
            .ok_or(Error::Invalid)?
            .clone(),
        None => named(&owner, "Only you"),
    };
    let over_limit = plan
        .agents
        .iter()
        .filter(|a| a.kind == Kind::NewSpecialist)
        .count()
        > inv.remaining;
    let mut agents = vec![];
    let mut revisions = vec![];
    for agent in &plan.agents {
        let (resolved, revision) = Box::pin(resolve_agent(
            &state.db, &inv, &owner, plan, agent, over_limit,
        ))
        .await?;
        agents.push(resolved);
        revisions.push(revision);
    }
    let resources = source_revisions(&state.db, &owner, plan, &agents).await?;
    Ok(
        json!({"agents":agents,"audience":audience,"payer":owner,"revisions":revisions,"resources":resources}),
    )
}

// Keep source revisions private. Renames, rebindings and replacement
// memberships must invalidate approval even if a display label stays the same.
async fn source_revisions(
    db: &Database,
    owner: &str,
    plan: &Plan,
    agents: &[Value],
) -> Result<String> {
    use crate::models::{downstream_service, org_membership, user_endpoint, user_service};
    let mut services = std::collections::BTreeSet::new();
    for row in agents {
        for key in ["existing", "added"] {
            for service in row[key]["services"].as_array().into_iter().flatten() {
                services.insert(service["id"].as_str().ok_or(Error::Invalid)?);
            }
        }
    }
    let mut sources = Vec::<Document>::new();
    if !services.is_empty() {
        let ids = services.into_iter().collect::<Vec<_>>();
        let mut catalog = ids.clone();
        let projection = doc! {
            "user_id":1, "endpoint_id":1, "catalog_service_id":1, "state_version":1, "updated_at":1
        };
        let connections: Vec<_> = db
            .collection::<Document>(user_service::COLLECTION_NAME)
            .find(doc! {"_id":{"$in":ids}})
            .projection(projection)
            .sort(doc! {"_id":1})
            .await?
            .try_collect()
            .await?;
        let endpoints: Vec<_> = connections
            .iter()
            .filter_map(|r| r.get_str("endpoint_id").ok())
            .collect();
        catalog.extend(
            connections
                .iter()
                .filter_map(|r| r.get_str("catalog_service_id").ok()),
        );
        for (collection, ids) in [
            (user_endpoint::COLLECTION_NAME, endpoints),
            (downstream_service::COLLECTION_NAME, catalog),
        ] {
            let records: Vec<_> = db
                .collection::<Document>(collection)
                .find(doc! {"_id":{"$in":ids}})
                .projection(doc! {"updated_at":1})
                .sort(doc! {"_id":1})
                .await?
                .try_collect()
                .await?;
            sources.extend(records);
        }
        sources.extend(connections);
    }
    if let Some(org) = &plan.organization_id {
        let membership = db
            .collection::<Document>(org_membership::COLLECTION_NAME)
            .find_one(doc! {"org_user_id":org,"member_user_id":owner,"revoked_at":null})
            .projection(doc! {"role":1,"eligibility_revision":1})
            .await?
            .ok_or(Error::Invalid)?;
        sources.push(membership);
    }
    Ok(canonical_digest(&json!(sources)))
}

//! Resolve agents and resources visible to the person reviewing the plan.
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
    unavailable: Vec<Value>,
    specialists: BTreeMap<String, (AssistantAgent, Value, Value)>,
    keys: BTreeMap<String, PersonalKey>,
    machines: BTreeMap<String, Value>,
    skills: BTreeMap<String, SkillReference>,
    services: Services,
    models: BTreeMap<String, Value>,
    partial: bool,
    organizations: Vec<Value>,
    shares: Vec<guild_share::Share>,
    workspace_names: BTreeMap<String, Value>,
    multiple: bool,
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

// Positive projection. This path cannot load a key hash, prefix or credential.
#[derive(serde::Deserialize)]
pub(in crate::services::assistant_workspaces) struct PersonalKey {
    #[serde(rename = "_id")]
    pub id: String,
    pub name: String,
    #[serde(default)]
    scopes: String,
    #[serde(default = "allow_all")]
    allow_all_nodes: bool,
    #[serde(default = "allow_all")]
    allow_all_services: bool,
    #[serde(default)]
    allow_auto_connected_services: bool,
    #[serde(default)]
    allowed_node_ids: Vec<String>,
    #[serde(default)]
    allowed_service_ids: Vec<String>,
    #[serde(default)]
    allowed_platform_service_ids: Vec<String>,
    #[serde(default)]
    assistant_operation_scopes: crate::models::agent_operation_scope::OperationScopes,
}

impl PersonalKey {
    // Local requirements for an agent key. Runtime audience and service
    // access are still enforced by introspection when the agent connects.
    pub(super) fn agent_key(&self) -> bool {
        self.scopes
            .split_whitespace()
            .any(|s| s == crate::mw::auth::PROXY_SCOPE)
            && self.assistant_operation_scopes.is_empty()
    }
}

fn allow_all() -> bool {
    true
}

pub(in crate::services::assistant_workspaces) async fn connected(
    db: &Database,
    owner: &str,
) -> Result<BTreeMap<String, PersonalKey>> {
    let mut rows:Vec<_>=db.collection::<Document>(api_key::COLLECTION_NAME)
        .find(doc!{"user_id":owner,"is_active":true,"purpose":{"$in":["general",null]},
            "assistant_group_id":null,"assistant_agent_owner_id":null,"permission_policy_id":null,
            "$nor":[{"platform":crate::services::assistant_agent_credential_service::ASSISTANT_PLATFORM,"allow_auto_connected_services":true}],
            "$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::now()}}]})
        .projection(doc!{"user_id":1,"client_ownership.client_id":1,"name":1,"scopes":1,"allow_all_nodes":1,"allow_all_services":1,"allow_auto_connected_services":1,
            "allowed_node_ids":1,"allowed_service_ids":1,"allowed_platform_service_ids":1,"assistant_operation_scopes":1})
        .await?.try_collect().await?;
    crate::services::key_service::client_keys::retain_current(db, &mut rows, None).await?;
    let keys = rows
        .into_iter()
        .map(bson::from_document)
        .collect::<std::result::Result<Vec<PersonalKey>, _>>()
        .map_err(|_| Error::Unavailable)?;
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
        .filter(|k| Uuid::parse_str(&k.id).is_ok() && !reserved.contains(k.id.as_str()))
        .map(|k| (k.id.clone(), k))
        .collect())
}

pub(in crate::services::assistant_workspaces) async fn personal_key(
    db: &Database,
    owner: &str,
    id: &str,
) -> Result<PersonalKey> {
    connected(db, owner).await?.remove(id).ok_or(Error::Changed)
}

// A setup may publish an existing organization specialist. It cannot edit
// its grants, credentials, model or direct-chat policy.
async fn organization_entry(
    state: &AppState,
    actor: &str,
    id: &str,
) -> Result<Option<(AssistantAgent, Value, Value)>> {
    use crate::services::{guild::registration::governance, org_agent_service};
    let db = &state.db;
    let Some((agent, policy)) = governance::draft(db, actor, id).await? else {
        return Ok(None);
    };
    let mut services = vec![];
    let targets = agent
        .grants
        .service_ids
        .iter()
        .chain(&agent.grants.platform_service_ids)
        .cloned()
        .collect::<Vec<_>>();
    if !targets.is_empty() {
        let Some(access) =
            org_agent_service::resolve_key_access(db, actor, Some(&agent.user_id)).await?
        else {
            return Ok(None);
        };
        let catalog = Box::pin(team::grant_catalog(
            db,
            &state.node_ws_manager,
            actor,
            mcp_service::ServiceScope::Organization { access: &access },
            &targets,
        ))
        .await?;
        for id in &targets {
            let Some(s) = catalog.iter().find(|s| &s.service_id == id && s.executable) else {
                return Ok(None);
            };
            services.push(service(s, None, Some(&agent.operation_scopes)));
        }
    }
    // Registration compares the stored agent with the exact row observed here.
    // Filter the review projection only, preserving the publication check.
    let skills = agent
        .skills
        .iter()
        .filter(|pin| {
            crate::services::guild::organization::skills::included(pin, &policy.public_skills)
        })
        .map(skill)
        .collect::<Vec<_>>();
    let existing = json!({"services":services,"skills":skills,"machines":[],"model":policy::preference(&agent.model,agent.model_choice.as_deref(),true,true)});
    Ok(Some((agent, json!(policy), existing)))
}

type Services = BTreeMap<String, mcp_service::McpToolService>;

fn granted_services(catalog: &Services, agent: &AssistantAgent) -> Vec<Value> {
    catalog
        .values()
        .filter(|s| {
            agent.is_nyxbot()
                || agent.grants.service_ids.contains(&s.service_id)
                || agent.grants.platform_service_ids.contains(&s.service_id)
        })
        .map(|s| service(s, None, Some(&agent.operation_scopes)))
        .collect()
}

async fn services(state: &AppState, owner: &str) -> Result<Services> {
    Ok(Box::pin(team::grant_catalog(
        &state.db,
        &state.node_ws_manager,
        owner,
        mcp_service::ServiceScope::WorkspaceSetup,
        &[],
    ))
    .await?
    .into_iter()
    .filter(|s| s.executable)
    .map(|s| (s.service_id.clone(), s))
    .collect())
}

/// Resolve only incoming selections. A saved ID which disappears can never
/// be reinterpreted as a new operation with that name.
async fn normalize(db: &Database, plan: &mut Plan, services: &Services) -> Result<()> {
    let ids: HashSet<_> = plan
        .agents
        .iter()
        .flat_map(|a| &a.services)
        .filter(|s| s.endpoint_ids.is_some())
        .map(|s| s.id.as_str())
        .collect();
    let rows = scopes::published::stored_operations(
        db,
        ids.iter().filter_map(|id| services.get(*id)).collect(),
    )
    .await?;
    drop(ids);
    for (i, agent) in plan.agents.iter_mut().enumerate() {
        for (j, grant) in agent.services.iter_mut().enumerate() {
            let Some(chosen) = &mut grant.endpoint_ids else {
                continue;
            };
            let field = format!("agents[{i}].services[{j}]");
            if chosen.len() > 256 {
                return Err(schema::issue(
                    format!("{field}.endpoint_ids"),
                    "operation_limit",
                ));
            }
            let service = services
                .get(&grant.id)
                .ok_or_else(|| schema::issue(&field, "unknown_service"))?;
            let stored = scopes::published::rows_for(service, &rows);
            *chosen =
                scopes::published::inventory_ids(service, &stored, chosen, false).map_err(|e| {
                    Error::Plan {
                        path: format!("{field}.endpoint_ids[{}]", e.index),
                        reason: e.reason,
                        hint: Some(e.hint),
                    }
                })?;
        }
    }
    // Expansion of short names into mounted IDs can increase the plan size.
    plan.validate(true)
}

pub(super) async fn normalize_submission(
    state: &AppState,
    owner: &str,
    plan: &mut Plan,
) -> Result<()> {
    let personal: Vec<_> = plan
        .agents
        .iter()
        .enumerate()
        .filter(|(_, a)| a.kind == Kind::Specialist && a.instructions.is_some())
        .collect();
    if !personal.is_empty() {
        let mut filter = team::live_specialists_filter(owner);
        filter.insert(
            "_id",
            doc! {"$in":personal.iter().filter_map(|(_, a)| a.id.as_deref()).collect::<Vec<_>>()},
        );
        let ids = state
            .db
            .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
            .distinct("_id", filter)
            .await?;
        for (i, agent) in personal {
            if !ids.iter().any(|id| id.as_str() == agent.id.as_deref()) {
                return Err(schema::issue(
                    format!("agents[{i}].instructions"),
                    "unsupported_settings",
                ));
            }
        }
    }
    if plan
        .agents
        .iter()
        .flat_map(|a| &a.services)
        .any(|s| s.endpoint_ids.is_some())
    {
        let services = services(state, owner).await?;
        normalize(&state.db, plan, &services).await?;
    }
    Ok(())
}

async fn load(state: &AppState, actor: Actor<'_>, with_orgs: bool) -> Result<Inventory> {
    let db = &state.db;
    let owner = &actor.owner();
    let (agents, others): (Vec<_>, Vec<_>) = team::agents(db, owner, false)
        .await?
        .into_iter()
        .partition(|a| a.user_id == *owner);
    let mut specialists = BTreeMap::new();
    let mut unavailable = Vec::new();
    if with_orgs
        && !others.is_empty()
        && crate::services::guild::registration::governance::actor_enabled(db, owner).await?
    {
        for a in others {
            if let Ok(Some(entry)) = Box::pin(organization_entry(state, owner, &a.id)).await {
                specialists.insert(a.id, entry);
            } else if let Ok((agent, _)) =
                crate::services::guild::registration::governance::manager(db, owner, &a.id).await
                && let Some(cfg) = &state.guild
                && crate::services::guild::organization::enabled(
                    db,
                    &agent.user_id,
                    &cfg.runtime_id,
                )
                .await
                .unwrap_or(false)
            {
                // A failed preview can never become an approved plan entry.
                unavailable.push(json!({"id":agent.id,"name":agent.name,"kind":"specialist",
                    "ready":false,"reason":"This agent is not available right now."}));
            }
        }
    }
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
    let services = services(state, owner).await?;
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
    let mut shares: Vec<_> = db
        .collection::<guild_share::Share>(guild_share::COLLECTION_NAME)
        .find(doc! {"user_id":owner})
        .await?
        .try_collect()
        .await?;
    if !specialists.is_empty() {
        let mut rows=db.collection::<guild_share::Share>(guild_share::COLLECTION_NAME)
            .find(doc!{"agent_id":{"$in":specialists.keys().collect::<Vec<_>>()},"organization":{"$type":"object"}})
            .await?;
        while let Some(share) = rows.try_next().await? {
            if specialists
                .get(&share.agent_id)
                .is_some_and(|(a, _, _)| a.user_id == share.user_id)
            {
                shares.push(share);
            }
        }
    }
    let (organizations, workspace_names, partial) = if with_orgs {
        let names = shares.iter().any(|s| s.desired);
        let mut directory = super::super::operations::setup_directory(state, actor, names).await?;
        let mut rows: Vec<Value> = serde_json::from_value(directory["can_create_for"].take())
            .map_err(|_| Error::Unavailable)?;
        rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
        let names = directory["workspaces"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|w| Some((w["id"].as_str()?.to_owned(), w.clone())))
            .collect();
        (rows, names, directory["partial"] == true)
    } else {
        Default::default()
    };
    let model_policy = policy::active(db, owner).await?;
    Ok(Inventory {
        agents,
        specialists,
        unavailable,
        keys: connected(db, owner).await?,
        services,
        skills,
        machines,
        partial,
        organizations,
        models: model_choices(db, owner, model_policy).await?,
        system,
        model_policy,
        mode: settings.access_mode,
        multiple: shares.is_empty() || crate::services::guild::registration::multiple(db).await?,
        shares,
        workspace_names,
        remaining,
        worker_available: state.guild.is_some()
            && crate::services::guild::registration::enabled(db, owner).await?,
    })
}

const NO_KEY: &str = "Choose a live personal agent key or ask NyxBot to request one.";
const RUNNER: &str = "Starts when its runner is connected";
const NO_CMA: &str = "CMA cannot take workspace assignments yet.";

impl Inventory {
    fn reason(&self, id: &str) -> Option<&'static str> {
        if !self.worker_available {
            Some("Workspace agents are unavailable for this account.")
        } else if !self.multiple && self.shares.iter().any(|s| s.agent_id == id) {
            Some(
                "Sharing this agent with another workspace is temporarily unavailable. Try again later.",
            )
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
        let services = granted_services(&self.services, a);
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

pub(super) async fn detail(state: &AppState, owner: &str, id: &str) -> Result<Value> {
    let catalog = services(state, owner).await?;
    let item = catalog
        .get(id)
        .ok_or_else(|| schema::issue("service_id", "unknown_service"))?;
    Ok(json!({"services":[service(item, None, None)]}))
}

pub(super) async fn inspect(
    state: &AppState,
    actor: Actor<'_>,
    include_archived: bool,
) -> Result<Value> {
    let inv = Box::pin(load(state, actor, true)).await?;
    let mut problems = BTreeMap::new();
    if matches!(actor, Actor::Chat(_)) && inv.worker_available {
        let missing: Vec<_> = inv
            .shares
            .iter()
            .filter(|s| {
                s.desired
                    && inv
                        .workspace_names
                        .get(&s.workspace_id)
                        .is_none_or(|v| v["state"] == "active")
                    && (s.status != guild_share::Status::Active
                        || s.organization
                            .as_ref()
                            .is_some_and(|c| c.requires_confirmation))
            })
            .take(25)
            .collect();
        if !missing.is_empty() {
            for issue in
                reconnect::describe(state, &actor.owner(), missing, &inv.workspace_names).await
            {
                problems.insert(
                    (
                        issue["agent_id"].as_str().unwrap_or_default().to_owned(),
                        issue["workspace_id"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned(),
                    ),
                    issue,
                );
            }
        }
    }
    let shares = |id: &str, org: bool| {
        let mut rows = inv
            .shares
            .iter()
            .filter(|s| s.agent_id == id && s.desired)
            .filter_map(|s| {
                let place = inv.workspace_names.get(&s.workspace_id);
                if org && place.is_none() {
                    return None;
                }
                let state = place.map(|v| &v["state"]);
                if !include_archived && state.is_some_and(|s| s != "active") {
                    return None;
                }
                let issue = problems.get(&(s.agent_id.clone(), s.workspace_id.clone()));
                Some(json!({"id":s.workspace_id,"name":place.map(|v| &v["name"]),
                    "state":state,"status":s.status,"issue":issue}))
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|s| s["state"] != "active");
        rows
    };
    let mut agents: Vec<_> = inv.agents.iter().map(|a| {
        let reason = inv.reason(&a.id);
        let workspaces=shares(&a.id,false);
        json!({"id":a.id,"name":a.name,"kind":if a.is_nyxbot(){"nyxbot"}else{"specialist"},
            "mode":a.access_mode_override.unwrap_or(inv.mode),"model":inv.model(a),"ready":reason.is_none(),"reason":reason,
            "workspaces":workspaces,"existing":inv.existing(a)})
    }).collect();
    agents.extend(inv.unavailable.iter().cloned());
    for (a, policy, existing) in inv.specialists.values() {
        let workspaces = shares(&a.id, true);
        agents.push(json!({"id":a.id,"name":a.name,"kind":"specialist","mode":"nyxmode","model":existing["model"],
           "organization":policy,"ready":policy["can_publish"]==true && inv.reason(&a.id).is_none(),"existing":existing,"workspaces":workspaces}));
    }
    agents.extend(
        inv.keys.values().map(
            |k| json!({"id":k.id,"name":k.name,"kind":"connected","ready":true,"note":RUNNER}),
        ),
    );
    let mut cma_available = false;
    let mut cma_incomplete = false;
    if matches!(actor, Actor::Human(_)) {
        match Box::pin(cma::planning::inventory(state, actor)).await {
            Ok(Some((items, more))) => {
                agents.extend(items);
                cma_available = true;
                cma_incomplete = more;
            }
            Err(_) => cma_incomplete = true,
            _ => {}
        }
    }
    Ok(
        json!({"agents":agents,"partial":inv.partial,"computer_available":computers_enabled(state).await,"cma_available":cma_available,"cma_incomplete":cma_incomplete,"organizations":inv.organizations,"key_request":"nyxid__create_key_request",
        "models":inv.models.values().collect::<Vec<_>>(),"skills":inv.skills.values().map(skill).collect::<Vec<_>>(),
        "machines":inv.machines.values().collect::<Vec<_>>(),"services":inv.services.values().map(|s|service(s,None,None)).collect::<Vec<_>>()}),
    )
}

pub(super) fn assigners(plan: &Plan, agent: &Agent) -> Vec<String> {
    let mut result = vec![];
    if !plan.coordinator.is_empty()
        && agent.reference != plan.coordinator
        && plan
            .agents
            .iter()
            .any(|a| a.reference == plan.coordinator && !a.open && a.kind != Kind::WorkspaceAgent)
    {
        result.push(plan.coordinator.clone());
    }
    for department in &plan.departments {
        if !plan.vacant(&department.lead)
            && department.agents.contains(&agent.reference)
            && !result.contains(&department.lead)
        {
            result.push(department.lead.clone());
        }
    }
    result
}

pub(in crate::services::assistant_workspaces) fn connected_name<'a>(
    reference: &'a str,
    key_name: &'a str,
    use_reference: bool,
) -> &'a str {
    if use_reference && guild_client::contract::common::name_problem(reference).is_none() {
        reference
    } else {
        key_name
    }
}

async fn resolve_agent(
    db: &Database,
    inv: &Inventory,
    owner: &str,
    plan: &Plan,
    index: usize,
    over_limit: bool,
    use_reference: bool,
) -> Result<(Value, Value)> {
    let a = &plan.agents[index];
    let bad = |field: &str, reason| schema::issue(format!("agents[{index}].{field}"), reason);
    let id = a.id.as_deref().unwrap_or_default();
    let empty = json!({"services":[],"skills":[],"machines":[]});
    let mut row = json!({"ref":a.reference,"kind":a.kind,"id":a.id,"job":a.job,"assigners":assigners(plan,a),
        "existing":empty,"added":empty,"payer":owner,"ready":false,"mode":null,"model":null});
    if let Some(original) = &a.template_instructions {
        row["instructions_too_long"] = json!(true);
        if plan.workspace_id.is_some() {
            row["template_instructions"] = json!(original);
        }
    }
    if a.clear_instructions {
        row["clear_instructions"] = json!(true);
    }
    if let Some(choice) = a.access {
        row["access"] = json!(choice);
    }
    if a.open {
        row["open"] = json!(true);
        row["name"] = json!(a.reference);
        return Ok((row, Value::Null));
    }
    if a.kind == Kind::WorkspaceAgent {
        row["ready"] = json!(true);
        return Ok((row, Value::Null));
    }
    if a.kind == Kind::Cma {
        row["name"] = json!(a.name);
        row["reason"] = json!(NO_CMA);
        return Ok((row, Value::Null));
    }
    if let Some((specialist, org, existing)) = inv.specialists.get(id) {
        if a.instructions.is_some() {
            return Err(bad("instructions", "unsupported_settings"));
        }
        if a.kind != Kind::Specialist
            || plan.organization_id.as_deref() != Some(&specialist.user_id)
            || !a.services.is_empty()
            || !a.machine_ids.is_empty()
            || !a.skill_ids.is_empty()
            || a.model.is_some()
        {
            return Err(bad("id", "invalid_selection"));
        }
        let reason = if org["can_publish"] != true {
            Some("An organization administrator must approve this change.")
        } else {
            inv.reason(id)
        };
        row["name"] = json!(specialist.name);
        row["handle"] = json!(specialist.name);
        row["organization"] = org.clone();
        row["existing"] = existing.clone();
        row["model"] = existing["model"].clone();
        row["mode"] = json!(a.mode.unwrap_or_default());
        row["access"] = json!(a.access.unwrap_or(guild_share::Assignment::Workspace));
        row["payer"] = json!(specialist.user_id);
        row["ready"] = json!(reason.is_none());
        row["reason"] = json!(reason);
        return Ok((row, json!({"share":null,"publication":org["version"]})));
    }
    if a.kind == Kind::Connected {
        if let Some(name) = &a.name {
            row["name"] = json!(name);
            row["ready"] = json!(true);
            row["note"] = json!(RUNNER);
            return Ok((row, Value::Null));
        }
        let Some(key) = inv.keys.get(id) else {
            if !id.is_empty() {
                return Err(bad("id", "unknown_agent"));
            }
            row["name"] = json!("Connected agent");
            row["reason"] = json!(NO_KEY);
            row["key_request"] = json!("nyxid__create_key_request");
            return Ok((row, Value::Null));
        };
        row["name"] = json!(connected_name(&a.reference, &key.name, use_reference));
        row["ready"] = json!(true);
        row["note"] = json!(RUNNER);
        row["existing"]["all_services"] = json!(key.allow_all_services);
        row["existing"]["all_nodes"] = json!(key.allow_all_nodes);
        let mut allowed = key.allowed_service_ids.clone();
        allowed.extend(key.allowed_platform_service_ids.iter().cloned());
        if key.allow_auto_connected_services && !key.allow_all_services {
            allowed.extend(
                crate::services::key_service::active_auto_connected_service_ids(db, owner).await?,
            );
        }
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
        let mut revision = json!({"scopes":scope_digests(&key.assistant_operation_scopes),"agent_key":key.agent_key()});
        // A sealed key label pins both the original key metadata and the choice
        // to use the app's ref. Older and personal reviews pin the label in name.
        if use_reference {
            revision["key_name"] = json!(key.name);
        }
        return Ok((row, revision));
    }
    let new = a.kind == Kind::NewSpecialist;
    let prior = inv.shares.iter().find(|s| {
        a.kind == Kind::Specialist
            && plan.appoints()
            && a.reference == plan.coordinator
            && s.agent_id == id
            && Some(&s.workspace_id) == plan.workspace_id.as_ref()
    });
    let mut reason = if prior.is_some() && inv.worker_available {
        None
    } else {
        inv.reason(id)
    };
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
            return Err(bad("name", "name_taken"));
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
            .ok_or_else(|| bad("id", "unknown_agent"))?;
        if agent.is_nyxbot() != (a.kind == Kind::Nyxbot) {
            return Err(bad("kind", "agent_kind"));
        }
        row["existing"] = inv.existing(agent);
        agent.clone()
    };
    row["name"] = json!(a.name.as_deref().unwrap_or(&agent.name));
    row["handle"] = json!(agent.name);
    // Only a specialist appointed in an existing workspace may already
    // have consent here. Pin the exact reviewed generation for the write.
    let mut revision = json!({"share":prior.map(|s|s.generation),
        "scopes":scope_digests(&agent.operation_scopes),
        "skills":system::read_view(&agent,inv.system.as_ref()).skills.iter()
            .filter(|p|!p.disabled).map(|pin|(&pin.skill_id,canonical_digest(&json!([pin.version,pin.sha256,pin.dependencies]))))
            .collect::<BTreeMap<_,_>>()});
    if let Some(s) = prior.filter(|s| s.desired) {
        revision["coordinator_share"] = json!(s.remote_id);
    }
    let mut additions = vec![];
    let mut contracts = BTreeMap::new();
    let mut platform_ids = Vec::new();
    for (j, grant) in a.services.iter().enumerate() {
        let field = format!("services[{j}]");
        let s = inv
            .services
            .get(&grant.id)
            .ok_or_else(|| bad(&field, "unknown_service"))?;
        let platform = matches!(s.source, mcp_service::McpToolSource::Platform { .. });
        let grants = if platform {
            platform_ids.push(&grant.id);
            &mut agent.grants.platform_service_ids
        } else {
            &mut agent.grants.service_ids
        };
        if grants.contains(&grant.id) {
            return Err(bad(&field, "already_granted"));
        }
        grants.push(grant.id.clone());
        let selected = grant.endpoint_ids.as_deref();
        if let Some(ids) = selected {
            use scopes::published::Issue;
            scopes::require_configuration_enabled(db, owner)
                .await
                .map_err(|_| bad(&field, "scopes_disabled"))?;
            let operation = |i: usize, reason| bad(&format!("{field}.endpoint_ids[{i}]"), reason);
            let preview = Box::pin(scopes::published::preview_addition(db, s, ids, None))
                .await
                .map_err(|issue| match issue {
                    Issue::Unknown(i) => operation(i, "unknown_operation"),
                    Issue::NoMatchingRow(i) => operation(i, "unmatched_operation"),
                    Issue::Unsupported(i) => operation(i, "unsupported_operation"),
                    Issue::TooMany => bad(&format!("{field}.endpoint_ids"), "operation_limit"),
                    Issue::Unavailable => Error::Unavailable,
                })?;
            contracts.insert(&grant.id, preview.digest);
            if !preview.mounted_contracts.is_empty() {
                // Only the sealed review sees the translation. The plan and
                // the card keep the same IDs as both inventory readers.
                revision["mounted"][&grant.id] = json!({
                    "selection":preview.selection, "contracts":preview.mounted_contracts
                });
            }
        }
        additions.push(service(s, selected, None));
    }
    row["added"]["services"] = json!(additions);
    revision["contracts"] = json!(contracts);
    revision["platform"] = json!(platform_ids);
    let mut pins = vec![];
    for (j, id) in a.skill_ids.iter().enumerate() {
        let field = format!("skill_ids[{j}]");
        let pin = a
            .role_skills
            .pins
            .get(id)
            .or_else(|| inv.skills.get(id))
            .ok_or_else(|| bad(&field, "unknown_skill"))?;
        if agent
            .skills
            .iter()
            .any(|p| p.skill_id == *id || p.name == pin.name)
        {
            return Err(bad(&field, "already_granted"));
        }
        agent.skills.push(pin.clone());
        pins.push(pin);
    }
    if !pins.is_empty() {
        agent_skill_service::validate(&agent_skill_service::Selection {
            expected_revision: agent.skills_revision,
            skills: agent.skills.clone(),
        })
        .map_err(|_| bad("skill_ids", "invalid_selection"))?;
    }
    let mut skills: Vec<_> = pins.iter().map(|p| skill(p)).collect();
    if let Some(system) = &inv.system {
        let inherited = system::effective(&agent, system);
        if new {
            skills.extend(inherited.iter().map(|s| skill(&s.reference)));
            revision["inherited"] =
                json!(inherited.iter().map(|s| &s.reference).collect::<Vec<_>>());
        }
    }
    row["added"]["skills"] = json!(skills);
    revision["pins"] = json!(pins);
    if a.machine_ids.len() > 64 {
        return Err(bad("machine_ids", "invalid_count"));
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
        return Err(bad("machine_ids", "invalid_count"));
    }
    let assignments = machine_access_service::new_assignments(db, owner, &new_nodes, 1).await?;
    let mut machines = vec![];
    for (j, id) in a.machine_ids.iter().enumerate() {
        let field = format!("machine_ids[{j}]");
        if agent.machine_node_ids.contains(id) {
            return Err(bad(&field, "already_granted"));
        }
        let mut machine = inv
            .machines
            .get(id)
            .ok_or_else(|| bad(&field, "unknown_machine"))?
            .clone();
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
        revision["model"] = json!([choice["offering"], choice["authorization_revision"]]);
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
        return Err(bad("model", "unknown_model"));
    }
    if team::validate_agent_model(db, owner, &agent, &model)
        .await
        .is_err()
    {
        if a.model.is_some() {
            return Err(bad("model", "unknown_model"));
        }
        reason = Some("The current model is unavailable.");
    }
    row["mode"] = json!(mode);
    row["model"] = json!(model);
    row["reason"] = json!(reason);
    row["ready"] = json!(reason.is_none());
    Ok((row, revision))
}

pub(super) enum Resolution<'a> {
    Draft(Option<&'a Value>),
    App,
    Review(&'a Value),
}

fn scope_digests(scopes: &crate::models::agent_operation_scope::OperationScopes) -> Value {
    json!(
        scopes
            .iter()
            .map(|(id, scope)| (
                id,
                scope
                    .operations
                    .iter()
                    .map(|op| canonical_digest(&json!([scope.catalog_service_id, op])))
                    .collect::<Vec<_>>()
            ))
            .collect::<BTreeMap<_, _>>()
    )
}

pub(super) async fn author(
    state: &AppState,
    actor: Actor<'_>,
    plan: &mut Plan,
    previous: Option<&Value>,
) -> Result<Value> {
    plan.validate(true)?;
    templates::review_ready(state, plan, &actor.owner()).await?;
    let inv = Box::pin(load(state, actor, plan.organization_id.is_some())).await?;
    if plan.appoints()
        && let Some(agent) = plan
            .agents
            .iter_mut()
            .find(|a| a.reference == plan.coordinator && a.kind == Kind::Specialist)
    {
        // Changing who may assign this existing agent requires its own review.
        agent.access = Some(
            inv.shares
                .iter()
                .find(|s| {
                    s.desired
                        && s.organization.is_none()
                        && Some(&s.workspace_id) == plan.workspace_id.as_ref()
                        && Some(&s.agent_id) == agent.id.as_ref()
                })
                .map_or(guild_share::Assignment::Owner, |s| s.access),
        );
    }
    normalize(&state.db, plan, &inv.services).await?;
    Box::pin(templates::skills::prepare(state, actor, plan, previous)).await?;
    plan.validate(true)?;
    resolve_inner(state, actor, plan, &inv, Resolution::Draft(previous)).await
}

pub(super) async fn resolve(
    state: &AppState,
    actor: Actor<'_>,
    plan: &Plan,
    source: Resolution<'_>,
) -> Result<Value> {
    plan.validate(true)?;
    let inv = Box::pin(load(state, actor, plan.organization_id.is_some())).await?;
    if plan.workspace_id.is_some() {
        plans::hire_ready(state, &actor.owner()).await?;
    }
    resolve_inner(state, actor, plan, &inv, source).await
}

async fn resolve_inner(
    state: &AppState,
    actor: Actor<'_>,
    plan: &Plan,
    inv: &Inventory,
    source: Resolution<'_>,
) -> Result<Value> {
    let owner = actor.owner();
    let target = if plan.workspace_id.is_some() {
        Box::pin(super::super::operations::provision::hire::target(
            state,
            actor,
            plan,
            match source {
                Resolution::Review(before) => Some(&before["membership"]),
                _ => None,
            },
        ))
        .await?
    } else {
        Value::Null
    };
    let audience = match &plan.organization_id {
        Some(id) => inv
            .organizations
            .iter()
            .find(|o| o["id"] == *id)
            .ok_or_else(|| schema::issue("organization_id", "unknown_organization"))?
            .clone(),
        None if target.is_object() => named(
            target["id"].as_str().ok_or(Error::Changed)?,
            target["name"].as_str().ok_or(Error::Changed)?,
        ),
        None => named(&owner, "Only you"),
    };
    let over_limit = plan
        .agents
        .iter()
        .filter(|a| a.kind == Kind::NewSpecialist)
        .count()
        > inv.remaining;
    let mut agents = vec![];
    if let Some(i) = plan
        .agents
        .iter()
        .position(|a| a.kind == Kind::Connected && a.name.is_some())
        && !computers_enabled(state).await
    {
        return Err(schema::issue(
            format!("agents[{i}].kind"),
            "computer_unavailable",
        ));
    }
    let mut revisions = vec![];
    let describe = security_readiness_service::require_serving(
        &state.db,
        crate::services::guild::CARD_READINESS,
    )
    .await
    .is_ok();
    // Older workers compare the reviewed name directly to the current key label.
    let app_names = matches!(source, Resolution::App)
        && plan.agents.iter().any(|a| a.kind == Kind::Connected)
        && security_readiness_service::require_serving(&state.db, plans::AGENT_NAMES_READY)
            .await
            .is_ok();
    for index in 0..plan.agents.len() {
        let use_reference = match source {
            Resolution::App => app_names,
            Resolution::Review(stored) => stored["revisions"][index]["key_name"].is_string(),
            // An edit detaches the app and can reorder the team. Keep the naming
            // choice only for a connected key carried into the new version.
            Resolution::Draft(Some(previous)) if plan.agents[index].kind == Kind::Connected => {
                let id = plan.agents[index].id.as_deref();
                previous["agents"].as_array().is_some_and(|rows| {
                    rows.iter().enumerate().any(|(i, row)| {
                        previous["revisions"][i]["key_name"].is_string() && row["id"].as_str() == id
                    })
                })
            }
            Resolution::Draft(_) => false,
        };
        let (mut resolved, mut revision) = match Box::pin(resolve_agent(
            &state.db,
            inv,
            &owner,
            plan,
            index,
            over_limit,
            use_reference,
        ))
        .await
        {
            Ok(row) => row,
            Err(Error::Invalid | Error::Plan { .. } | Error::Missing | Error::Conflict)
                if matches!(source, Resolution::Review(_)) =>
            {
                (Value::Null, Value::Null)
            }
            Err(e) => return Err(e),
        };
        let agent = &plan.agents[index];
        if agent.kind == Kind::Cma
            && let Some(id) = agent.id.as_deref()
        {
            revision = Box::pin(cma::planning::resolve(state, actor, id, &mut resolved)).await?;
        }
        if agent.kind == Kind::Connected
            && agent.access == Some(guild_share::Assignment::Department)
        {
            return Err(schema::issue(
                format!("agents[{index}].access"),
                "computer_access",
            ));
        }
        if let Some(choice) = agent.access
            && (agent.kind == Kind::Cma
                || !crate::services::guild::registration::assignment_ready_for(&state.db, choice)
                    .await?)
        {
            return Err(schema::issue(
                format!("agents[{index}].access"),
                "invalid_value",
            ));
        }
        if !describe
            && (agent.tools.is_some()
                || matches!(agent.kind, Kind::NewSpecialist | Kind::Specialist)
                    && plan.directs(&agent.reference))
        {
            return Err(Error::Busy);
        }
        if describe
            && !resolved.is_null()
            && matches!(
                agent.kind,
                Kind::Nyxbot | Kind::NewSpecialist | Kind::Specialist
            )
        {
            resolved["sharing"] =
                json!({"description":agent.job,"show_skills":false,"show_model":false});
            // A coordinator or lead has to read the work and hand parts of it on. The
            // review shows this. Every NyxBot has it.
            if agent.kind != Kind::Nyxbot && plan.directs(&agent.reference) {
                resolved["sharing"]["tools"] = json!(guild_share::Tools::ReadAndCreate);
            } else if let Some(tools) = agent.tools {
                resolved["sharing"]["tools"] = json!(tools);
            }
        }
        if target.is_object() && resolved.is_object() {
            if agent.reference == plan.coordinator {
                if agent.kind == Kind::WorkspaceAgent && resolved["id"] == target["coordinator"]
                    || revision["coordinator_share"].is_string()
                        && revision["coordinator_share"] == target["coordinator"]
                {
                    return Err(schema::issue("coordinator", "already_coordinator"));
                }
                resolved["appointment"] = json!({"replaces":target["coordinator_name"]});
                if target["coordinator"].is_string() && target["coordinator_name"].is_null() {
                    resolved["appointment"]["replaces_unnamed"] = json!(true);
                }
                if agent.kind == Kind::WorkspaceAgent {
                    let pin = &target["workspace_agent"];
                    resolved["name"] = json!(
                        pin["name"]
                            .as_str()
                            .filter(|s| schema::visible_name(s, 100))
                    );
                    if pin["owner"] != json!({"type":"member","id":target["member"]}) {
                        resolved["payer"] = json!("agent_owner");
                    }
                } else if let Some(share) = inv.shares.iter().find(|s| {
                    Some(&s.agent_id) == agent.id.as_ref()
                        && Some(&s.workspace_id) == plan.workspace_id.as_ref()
                        && s.desired
                }) && (share.organization.is_some()
                    || share.member_id != target["member"]
                    || share.access != agent.access.unwrap_or_default()
                    || share.status != guild_share::Status::Active
                    || share.ended_generation == Some(share.generation)
                    || share.observed_generation != Some(share.generation)
                    || share.remote_id.is_none()
                    || !state
                        .guild
                        .as_ref()
                        .is_some_and(|cfg| cfg.runtime_id == share.runtime_id))
                {
                    return Err(Error::Conflict);
                }
            } else {
                resolved["department"] = target["departments"][index].clone();
            }
        }
        if !agent.role_skills.review.is_empty() && resolved.is_object() {
            resolved["role_skills"] = json!(agent.role_skills.review);
        }
        agents.push(resolved);
        revisions.push(revision);
    }
    let (bindings, membership) =
        source_revisions(&state.db, &owner, plan.organization_id.as_deref(), &agents).await?;
    let membership = if target.is_object() {
        target
    } else {
        membership
    };
    Ok(
        json!({"agents":agents,"audience":audience,"payer":owner,"revisions":revisions,"bindings":bindings,"membership":membership}),
    )
}

async fn sharing_model(
    db: &Database,
    owner: &str,
    id: &str,
    enabled: bool,
    choices: &mut Option<BTreeMap<String, Value>>,
) -> Result<(String, Value)> {
    use crate::services::assistant_platform_model::own;
    let (name, model) = if own::is_own(id) {
        let bound = own::resolve(db, owner, id).await?;
        (
            bound.native,
            json!([
                bound.connection,
                bound.epoch,
                bound.revision,
                bound.catalog,
                bound.node
            ]),
        )
    } else {
        let catalog = match choices {
            Some(catalog) => catalog,
            None => choices.insert(model_choices(db, owner, enabled).await?),
        };
        let choice = catalog.get(id).ok_or(Error::Unavailable)?;
        let name = choice["name"]
            .as_str()
            .ok_or(Error::Unavailable)?
            .to_owned();
        let label = if policy::automatic(id) || id == assistant_nyxagent::DEFAULT_MODEL {
            "Default model".into()
        } else {
            crate::services::guild::profile_label(id).unwrap_or(name)
        };
        (label, choice.clone())
    };
    if !schema::visible_name(&name, 100) {
        return Err(Error::Unavailable);
    }
    Ok((name, model))
}

pub(super) async fn missing_sharing_models(
    db: &Database,
    owner: &str,
    agents: &[AssistantAgent],
) -> Result<HashSet<String>> {
    use std::collections::btree_map::Entry;
    if agents.is_empty() {
        return Ok(HashSet::new());
    }
    let enabled = policy::active(db, owner).await?;
    let mut catalog = None;
    let mut available = BTreeMap::new();
    let mut missing = HashSet::new();
    for agent in agents {
        let id = policy::preference(&agent.model, agent.model_choice.as_deref(), enabled, false);
        let ready = match available.entry(id) {
            Entry::Occupied(entry) => *entry.get(),
            Entry::Vacant(entry) => *entry.insert(
                sharing_model(db, owner, id, enabled, &mut catalog)
                    .await
                    .is_ok(),
            ),
        };
        if !ready {
            missing.insert(agent.id.clone());
        }
    }
    Ok(missing)
}

pub(super) async fn sharing_resources(
    state: &AppState,
    agent: &AssistantAgent,
) -> Result<(String, AccessMode, String)> {
    let owner = &agent.user_id;
    let db = &state.db;
    let enabled = policy::active(db, owner).await?;
    let id = policy::preference(&agent.model, agent.model_choice.as_deref(), enabled, false);
    let (name, model) = sharing_model(db, owner, id, enabled, &mut None).await?;
    let contracts =
        if agent.grants.service_ids.is_empty() && agent.grants.platform_service_ids.is_empty() {
            Vec::new()
        } else {
            granted_services(&services(state, owner).await?, agent)
        };
    let (connections, _) = source_revisions(
        db,
        owner,
        None,
        &[json!({"existing":{"services":contracts}})],
    )
    .await?;
    let mode = match agent.access_mode_override {
        Some(mode) => mode,
        None => {
            assistant_settings_service::get(db, owner)
                .await?
                .access_mode
        }
    };
    Ok((
        name,
        mode,
        canonical_digest(&json!([owner, model, contracts, connections])),
    ))
}

// Keep rebindings and replacement memberships detectable even when labels stay the same.
async fn source_revisions(
    db: &Database,
    owner: &str,
    organization: Option<&str>,
    agents: &[Value],
) -> Result<(Value, Value)> {
    use crate::models::{downstream_service, org_membership, user_endpoint, user_service};
    let mut services = std::collections::BTreeSet::new();
    for row in agents {
        if row["organization"].is_object() {
            continue;
        }
        for key in ["existing", "added"] {
            for service in row[key]["services"].as_array().into_iter().flatten() {
                services.insert(service["id"].as_str().ok_or(Error::Invalid)?);
            }
        }
    }
    let mut bindings = BTreeMap::new();
    if !services.is_empty() {
        let ids = services.into_iter().collect::<Vec<_>>();
        let mut catalog = ids.clone();
        let projection = doc! {
            "user_id":1, "endpoint_id":1, "catalog_service_id":1, "api_key_id":1,
            "node_id":1,"credential_binding":1,"auth_method":1,"auth_key_name":1,
            "identity_propagation_mode":1,"identity_include_user_id":1,"identity_include_email":1,
            "identity_include_name":1,"identity_include_principal":1,"identity_jwt_audience":1,
            "forward_access_token":1,"inject_delegation_token":1,"delegation_token_scope":1,
            "url":1,"base_url":1,"destination_targets":1,"provider_config_id":1,
            "service_type":1,"ssh_auth_mode":1,"admin_only":1
        };
        let connections: Vec<_> = db
            .collection::<Document>(user_service::COLLECTION_NAME)
            .find(doc! {"_id":{"$in":&ids}})
            .projection(projection.clone())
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
        let mut destinations = BTreeMap::new();
        for (collection, ids) in [
            (user_endpoint::COLLECTION_NAME, endpoints),
            (downstream_service::COLLECTION_NAME, catalog),
        ] {
            let mut fields = projection.clone();
            if collection == downstream_service::COLLECTION_NAME {
                fields.insert("identity_include_client", 1);
            }
            let records: Vec<_> = db
                .collection::<Document>(collection)
                .find(doc! {"_id":{"$in":ids}})
                .projection(fields)
                .sort(doc! {"_id":1})
                .await?
                .try_collect()
                .await?;
            for mut row in records {
                if row.get_bool("identity_include_client") != Ok(true) {
                    row.remove("identity_include_client");
                }
                let id = row
                    .get_str("_id")
                    .map_err(|_| Error::Unavailable)?
                    .to_owned();
                destinations.insert(id, canonical_digest(&json!(row)));
            }
        }
        for id in ids {
            let connection = connections
                .iter()
                .find(|r| r.get_str("_id").ok() == Some(id));
            let destination = |key: &str| {
                connection
                    .and_then(|r| r.get_str(key).ok())
                    .and_then(|k| destinations.get(k))
            };
            bindings.insert(
                id,
                canonical_digest(&json!([
                    connection,
                    destination("endpoint_id"),
                    destination("catalog_service_id"),
                    destinations.get(id)
                ])),
            );
        }
    }
    let membership = if let Some(org) = organization {
        let membership = db
            .collection::<Document>(org_membership::COLLECTION_NAME)
            .find_one(doc! {"org_user_id":org,"member_user_id":owner,"revoked_at":null})
            .projection(doc! {"role":1,"eligibility_revision":1})
            .await?
            .ok_or(Error::Invalid)?;
        json!(canonical_digest(&json!(membership)))
    } else {
        Value::Null
    };
    Ok((json!(bindings), membership))
}
// Bind a validated live agent to the local transaction. Ignore unrelated
// edits (such as display metadata) and never copy its prompts or memory.
pub(super) fn authority(a: &AssistantAgent) -> String {
    canonical_digest(&json!([
        a.id,
        a.user_id,
        a.kind,
        a.name,
        a.grants,
        a.operation_scopes,
        a.machine_node_ids,
        a.machine_access,
        a.saved_login_ids,
        a.skills,
        a.system_skill_overrides,
        a.skillsets,
        a.model,
        a.model_choice,
        a.access_mode_override,
    ]))
}

// A workspace event can refresh an already published share. Only the same
// reviewed choice and registration can wait for that refresh.
fn check_publication(share: &guild_share::Share, remote: Option<&str>) -> Result<()> {
    let Some(remote) = remote else { return Ok(()) };
    if share.remote_id.as_deref() != Some(remote)
        || share.ended_generation == Some(share.generation)
    {
        return Err(Error::Changed);
    }
    match share.status {
        guild_share::Status::Pending | guild_share::Status::Retrying => Err(Error::Unavailable),
        guild_share::Status::Active if share.observed_generation == Some(share.generation) => {
            Ok(())
        }
        _ => Err(Error::Changed),
    }
}

// Re-resolve in the same owner inventory as review. Earlier steps may have
// created an agent or published it. Accept only those exact receipts.
pub(super) async fn check_step(
    state: &AppState,
    person: Person,
    plan: &Plan,
    approved: &Value,
    run: &crate::models::workspace_proposal::Creation,
    required: &[usize],
) -> Result<Option<String>> {
    use apply::result;
    // Workspace registrations are checked against the sealed destination by hire::recheck.
    if let [i] = required
        && plan.agents[*i].kind == Kind::WorkspaceAgent
    {
        return Ok(None);
    }
    let owner = person.user.to_string();
    let inv = Box::pin(load(
        state,
        Actor::Human(person),
        plan.organization_id.is_some(),
    ))
    .await?;
    if let Some(org) = &plan.organization_id
        && !inv
            .organizations
            .iter()
            .any(|o| o["id"] == *org && o == &approved["audience"])
    {
        return Err(Error::Changed);
    }
    let mut live = json!({"agents":[],"revisions":[]});
    let mut completed = Vec::new();
    for &i in required {
        let index = Some(i as i32);
        let old = &approved["agents"][i];
        let previous = &approved["revisions"][i];
        let directs = plan.directs(&plan.agents[i].reference);
        if !plan.agents[i].matches_hire_access(old) {
            return Err(Error::Changed);
        }
        if directs
            && matches!(plan.agents[i].kind, Kind::NewSpecialist | Kind::Specialist)
            && old["sharing"]["tools"] != "read_and_create"
        {
            return Err(Error::Changed);
        }
        let (row, rev) = if plan.agents[i].kind == Kind::Cma {
            // A worker may only verify the registration through the workspace.
            // The signed-in decision already checked the preset and ownership.
            cma::planning::gate(&state.db, &owner).await?;
            if old["id"] != json!(plan.agents[i].id) || old["ready"] != true {
                return Err(Error::Changed);
            }
            (old.clone(), previous.clone())
        } else if let Some(org) = old["organization"]["id"].as_str() {
            let id = old["id"].as_str().ok_or(Error::Changed)?;
            let (_, policy, _) = inv
                .specialists
                .get(id)
                .filter(|(a, p, _)| a.user_id == org && p["can_publish"] == true)
                .ok_or(Error::Changed)?;
            if policy != &old["organization"]
                || result(run, "agent", index).is_some_and(|seen| seen != id)
            {
                return Err(Error::Changed);
            }
            let current = inv.shares.iter().find(|s| {
                s.agent_id == id && Some(s.workspace_id.as_str()) == result(run, "workspace", None)
            });
            if let Some(generation) = result(run, "consent", index) {
                let share = current.ok_or(Error::Changed)?;
                if share.generation.to_string() != generation
                    || directs && share.tools != guild_share::Tools::ReadAndCreate
                    || !share.desired
                    || json!(share.access) != old["access"]
                    || share
                        .organization
                        .as_ref()
                        .is_none_or(|c| c.requires_confirmation || json!(c.mode) != old["mode"])
                    || !state
                        .guild
                        .as_ref()
                        .is_some_and(|config| config.runtime_id == share.runtime_id)
                {
                    return Err(Error::Changed);
                }
                check_publication(share, result(run, "share", index))?;
            } else if current.is_some() {
                return Err(Error::Changed);
            }
            Box::pin(resolve_agent(
                &state.db, &inv, &owner, plan, i, false, false,
            ))
            .await?
        } else if let Some(id) = result(run, "agent", index) {
            let a = inv
                .agents
                .iter()
                .find(|a| a.id == id)
                .ok_or(Error::Changed)?;
            if !inv.worker_available
                || a.name != old["handle"]
                || a.is_nyxbot() != (plan.agents[i].kind == Kind::Nyxbot)
                || json!(a.access_mode_override.unwrap_or(inv.mode)) != old["mode"]
                || inv.model(a) != old["model"]
            {
                return Err(Error::Changed);
            }
            let current = inv.shares.iter().find(|s| {
                s.agent_id == id && Some(s.workspace_id.as_str()) == result(run, "workspace", None)
            });
            if let Some(generation) = result(run, "consent", index) {
                let share = current.ok_or(Error::Changed)?;
                if share.generation.to_string() != generation
                    || directs && share.tools != guild_share::Tools::ReadAndCreate
                    || plan.agents[i].department_id.is_some()
                        && share.tools != plan.agents[i].tools.unwrap_or_default()
                    || share.access != plan.agents[i].access.unwrap_or_default()
                    || !share.desired
                    || Some(share.workspace_id.as_str()) != result(run, "workspace", None)
                    || !state
                        .guild
                        .as_ref()
                        .is_some_and(|config| config.runtime_id == share.runtime_id)
                {
                    return Err(Error::Changed);
                }
                check_publication(share, result(run, "share", index))?;
            } else if ((!plan.appoints() || current.is_none()) && inv.reason(id).is_some())
                || json!(current.map(|s| s.generation)) != previous["share"]
            {
                return Err(Error::Changed);
            }
            team::validate_agent_model(&state.db, &owner, a, inv.model(a))
                .await
                .map_err(|_| Error::Changed)?;
            if let Some(choice) = inv.models.get(inv.model(a))
                && json!([choice["offering"], choice["authorization_revision"]])
                    != previous["model"]
            {
                return Err(Error::Changed);
            }
            let mut expected = old["existing"].clone();
            let access = inv.existing(a);
            for k in ["services", "skills", "machines"] {
                for added in old["added"][k].as_array().into_iter().flatten() {
                    if added.get("model").is_some() {
                        if !a
                            .grants
                            .platform_service_ids
                            .iter()
                            .any(|v| v == &added["id"])
                        {
                            return Err(Error::Changed);
                        }
                        continue;
                    }
                    let mut value = access[k]
                        .as_array()
                        .and_then(|rs| rs.iter().find(|r| r["id"] == added["id"]))
                        .cloned()
                        .ok_or(Error::Changed)?;
                    if k == "machines" {
                        value["online"] = added["online"].clone();
                    }
                    if &value != added {
                        return Err(Error::Changed);
                    }
                    expected[k]
                        .as_array_mut()
                        .ok_or(Error::Changed)?
                        .push(added.clone());
                }
            }
            for (service, digest) in previous["contracts"].as_object().into_iter().flatten() {
                if scopes::contract_digest(a.operation_scopes.get(service)) != *digest {
                    return Err(Error::Changed);
                }
            }
            let current = scope_digests(&a.operation_scopes);
            for (service, rules) in previous["scopes"].as_object().into_iter().flatten() {
                if access["services"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|v| v["id"] == *service)
                    && current[service].as_array().is_none_or(|now| {
                        now.iter()
                            .any(|v| rules.as_array().is_none_or(|r| !r.contains(v)))
                    })
                {
                    return Err(Error::Changed);
                }
            }
            for pin in system::read_view(a, inv.system.as_ref())
                .skills
                .iter()
                .filter(|p| !p.disabled)
            {
                let digest = canonical_digest(&json!([pin.version, pin.sha256, pin.dependencies]));
                if previous["skills"][&pin.skill_id] != digest
                    && !["pins", "inherited"].iter().any(|k| {
                        previous[*k]
                            .as_array()
                            .is_some_and(|v| v.contains(&json!(pin)))
                    })
                {
                    return Err(Error::Changed);
                }
            }
            completed.push((i, expected));
            (json!({"existing":access}), Value::Null)
        } else {
            Box::pin(resolve_agent(
                &state.db,
                &inv,
                &owner,
                plan,
                i,
                inv.remaining == 0,
                previous["key_name"].is_string(),
            ))
            .await?
        };
        for (k, v) in [("agents", row), ("revisions", rev)] {
            let rows = live[k].as_array_mut().ok_or(Error::Unavailable)?;
            if rows.len() <= i {
                rows.resize(i + 1, Value::Null);
            }
            rows[i] = v;
        }
    }
    let (bindings, membership) = source_revisions(
        &state.db,
        &owner,
        plan.organization_id.as_deref(),
        live["agents"].as_array().ok_or(Error::Unavailable)?,
    )
    .await?;
    live["bindings"] = bindings;
    if plan.workspace_id.is_none() && approved["membership"] != membership {
        return Err(Error::Changed);
    }
    for &i in required {
        if let Some((_, expected)) = completed.iter().find(|(j, _)| *j == i) {
            if review::grew(expected, &live["agents"][i]["existing"], approved, &live) {
                return Err(Error::Changed);
            }
        } else if review::changed(approved, &live, i) {
            return Err(Error::Changed);
        }
    }
    let local = if let [i] = required
        && !matches!(plan.agents[*i].kind, Kind::Cma | Kind::Connected)
    {
        result(run, "agent", Some(*i as i32)).or(plan.agents[*i].id.as_deref())
    } else {
        None
    };
    Ok(local
        .and_then(|id| {
            inv.agents
                .iter()
                .find(|a| a.id == id)
                .or_else(|| inv.specialists.get(id).map(|(a, _, _)| a))
        })
        .map(authority))
}

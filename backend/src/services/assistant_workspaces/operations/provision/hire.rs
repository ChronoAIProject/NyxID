//! Existing workspaces have no setup marker. Pin the exact owner, membership
//! and destination labels at review, and merge only into the live roster.
use super::*;
use crate::services::assistant_workspaces::setup::{
    Actor as Reviewer, plans,
    schema::{Kind, Plan, visible_name},
};

// The app has no personal workspace session. The service directory can only
// check entered memberships for the authenticated subject.
pub(in crate::services::assistant_workspaces) async fn destination(
    state: &AppState,
    owner: &str,
    workspace: &str,
) -> Result<String> {
    let ws = WorkspaceId::try_from(workspace.to_owned()).map_err(|_| Error::Missing)?;
    let bearer = directory_token(state).await?;
    let mut request = call(state, "findWorkspaces", None, None)?;
    request.request = request.request.json(&FindWorkspaces {
        subject: owner.to_owned(),
        organization_ids: vec![],
    });
    let found: Found = parse(&request.send_directory(&bearer).await?)?;
    let mut entries = found.workspaces.into_iter().filter(|w| w.id == ws);
    let place = entries.next().ok_or(Error::Missing)?;
    if entries.next().is_some()
        || !place.entered
        || place.state != Lifecycle::Active
        || !matches!(place.role, Role::Owner | Role::Admin)
    {
        return Err(Error::Missing);
    }
    Ok(place.name)
}

async fn workspace_info(state: &AppState, person: Person, ws: &WorkspaceId) -> Result<Workspace> {
    let place: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
            .send(state, person)
            .await?,
    )?;
    require(place.id == *ws)?;
    Ok(place)
}

async fn managed(state: &AppState, person: Person, ws: &WorkspaceId) -> Result<(Value, MemberId)> {
    let me: Me = parse(
        &call(state, "getMe", None, None)?
            .send(state, person)
            .await?,
    )?;
    require(me.subject == person.user.to_string() && me.person_present)?;
    let mut entries = me.memberships.into_iter().filter(|m| m.workspace_id == *ws);
    let member = entries.next().ok_or(if me.partial {
        Error::Unavailable
    } else {
        Error::Missing
    })?;
    if entries.next().is_some() || !matches!(member.role, Some(Role::Owner | Role::Admin)) {
        return Err(Error::Missing);
    }
    let place = workspace_info(state, person, ws).await?;
    Ok((json!(place), member.member_id))
}

async fn personal(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
) -> Result<(Value, MemberId, Vec<Value>)> {
    let (place, member) = managed(state, person, ws).await?;
    let rows = person_pages(state, person, "listDepartments", Some(ws)).await?;
    Ok((place, member, rows))
}

pub(in crate::services::assistant_workspaces) enum LiveCoordinator {
    Vacant,
    Hire(i32),
    Other,
}

impl LiveCoordinator {
    pub(in crate::services::assistant_workspaces) fn hire_index(self) -> Option<i32> {
        match self {
            Self::Hire(index) => Some(index),
            _ => None,
        }
    }
}

// Resolve the current appointment even if a registration or appointment
// reply was lost, or an administrator appointed a different hire manually.
// The person can stop without this read. Removal must fail closed.
pub(in crate::services::assistant_workspaces) async fn live_coordinator(
    state: &AppState,
    person: Person,
    workspace: &str,
    run: &crate::models::workspace_proposal::Creation,
) -> Result<LiveCoordinator> {
    let ws = WorkspaceId::try_from(workspace.to_owned()).map_err(|_| Error::Changed)?;
    require(result(run, "workspace", None) == Some(workspace))?;
    let Some(coordinator) = workspace_info(state, person, &ws).await?.coordinator else {
        return Ok(LiveCoordinator::Vacant);
    };
    if let Some(share) = run
        .steps
        .iter()
        .find(|s| s.kind == "share" && s.result.as_deref() == Some(coordinator.as_str()))
    {
        return share.index.map(LiveCoordinator::Hire).ok_or(Error::Changed);
    }
    let row: Value = parse(
        &call(
            state,
            "getAgent",
            Some(&ws),
            Some(Resource::Agent(&coordinator)),
        )?
        .send(state, person)
        .await?,
    )?;
    require(row["id"] == coordinator.as_str())?;
    let runtime: RuntimeId = id(&row["runtime_id"])?;
    if runtime.as_str() != state.guild.as_ref().ok_or(Error::Unavailable)?.runtime_id {
        return Ok(LiveCoordinator::Other);
    }
    let local = row["external_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Changed)?;
    Ok(run
        .steps
        .iter()
        .find(|s| s.kind == "agent" && s.result.as_deref() == Some(local))
        .and_then(|s| s.index)
        .map_or(LiveCoordinator::Other, LiveCoordinator::Hire))
}

async fn chat_target(
    state: &AppState,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
    ws: &WorkspaceId,
    coordinator_only: bool,
    candidate: Option<&AgentId>,
) -> Result<(Value, MemberId, Vec<Value>)> {
    let binding = delegated::source(&state.db, chat)
        .await?
        .ok_or(Error::Refused)?;
    let facts = delegated::Facts::open(state, chat, &binding).await?;
    let member = facts
        .memberships()
        .iter()
        .find(|m| m.workspace_id == *ws)
        .ok_or(Error::Missing)?;
    let current = facts.select(member).await?;
    if !current.can_manage {
        return Err(Error::Missing);
    }
    let team = match current.team().await {
        Ok(team) => Some(team),
        Err(_) if coordinator_only => None,
        Err(e) => return Err(e),
    };
    let mut place = json!(current.info());
    if let Some(id) = candidate {
        place["workspace_agent"] = json!(actions::find_agent(&current, id).await?);
    }
    if let Some(page) = &team {
        place["coordinator_name"] = json!(current.coordinator_name(page).await);
    }
    let rows = team
        .into_iter()
        .flat_map(|page| page.departments)
        .map(|d| json!({"id":d.id,"name":d.name,"state":"active"}))
        .collect();
    let member = current.member.clone();
    facts.finish().await?;
    Ok((place, member, rows))
}

pub(in crate::services::assistant_workspaces) async fn check_manager(
    state: &AppState,
    actor: Reviewer<'_>,
    id: &str,
) -> Result<()> {
    let ws = WorkspaceId::try_from(id.to_owned()).map_err(|_| Error::Missing)?;
    let (place, _, _) = match actor {
        Reviewer::Human(person) => personal(state, person, &ws).await?,
        Reviewer::Chat(chat) => chat_target(state, chat, &ws, false, None).await?,
    };
    if place["id"] != id || place["state"] != "active" {
        return Err(Error::Missing);
    }
    Ok(())
}

pub(in crate::services::assistant_workspaces) async fn template_source(
    state: &AppState,
    actor: Reviewer<'_>,
    ws: &WorkspaceId,
) -> Result<(Value, String, Vec<Value>, Vec<Value>)> {
    match actor {
        Reviewer::Human(person) => {
            let (place, member, departments) = personal(state, person, ws).await?;
            let agents = person_pages(state, person, "listAgents", Some(ws)).await?;
            Ok((place, member.to_string(), agents, departments))
        }
        Reviewer::Chat(chat) => {
            let binding = delegated::source(&state.db, chat)
                .await?
                .ok_or(Error::Refused)?;
            let facts = delegated::Facts::open(state, chat, &binding).await?;
            let member = facts
                .memberships()
                .iter()
                .find(|m| m.workspace_id == *ws)
                .ok_or(Error::Missing)?;
            let current = facts.select(member).await?;
            let (agents, departments) = current.template_roster().await?;
            let result = (
                json!(current.info()),
                current.member.to_string(),
                agents,
                departments,
            );
            facts.finish().await?;
            Ok(result)
        }
    }
}

pub(in crate::services::assistant_workspaces) async fn inspect(
    state: &AppState,
    chat: &crate::services::assistant_acknowledgement_service::ChatAuthority,
    ws: &WorkspaceId,
) -> Result<Value> {
    plans::hire_ready(state, &chat.user_id).await?;
    let (place, _, departments) = chat_target(state, chat, ws, false, None).await?;
    if place["state"] != "active" || place["spend_unit"] != "credit" {
        return Err(Error::Missing);
    }
    if !place["stopped"].is_null() {
        return Ok(json!({"workspace_id":ws,"stopped":true,"reason":place["stopped"]["reason"]}));
    }
    Ok(
        json!({"workspace_id":ws,"stopped":false,"departments":departments,
        "coordinator":place["coordinator"],"coordinator_name":place["coordinator_name"]}),
    )
}

pub(super) fn agent_pin(row: &Value, expected: &str) -> Result<Value> {
    require(
        row["id"] == expected
            && row["state"] == "active"
            && row["enabled"] == true
            && row["external_id"].is_string()
            && row["name"].is_string(),
    )?;
    let owner: AgentOwner = id(&row["owner"])?;
    let runtime: RuntimeId = id(&row["runtime_id"])?;
    Ok(
        json!({"id":expected,"owner":owner,"runtime_id":runtime,"external_id":row["external_id"],"name":row["name"]}),
    )
}

pub(in crate::services::assistant_workspaces) async fn agent_owner(
    state: &AppState,
    viewer: Option<Person>,
    membership: &Value,
) -> Result<Value> {
    let owner: AgentOwner = id(&membership["workspace_agent"]["owner"])?;
    let AgentOwner::Member(member) = owner else {
        return Ok(json!({"type":"workspace"}));
    };
    if membership["member"] == member.as_str() {
        return Ok(json!({"type":"you"}));
    }
    let mut label = json!({"type":"member"});
    if let Some(person) = viewer {
        let ws = id(&membership["id"])?;
        if let Ok(rows) = person_pages(state, person, "listMembers", Some(&ws)).await {
            let mut matches = rows.iter().filter(|row| row["id"] == member.as_str());
            if let Some(row) = matches.next()
                && matches.next().is_none()
                && row["active"] == true
                && let Some(name) = row["display_name"].as_str()
                && visible_name(name, 100)
            {
                label["name"] = json!(name);
            }
        }
    }
    Ok(label)
}

pub(in crate::services::assistant_workspaces) async fn target(
    state: &AppState,
    actor: Reviewer<'_>,
    plan: &Plan,
    reviewed: Option<&Value>,
) -> Result<Value> {
    let ws: WorkspaceId = id(&json!(plan.workspace_id))?;
    let coordinator_only = plan.appoints() && plan.agents.len() == 1;
    let candidate = plan
        .workspace_agent()
        .map(|a| id::<AgentId>(&json!(a.id)))
        .transpose()?;
    let (place, member, rows) = match actor {
        Reviewer::Human(person) if coordinator_only => {
            let (place, member) = managed(state, person, &ws).await?;
            (place, member, Vec::new())
        }
        Reviewer::Human(person) => personal(state, person, &ws).await?,
        Reviewer::Chat(chat) => {
            chat_target(state, chat, &ws, coordinator_only, candidate.as_ref()).await?
        }
    };
    if place["id"] != ws.as_str() || place["state"] != "active" || place["spend_unit"] != "credit" {
        return Err(Error::Missing);
    }
    if !place["stopped"].is_null() {
        return Err(Error::Reason(StatusCode::CONFLICT, "workspace_stopped"));
    }
    let mut departments = Vec::new();
    for agent in &plan.agents {
        if agent.reference == plan.coordinator {
            departments.push(Value::Null);
            continue;
        }
        let dep = agent.department_id.as_deref().ok_or(Error::Changed)?;
        let mut matches = rows.iter().filter(|d| d["id"] == dep);
        let d = matches.next().ok_or(Error::Missing)?;
        if matches.next().is_some() || d["state"] != "active" || !d["name"].is_string() {
            return Err(Error::Missing);
        }
        departments.push(json!({"id":dep,"name":d["name"]}));
    }
    let mut target = json!({"id":ws,"member":member,"owner":place["owner"],"name":place["name"],"departments":departments});
    if plan.appoints() {
        target["revision"] = place["revision"].clone();
        target["coordinator"] = place["coordinator"].clone();
        if let Some(id) = candidate
            && place["coordinator"] != id.as_str()
        {
            let row = match actor {
                Reviewer::Human(person) => parse(
                    &call(state, "getAgent", Some(&ws), Some(Resource::Agent(&id)))?
                        .send(state, person)
                        .await?,
                )?,
                Reviewer::Chat(_) => place["workspace_agent"].clone(),
            };
            target["workspace_agent"] = agent_pin(&row, id.as_str())?;
        }
        if !place["coordinator"].is_null()
            && reviewed.is_none_or(|old| {
                old["coordinator"] == place["coordinator"] && old["coordinator_name"].is_string()
            })
        {
            let prior: AgentId = id(&place["coordinator"])?;
            let name = match actor {
                Reviewer::Human(person) => {
                    let request =
                        call(state, "getAgent", Some(&ws), Some(Resource::Agent(&prior)))?;
                    request
                        .send(state, person)
                        .await
                        .ok()
                        .and_then(|bytes| parse::<Value>(&bytes).ok())
                        .filter(|row| row["id"] == prior.as_str())
                        .and_then(|row| row["name"].as_str().map(str::to_owned))
                }
                Reviewer::Chat(_) => place["coordinator_name"].as_str().map(str::to_owned),
            }
            .filter(|s| !s.trim().is_empty());
            // The immutable ID and revision always have to match. A label
            // becoming available or unreadable cannot change the decision.
            if let Some(label) = name
                .as_deref()
                .or_else(|| reviewed?["coordinator_name"].as_str())
            {
                target["coordinator_name"] = json!(label);
            }
        }
    }
    Ok(target)
}

pub(in crate::services::assistant_workspaces) async fn recheck(
    state: &AppState,
    person: Person,
    plan: &Plan,
    approved: &Value,
    run: &crate::models::workspace_proposal::Creation,
) -> Result<Value> {
    plans::hire_ready(state, &person.user.to_string()).await?;
    let expected = &approved["membership"];
    let live = target(state, Reviewer::Human(person), plan, Some(expected)).await?;
    if plan.appoints() {
        let step = run
            .steps
            .iter()
            .find(|s| s.kind == "coordinator")
            .ok_or(Error::Changed)?;
        // A receipt or a lost reply can only confirm this exact appointment.
        // Keep the manager and department checks for any remaining hires.
        if step.result.is_some()
            || (step.attempted_at.is_some() && live["coordinator"] != expected["coordinator"])
        {
            let i = plan
                .agents
                .iter()
                .position(|a| a.reference == plan.coordinator)
                .ok_or(Error::Changed)?;
            let appointed = remote(run, i).ok_or(Error::Changed)?;
            require(
                step.revision.is_some()
                    && step.revision == expected["revision"].as_i64()
                    && step.result.as_deref().is_none_or(|s| s == appointed)
                    && live["coordinator"] == appointed
                    && ["id", "member", "owner", "departments"]
                        .iter()
                        .all(|key| live[*key] == expected[*key]),
            )?;
            return Ok(live);
        }
    }
    // Any appointment write or replay still requires the full original review.
    require(&live == expected)?;
    Ok(live)
}

pub(super) async fn workspace(w: &Work<'_>, ws: &WorkspaceId) -> Result<(Value, MemberId)> {
    let approved = &w.payload["resolved"];
    require(w.plan.workspace_id.as_deref() == Some(ws.as_str()))?;
    let place = recheck(w.state, w.person, w.plan, approved, w.run).await?;
    let member = id(&place["member"])?;
    Ok((place, member))
}

async fn department(w: &Work<'_>, ws: &WorkspaceId, i: usize) -> Result<Value> {
    let expected = &w.payload["resolved"]["agents"][i]["department"];
    let dep: DepartmentId = id(&expected["id"])?;
    let row = send(
        w,
        call(
            w.state,
            "getDepartment",
            Some(ws),
            Some(Resource::Department(&dep)),
        )?,
    )
    .await?;
    require(
        row["id"] == dep.as_str() && row["name"] == expected["name"] && row["state"] == "active",
    )?;
    Ok(row)
}

fn party(w: &Work<'_>, i: usize) -> Result<Party> {
    Ok(Party::Agent(id(&json!(remote(w.run, i)))?))
}

pub(super) async fn join(
    w: &Work<'_>,
    ticket: &Ticket,
    ws: &WorkspaceId,
    s: &Step,
) -> Result<String> {
    let i = s.index.ok_or(Error::Changed)? as usize;
    let row = department(w, ws, i).await?;
    let dep: DepartmentId = id(&row["id"])?;
    let agent = party(w, i)?;
    let mut roster: Vec<Party> = id(&row["members"])?;
    if roster.contains(&agent) {
        return Ok(dep.to_string());
    }
    // The receiver includes the lead in reads and adds it implicitly on writes.
    roster.retain(|p| json!(p) != row["leader"]);
    if roster.len() >= 200 {
        return Err(Error::Reason(StatusCode::CONFLICT, "limit_reached"));
    }
    roster.push(agent);
    may_write(s)?;
    let revision: Revision = id(&row["revision"])?;
    let mut request = call(
        w.state,
        "updateDepartment",
        Some(ws),
        Some(Resource::Department(&dep)),
    )?
    .at_revision(revision)?;
    request.request = request
        .request
        .json(&UpdateDepartment {
            members: Some(roster),
            ..Default::default()
        })
        .header("Idempotency-Key", format!("{}-{}", s.key, revision.0));
    // A replay after an unrelated edit uses the new revision and roster. A
    // lost response is reconciled by the membership read before any retry.
    match write(w, ticket, request).await {
        Err(Error::Changed) => return Err(Error::Unavailable),
        other => {
            other?;
        }
    }
    verify_member(w, ws, i).await?;
    Ok(dep.to_string())
}

async fn verify_member(w: &Work<'_>, ws: &WorkspaceId, i: usize) -> Result<()> {
    let row = department(w, ws, i).await?;
    let members: Vec<Party> = id(&row["members"])?;
    if !members.contains(&party(w, i)?) {
        return Err(Error::Conflict);
    }
    Ok(())
}

pub(super) async fn verify(w: &Work<'_>, ws: &WorkspaceId, step: &Step) -> Result<String> {
    let required = crate::services::assistant_workspaces::setup::apply::dependencies(w.plan, step);
    if required.is_empty() {
        // No more writes or department assignments. The signed-in workspace
        // read only needs to confirm the approved agent still coordinates it.
        plans::hire_ready(w.state, &w.head.user_id).await?;
        require(w.plan.appoints() && w.plan.workspace_id.as_deref() == Some(ws.as_str()))?;
        let live = workspace_info(w.state, w.person, ws).await?;
        require(live.coordinator == Some(agent(w, &w.plan.coordinator)?))?;
    } else {
        let (_, member) = workspace(w, ws).await?;
        Box::pin(workers(w, ws, &member, &required, true)).await?;
    }
    for (i, spec) in w.plan.agents.iter().enumerate() {
        if spec.reference == w.plan.coordinator {
            require(
                result(w.run, "coordinator", None) == Some(agent(w, &spec.reference)?.as_str()),
            )?;
            if spec.kind == Kind::WorkspaceAgent {
                continue;
            }
            // Publication ran before the appointment. Make discovery work
            // even if the workspace update event has not arrived yet.
            crate::services::guild::registration::coordinator_hint(
                &w.state.db,
                &w.head.user_id,
                result(w.run, "agent", Some(i as i32)).ok_or(Error::Changed)?,
                ws.as_str(),
                true,
            )
            .await?;
        } else {
            verify_member(w, ws, i).await?;
        }
    }
    Ok(ws.to_string())
}

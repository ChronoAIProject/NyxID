//! Receiver writes for a sealed workspace decision.
use super::*;
use crate::{
    models::workspace_proposal::Step,
    services::assistant_workspaces::setup::{
        apply::{Ticket, Work, remote, result},
        inventory::{connected_name, personal_key},
    },
};
use guild_client::contract::runtime::{
    CreateRuntime, Delivery, NewAgentOwner, PutAgent, RuntimeVisibility,
};

pub(in crate::services::assistant_workspaces) mod hire;

const MARKER: &str = "nyxid.ai/setup";
const RUNTIME_NAME: &str = "NyxID personal agents";

fn id<T: DeserializeOwned>(v: &Value) -> Result<T> {
    serde_json::from_value(v.clone()).map_err(|_| Error::Changed)
}
fn require(ok: bool) -> Result<()> {
    if ok { Ok(()) } else { Err(Error::Changed) }
}
fn external_id(s: &Step) -> Option<String> {
    s.send_external_id.then(|| format!("nyxid.ai:{}", s.key))
}

fn marked(v: &Value, s: &Step) -> bool {
    v["extensions"][MARKER] == s.key
}
pub(in crate::services::assistant_workspaces) fn within_window(s: &Step) -> bool {
    s.attempted_at.is_none_or(|t| {
        chrono::Utc::now() + chrono::Duration::minutes(2)
            < t.to_chrono() + chrono::Duration::days(7)
    })
}
fn may_write(s: &Step) -> Result<()> {
    if within_window(s) {
        Ok(())
    } else {
        Err(Error::Reason(StatusCode::CONFLICT, "unknown"))
    }
}

async fn send(w: &Work<'_>, request: Call) -> Result<Value> {
    parse(&request.send(w.state, w.person).await?)
}
async fn write(w: &Work<'_>, ticket: &Ticket, request: Call) -> Result<Value> {
    parse(&request.send_for_setup(w.state, w.person, ticket).await?)
}

// The marker identifies the resource even after a cached refusal. Only an
// actual write response can advance the wire key, never a failed preflight.
async fn keyed(w: &Work<'_>, ticket: &Ticket, s: &Step, mut request: Call) -> Result<Value> {
    let attempt = w.head.write_attempts.get(&s.key).copied().unwrap_or(0);
    let key = if attempt == 0 {
        s.key.clone()
    } else {
        format!("{}-{attempt}", s.key)
    };
    request.request = request.request.header("Idempotency-Key", key);
    let bearer = w.person.bearer(w.state).await?;
    ticket.check_dispatch(w.state).await?;
    let answer = request.send_with(bearer).await;
    // Only a dispatched appointment can have a lost reply. A readiness
    // failure during preflight must leave the shares alone.
    if s.kind == "coordinator"
        && answer.as_ref().map_or_else(Error::uncertain, |_| true)
        && let Some(ws) = result(w.run, "workspace", None)
    {
        crate::services::guild::coordinator_changed(w.state, ws).await;
    }
    let answer = if s.send_external_id {
        contract::checked(w.state, answer).await
    } else {
        answer
    };
    match answer {
        Err(
            e @ (Error::Conflict
            | Error::Missing
            | Error::Refused
            | Error::Invalid
            | Error::Changed),
        )
        | Err(e @ Error::Reason(_, _))
            if !matches!(
                e,
                Error::Reason(StatusCode::TOO_MANY_REQUESTS, _)
                    | Error::Reason(
                        _,
                        "person_required" | "idempotency_in_flight" | "workspace_stopped"
                    )
            ) =>
        {
            ticket.refused(w.state, s, Some(attempt)).await?;
            if s.kind == "workspace" && matches!(e, Error::Reason(_, "already_exists")) {
                return Err(Error::Reason(StatusCode::CONFLICT, "prefix_taken"));
            }
            Err(e)
        }
        // Some refusals (such as a throttle) keep the key for a retry.
        Err(e)
            if s.kind == "coordinator"
                && !e.uncertain()
                && !matches!(e, Error::Reason(_, "idempotency_in_flight")) =>
        {
            ticket.refused(w.state, s, None).await?;
            Err(e)
        }
        other => parse(&other?),
    }
}

async fn pages(w: &Work<'_>, name: &'static str, ws: Option<&WorkspaceId>) -> Result<Vec<Value>> {
    person_pages(w.state, w.person, name, ws).await
}

pub(super) async fn person_pages(
    state: &AppState,
    person: Person,
    name: &'static str,
    ws: Option<&WorkspaceId>,
) -> Result<Vec<Value>> {
    person_pages_for(state, person, name, ws, None).await
}

pub(super) async fn person_pages_for(
    state: &AppState,
    person: Person,
    name: &'static str,
    ws: Option<&WorkspaceId>,
    may_start_for: Option<StartFor>,
) -> Result<Vec<Value>> {
    collect(state, person, name, ws, may_start_for, None).await
}

async fn collect(
    state: &AppState,
    person: Person,
    name: &'static str,
    ws: Option<&WorkspaceId>,
    may_start_for: Option<StartFor>,
    external: Option<&str>,
) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..100 {
        let mut req = call(state, name, ws, None)?;
        req.request = req.request.query(&[("limit", PAGE_SIZE)]);
        if let Some(work) = &may_start_for {
            req.request = req.request.query(&[("may_start_for", work)]);
        }
        if let Some(after) = &cursor {
            req.request = req.request.query(&[("cursor", after)]);
        }
        if let Some(id) = external {
            req.request = req.request.query(&[("external_id", id)]);
        }
        let answer = req.send(state, person).await;
        let bytes = if external.is_some() {
            contract::checked(state, answer).await?
        } else {
            answer?
        };
        #[derive(Deserialize)]
        struct ReadPage {
            #[serde(default)]
            partial: bool,
            #[serde(flatten)]
            page: Page<Value>,
        }
        let ReadPage { partial, page } = parse(&bytes)?;
        if partial || page.items.len() > PAGE_SIZE {
            return Err(Error::Unavailable);
        }
        rows.extend(page.items);
        let Some(next) = page.next_cursor else {
            return Ok(rows);
        };
        if next.is_empty() || next.len() > 512 || Some(&next) == cursor.as_ref() {
            return Err(Error::Unavailable);
        }
        cursor = Some(next);
    }
    Err(Error::Unavailable)
}

fn owner(w: &Work<'_>) -> Owner {
    match &w.plan.organization_id {
        Some(org) => Owner::Organization(org.clone()),
        None => Owner::Person(w.head.user_id.clone()),
    }
}
async fn me(w: &Work<'_>) -> Result<Me> {
    let me: Me = parse(
        &call(w.state, "getMe", None, None)?
            .send(w.state, w.person)
            .await?,
    )?;
    require(me.subject == w.head.user_id && me.person_present)?;
    Ok(me)
}
fn verify_workspace(w: &Work<'_>, v: &Value) -> Result<()> {
    require(
        v["state"] == "active"
            && v["key_prefix"] == w.plan.key_prefix
            && v["owner"] == json!(owner(w))
            && v["spend_unit"] == "credit"
            && marked(v, &w.run.steps[0]),
    )
}

async fn workspace(w: &Work<'_>, ws: &WorkspaceId) -> Result<(Value, MemberId)> {
    let v = send(w, call(w.state, "getWorkspace", Some(ws), None)?).await?;
    require(v["id"] == ws.as_str())?;
    verify_workspace(w, &v)?;
    if !v["stopped"].is_null() {
        return Err(Error::Reason(StatusCode::CONFLICT, "workspace_stopped"));
    }
    let identity = me(w).await?;
    let member = identity
        .memberships
        .into_iter()
        .find(|m| m.workspace_id == *ws && matches!(m.role, Some(Role::Owner | Role::Admin)))
        .ok_or(if identity.partial {
            Error::Unavailable
        } else {
            Error::Refused
        })?;
    Ok((v, member.member_id))
}

async fn create(w: &Work<'_>, ticket: &Ticket, s: &Step) -> Result<String> {
    let external = external_id(s);
    if s.attempted_at.is_some()
        && let Some(ref key) = external
        && contract::available(w.state).await
    {
        let list: guild_client::contract::org::MyWorkspaces = parse(
            &call(w.state, "getMyWorkspaces", None, None)?
                .send(w.state, w.person)
                .await?,
        )?;
        require(list.subject == w.head.user_id)?;
        let mut matches = list
            .workspaces
            .into_iter()
            .filter(|p| p.owner == owner(w) && p.external_id.as_ref() == Some(key));
        if let Some(place) = matches.next() {
            require(
                matches.next().is_none()
                    && place.entered
                    && matches!(place.role, Role::Owner | Role::Admin),
            )?;
            let (found, _) = workspace(w, &place.id).await?;
            require(found["external_id"] == *key)?;
            return Ok(place.id.to_string());
        }
        if list.partial {
            return Err(Error::Unavailable);
        }
    } else if s.attempted_at.is_some() {
        // Never infer identity from a name, prefix or similarly named resource.
        let mut found = None;
        let identity = me(w).await?;
        if identity.partial {
            return Err(Error::Unavailable);
        }
        for m in identity.memberships {
            let v = send(
                w,
                call(w.state, "getWorkspace", Some(&m.workspace_id), None)?,
            )
            .await?;
            if marked(&v, s) {
                verify_workspace(w, &v)?;
                require(
                    found.is_none()
                        && v["id"] == m.workspace_id.as_str()
                        && matches!(m.role, Some(Role::Owner | Role::Admin)),
                )?;
                found = Some(m.workspace_id.to_string());
            }
        }
        if let Some(id) = found {
            return Ok(id);
        }
    }
    may_write(s)?;
    if s.send_external_id && !contract::available(w.state).await {
        return Err(Error::Unavailable);
    }
    let mut input = CreateWorkspace {
        questions_to_people: None,
        external_id: external,
        owner: owner(w),
        name: w.plan.name.clone(),
        key_prefix: w.plan.key_prefix.clone(),
        organization_access: w
            .plan
            .organization_id
            .as_ref()
            .map(|_| OrganizationAccess::Members),
        spend_unit: Some("credit".into()),
        limits: Default::default(),
        extensions: Default::default(),
    };
    input.limits.period_seconds = Some(86_400);
    input.limits.ceilings.max_runs_per_period = Some(id(&w.payload["daily_starts"])?);
    input.limits.ceilings.max_depth = Some(crate::services::guild::MAX_DEPTH);
    input.extensions = id(&json!({(MARKER):s.key}))?;
    let mut req = call(w.state, "createWorkspace", None, None)?;
    req.request = req.request.json(&input);
    let v = keyed(w, ticket, s, req).await?;
    verify_workspace(w, &v)?;
    limits(w, &v)?;
    Ok(id::<WorkspaceId>(&v["id"])?.to_string())
}

pub(super) fn private(v: &Value, owner: &str) -> bool {
    v["name"] == RUNTIME_NAME
        && v["principal"] == owner
        && v["owner_subject"] == owner
        && v["visibility"] == "private"
        && v["state"] == "active"
        && v["delivery"]["type"] == "stream"
}
async fn runtime(w: &Work<'_>, ticket: &Ticket, s: &Step) -> Result<String> {
    for r in pages(w, "listRuntimes", None).await? {
        if private(&r, &w.head.user_id) {
            return Ok(id::<RuntimeId>(&r["id"])?.to_string());
        }
    }
    may_write(s)?;
    let req = create_private(w.state, &w.head.user_id)?;
    let v = keyed(w, ticket, s, req).await?;
    let row = v.get("runtime").unwrap_or(&v);
    require(private(row, &w.head.user_id))?;
    Ok(id::<RuntimeId>(&row["id"])?.to_string())
}

pub(super) fn create_private(state: &AppState, owner: &str) -> Result<Call> {
    let mut req = call(state, "createRuntime", None, None)?;
    req.request = req.request.json(&CreateRuntime {
        external_id: None,
        name: RUNTIME_NAME.into(),
        principal: Some(owner.to_string()),
        visibility: Some(RuntimeVisibility::Private),
        delivery: Delivery::Stream,
    });
    Ok(req)
}

async fn checked_runtime(w: &Work<'_>) -> Result<RuntimeId> {
    let runtime: RuntimeId = id(&json!(result(w.run, "runtime", None)))?;
    let v = send(
        w,
        call(
            w.state,
            "getRuntime",
            None,
            Some(Resource::Runtime(&runtime)),
        )?,
    )
    .await?;
    require(v["id"] == runtime.as_str() && private(&v, &w.head.user_id))?;
    Ok(runtime)
}

pub(super) struct PersonalAgent {
    pub name: String,
    pub description: String,
    pub access: AgentAccess,
}

pub(super) fn register(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    runtime: &RuntimeId,
    external: &Uuid,
    agent: PersonalAgent,
) -> Result<Call> {
    let PersonalAgent {
        name,
        description,
        access,
    } = agent;
    let mut req = call(
        state,
        "putAgent",
        Some(ws),
        Some(Resource::Registration(runtime, external)),
    )?;
    req.request = req
        .request
        .header("Acting-As", runtime.as_str())
        .json(&PutAgent {
            takes_work: None,
            scopes: None,
            name,
            description,
            model: None,
            owner: NewAgentOwner::Person(person.user.to_string()),
            access: Some(access),
            state: Some(AgentState::Active),
            max_concurrent_runs: Some(1),
            supports: vec![],
            capabilities: vec![],
            skills: vec![],
            resources: vec![],
            extensions: Default::default(),
        });
    Ok(req)
}

// Connected-agent setup is intentionally independent of key issuance.
// Verify the private stream principal and, only for keyed programs,
// the reviewed personal key metadata at registration and binding.
async fn connected(
    w: &Work<'_>,
    ticket: &Ticket,
    ws: &WorkspaceId,
    member: &MemberId,
    s: &Step,
) -> Result<String> {
    let i = s.index.ok_or(Error::Changed)? as usize;
    let spec = &w.plan.agents[i];
    let key_id = spec.id.as_deref();
    let runtime = checked_runtime(w).await?;
    let external = w
        .run
        .steps
        .iter()
        .find(|other| other.kind == "register" && other.index == s.index)
        .ok_or(Error::Changed)?;
    let external = Uuid::parse_str(&external.key).map_err(|_| Error::Changed)?;
    let agents = pages(w, "listAgents", Some(ws)).await?;
    let known = agents
        .iter()
        .find(|v| v["runtime_id"] == runtime.as_str() && v["external_id"] == external.to_string());
    let name = match (key_id, &spec.name) {
        (Some(id), None) => {
            let key = personal_key(&w.state.db, &w.head.user_id, id).await?;
            let pinned = &w.payload["resolved"]["revisions"][i]["key_name"];
            require(pinned.is_null() || *pinned == key.name)?;
            connected_name(&spec.reference, &key.name, pinned.is_string()).to_owned()
        }
        (None, Some(name)) if s.kind == "register" => name.clone(),
        _ => return Err(Error::Changed),
    };
    require(name == w.payload["resolved"]["agents"][i]["name"])?;
    let access = w.plan.agents[i].access.unwrap_or_default();
    if access != crate::models::guild_share::Assignment::Owner {
        require(
            access == crate::models::guild_share::Assignment::Workspace
                && crate::services::guild::registration::assignment_ready(&w.state.db).await?,
        )?;
    }
    let check = |v: &Value| -> Result<AgentId> {
        require(
            v["owner"] == json!(AgentOwner::Member(member.clone()))
                && v["runtime_id"] == runtime.as_str()
                && v["external_id"] == external.to_string()
                && v["state"] == "active"
                && v["access"] == json!(access)
                && v["enabled"] == true
                && v["name"] == name
                && (key_id.is_some() || v["key_ids"].is_null() || v["key_ids"] == json!([])),
        )?;
        id(&v["id"])
    };
    if s.kind == "register" {
        if let Some(v) = known {
            return Ok(check(v)?.to_string());
        }
        may_write(s)?;
        require(guild_client::contract::common::name_problem(&name).is_none())?;
        let req = register(
            w.state,
            w.person,
            ws,
            &runtime,
            &external,
            PersonalAgent {
                name: name.clone(),
                description: w.plan.agents[i].job.clone(),
                access: crate::services::guild::assignment::remote(access),
            },
        )?;
        return Ok(check(&write(w, ticket, req).await?)?.to_string());
    }
    let key_id = key_id.ok_or(Error::Changed)?;
    let key = Uuid::parse_str(key_id).map_err(|_| Error::Changed)?;
    let v = known.ok_or(Error::Changed)?;
    let agent = check(v)?;
    require(Some(agent.as_str()) == result(w.run, "register", s.index))?;
    let bound = |v: &Value| {
        v["key_ids"]
            .as_array()
            .is_some_and(|ids| ids.len() == 1 && ids[0] == key_id)
    };
    if !bound(v) {
        require(v["key_ids"].is_null() || v["key_ids"] == json!([]))?;
        may_write(s)?;
        let req = call(
            w.state,
            "putAgentKey",
            Some(ws),
            Some(Resource::Key(&agent, &key)),
        )?;
        let v = write(w, ticket, req).await?;
        require(check(&v)? == agent && bound(&v))?;
    }
    Ok(agent.to_string())
}

fn agent(w: &Work<'_>, reference: &str) -> Result<AgentId> {
    let i = w
        .plan
        .agents
        .iter()
        .position(|a| a.reference == reference)
        .ok_or(Error::Changed)?;
    id(&json!(remote(w.run, i)))
}

fn department_input(w: &Work<'_>, s: &Step) -> Result<CreateDepartment> {
    let d = &w.plan.departments[s.index.ok_or(Error::Changed)? as usize];
    let fields = DepartmentFields {
        name: Some(d.name.clone()),
        leader: Some(agent(w, &d.lead)?),
        members: Some(
            d.agents
                .iter()
                .filter(|r| !w.plan.vacant(r))
                .map(|r| agent(w, r))
                .collect::<Result<_>>()?,
        ),
        routing: Some(Routing::Leader),
        description: Some(d.description.clone()),
        instructions: Some(d.instructions.clone()),
    };
    let mut input = fields.create()?;
    input.external_id = external_id(s);
    input.extensions = id(&json!({(MARKER):s.key}))?;
    Ok(input)
}

fn department_id(v: &Value, input: &CreateDepartment, s: &Step) -> Result<DepartmentId> {
    let mut members = vec![json!(input.leader)];
    members.extend(input.members.iter().map(|m| json!(m)));
    let actual = v["members"].as_array().ok_or(Error::Changed)?;
    require(
        marked(v, s)
            && v["state"] == "active"
            && v["leader"] == json!(input.leader)
            && v["name"] == input.name
            && v["description"].as_str().unwrap_or_default() == input.description
            && v["instructions"].as_str().unwrap_or_default() == input.instructions
            && v["routing"] == json!(input.routing)
            && actual.len() == members.len()
            && members.iter().all(|m| actual.contains(m)),
    )?;
    id(&v["id"])
}

fn unique<'a>(rows: &'a [Value], s: &Step) -> Result<Option<&'a Value>> {
    let mut matches = rows.iter().filter(|v| marked(v, s));
    let first = matches.next();
    require(matches.next().is_none())?;
    Ok(first)
}

async fn department(w: &Work<'_>, ticket: &Ticket, ws: &WorkspaceId, s: &Step) -> Result<String> {
    let input = department_input(w, s)?;
    if s.attempted_at.is_some() {
        let filter = if s.send_external_id && contract::available(w.state).await {
            input.external_id.as_deref()
        } else {
            None
        };
        let rows = collect(w.state, w.person, "listDepartments", Some(ws), None, filter).await?;
        if let Some(key) = filter
            && !rows.is_empty()
        {
            require(rows.len() == 1 && rows[0]["external_id"] == key && marked(&rows[0], s))?;
        }
        if let Some(row) = unique(&rows, s)? {
            return Ok(department_id(row, &input, s)?.to_string());
        }
    }
    may_write(s)?;
    if s.send_external_id && !contract::available(w.state).await {
        return Err(Error::Unavailable);
    }
    let mut req = call(w.state, "createDepartment", Some(ws), None)?;
    req.request = req.request.json(&input);
    let v = keyed(w, ticket, s, req).await?;
    Ok(department_id(&v, &input, s)?.to_string())
}

fn limits(w: &Work<'_>, place: &Value) -> Result<()> {
    require(
        place["limits"]["period_seconds"] == 86400
            && place["limits"]["max_runs_per_period"] == w.payload["daily_starts"],
    )
}

pub(super) fn cma_registration<'a>(
    rows: &'a [Value],
    member: &MemberId,
    share: &str,
) -> Result<&'a Value> {
    let owner = json!(AgentOwner::Member(member.clone()));
    let mut matches = rows
        .iter()
        .filter(|row| row["owner"] == owner && row["external_id"] == share);
    let waiting = Error::Reason(StatusCode::CONFLICT, "cma_waiting");
    let Some(row) = matches.next() else {
        return Err(waiting);
    };
    if matches.next().is_some() {
        return Err(waiting);
    }
    if row["state"] == "paused" {
        return Err(Error::Reason(StatusCode::CONFLICT, "cma_paused"));
    }
    require(row["state"] == "active" && row["enabled"] == true && row["access"] == "owner")?;
    Ok(row)
}

// Never treat an old receipt as authority to route work to a changed
// agent. Check remote identity, membership and the reviewed assignment choice too.
async fn workers(
    w: &Work<'_>,
    ws: &WorkspaceId,
    member: &MemberId,
    required: &[usize],
    check_start: bool,
) -> Result<()> {
    let rows = person_pages_for(
        w.state,
        w.person,
        "listAgents",
        Some(ws),
        check_start.then_some(StartFor::New),
    )
    .await?;
    for &i in required {
        let index = Some(i as i32);
        let agent = remote(w.run, i).ok_or(Error::Changed)?;
        let row = rows
            .iter()
            .find(|v| v["id"] == agent)
            .ok_or(Error::Changed)?;
        let workspace_agent = result(w.run, "workspace_agent", index).is_some();
        if workspace_agent {
            require(
                hire::agent_pin(row, agent)?
                    == w.payload["resolved"]["membership"]["workspace_agent"],
            )?;
        } else {
            require(
                row["state"] == "active"
                    && row["enabled"] == true
                    && (if w.payload["resolved"]["agents"][i]["organization"].is_object() {
                        row["access"] == w.payload["resolved"]["agents"][i]["access"]
                            && row["owner"] == json!(AgentOwner::Workspace)
                    } else {
                        row["access"] == json!(w.plan.agents[i].access.unwrap_or_default())
                            && row["owner"] == json!(AgentOwner::Member(member.clone()))
                    }),
            )?;
        }
        if check_start {
            let start: MayStart = id(&row["may_start"]).map_err(|_| Error::Conflict)?;
            if !crate::services::guild::assignment::allows_start(&start) {
                return Err(Error::Conflict);
            }
        }
        if workspace_agent {
            continue;
        }
        if let Some(share) = result(w.run, "cma_permission", index) {
            require(cma_registration(&rows, member, share)?["id"] == agent)?;
        } else if let Some(local) = result(w.run, "agent", index) {
            require(
                row["runtime_id"] == w.state.guild.as_ref().ok_or(Error::Changed)?.runtime_id
                    && row["external_id"] == local,
            )?;
        } else {
            let register = w
                .run
                .steps
                .iter()
                .find(|s| s.kind == "register" && s.index == index)
                .ok_or(Error::Changed)?;
            require(
                row["runtime_id"] == result(w.run, "runtime", None).ok_or(Error::Changed)?
                    && row["external_id"] == register.key
                    && match &w.plan.agents[i].id {
                        Some(id) => row["key_ids"] == json!([id]),
                        None => row["key_ids"].is_null() || row["key_ids"] == json!([]),
                    },
            )?;
        }
    }
    Ok(())
}

fn goal_id(v: &Value, w: &Work<'_>, s: &Step) -> Result<String> {
    require(marked(v, s) && v["goal"] == w.plan.goal)?;
    Ok(id::<WorkItemId>(&v["id"])?.to_string())
}

async fn goal(
    w: &Work<'_>,
    ticket: &Ticket,
    ws: &WorkspaceId,
    s: &Step,
    place: &Value,
) -> Result<String> {
    let target = agent(w, &w.plan.coordinator)?;
    require(place["coordinator"] == target.as_str() && w.run.start_goal)?;
    if s.attempted_at.is_some() {
        let rows = pages(w, "listWorkItems", Some(ws)).await?;
        if let Some(row) = unique(&rows, s)? {
            return goal_id(row, w, s);
        }
    }
    limits(w, place)?;
    if !w.plan.departments.is_empty() {
        let rows = pages(w, "listDepartments", Some(ws)).await?;
        for dept in w.run.steps.iter().filter(|s| s.kind == "department") {
            let row = unique(&rows, dept)?.ok_or(Error::Changed)?;
            let current = department_id(row, &department_input(w, dept)?, dept)?;
            require(Some(current.as_str()) == dept.result.as_deref())?;
        }
    }
    may_write(s)?;
    let body: CreateWorkItem = id(
        &json!({"title":w.plan.goal.chars().take(200).collect::<String>(),
        "goal":w.plan.goal,"assignee":Assignee::Agent(target),"start":true,
        "extensions":{(MARKER):s.key}}),
    )?;
    let mut req = call(w.state, "createWorkItem", Some(ws), None)?;
    req.request = req.request.json(&body);
    let v = keyed(w, ticket, s, req).await?;
    goal_id(&v, w, s)
}

pub(in crate::services::assistant_workspaces) async fn execute(
    w: &Work<'_>,
    ticket: &Ticket,
    s: &Step,
) -> Result<String> {
    if s.kind == "workspace" {
        if let Some(id) = &w.plan.workspace_id {
            let ws = WorkspaceId::try_from(id.clone()).map_err(|_| Error::Changed)?;
            hire::workspace(w, &ws).await?;
            return Ok(id.clone());
        }
        return Box::pin(create(w, ticket, s)).await;
    }
    let ws: WorkspaceId = id(&json!(result(w.run, "workspace", None)))?;
    if s.kind == "hire_ready" {
        return hire::verify(w, &ws, s).await;
    }
    let (place, member) = if w.plan.workspace_id.is_some() {
        hire::workspace(w, &ws).await?
    } else {
        workspace(w, &ws).await?
    };
    if matches!(
        s.kind.as_str(),
        "department" | "goal" | "department_membership"
    ) {
        let required = super::super::setup::apply::dependencies(w.plan, s);
        Box::pin(workers(w, &ws, &member, &required, false)).await?;
    }
    match s.kind.as_str() {
        "workspace_agent" => Ok(id::<AgentId>(&place["workspace_agent"]["id"])?.to_string()),
        "department_membership" => hire::join(w, ticket, &ws, s).await,
        "connection" | "connect_runtime" => {
            let private = if s.kind == "connect_runtime" {
                Some(checked_runtime(w).await?)
            } else {
                None
            };
            Box::pin(connection::connect_inner(
                w.state,
                w.person,
                &ws,
                private
                    .as_ref()
                    .map_or(connection::Target::Nyxid, connection::Target::Private),
                Some(ticket),
                within_window(s),
            ))
            .await?;
            Ok(ws.to_string())
        }
        "cma_registration" => {
            let share = result(w.run, "cma_permission", s.index).ok_or(Error::Changed)?;
            let rows = pages(w, "listAgents", Some(&ws)).await?;
            let row = cma_registration(&rows, &member, share)?;
            Ok(id::<AgentId>(&row["id"])?.to_string())
        }
        "runtime" => Box::pin(runtime(w, ticket, s)).await,
        "register" | "bind" => Box::pin(connected(w, ticket, &ws, &member, s)).await,
        "department" => Box::pin(department(w, ticket, &ws, s)).await,
        "coordinator" => {
            let target = agent(w, &w.plan.coordinator)?;
            let appointed = place["coordinator"] == target.as_str();
            if !appointed || w.plan.workspace_agent().is_none() {
                let required = super::super::setup::apply::dependencies(w.plan, s);
                Box::pin(workers(
                    w,
                    &ws,
                    &member,
                    &required,
                    !appointed && w.plan.appoints(),
                ))
                .await?;
            }
            if appointed {
                crate::services::guild::coordinator_changed(w.state, ws.as_str()).await;
                return Ok(target.to_string());
            }
            // Existing-workspace hires have pinned this exact incumbent and
            // revision in hire::workspace. New workspaces still require a vacancy.
            require(w.plan.appoints() || place["coordinator"].is_null())?;
            may_write(s)?;
            let revision: Revision = id(&place["revision"])?;
            ticket.revision(w.state, s, revision.0 as i64).await?;
            let mut req =
                call(w.state, "updateWorkspace", Some(&ws), None)?.at_revision(revision)?;
            req.request = req.request.json(&UpdateWorkspace {
                coordinator: Some(Some(target.clone())),
                coordinator_reads_all: true,
                ..Default::default()
            });
            let updated = keyed(w, ticket, s, req).await?;
            require(updated["id"] == ws.as_str() && updated["coordinator"] == target.as_str())?;
            Ok(target.to_string())
        }
        "limits" => {
            if w.run.start_goal {
                limits(w, &place)?;
            }
            Ok(ws.to_string())
        }
        "goal" => Box::pin(goal(w, ticket, &ws, s, &place)).await,
        _ => Err(Error::Invalid),
    }
}

pub(in crate::services::assistant_workspaces) async fn existing(w: &Work<'_>) -> Result<()> {
    let ws: WorkspaceId = id(&json!(result(w.run, "workspace", None)))?;
    if w.plan.workspace_id.is_some() {
        hire::workspace(w, &ws).await?;
    } else {
        workspace(w, &ws).await?;
    }
    Ok(())
}

#[cfg(test)]
mod cma_tests {
    use super::*;

    #[test]
    fn setup_requires_one_enabled_owner_only_registration_for_the_signed_share() {
        let member = id::<MemberId>(&json!("mem_00000000000000000000000000")).unwrap();
        let row = json!({"external_id":"share","owner":{"type":"member","id":member},"state":"active","enabled":true,"access":"owner"});
        let waiting = Error::Reason(StatusCode::CONFLICT, "cma_waiting");
        assert_eq!(cma_registration(&[], &member, "share"), Err(waiting));
        assert!(cma_registration(std::slice::from_ref(&row), &member, "another").is_err());
        assert!(cma_registration(&[row.clone(), row.clone()], &member, "share").is_err());
        for (field, value) in [
            ("access", json!("workspace")),
            ("enabled", json!(false)),
            ("owner", json!({"type":"workspace"})),
        ] {
            let mut changed = row.clone();
            changed[field] = value;
            assert!(cma_registration(&[changed], &member, "share").is_err());
        }
        let mut paused = row.clone();
        paused["state"] = json!("paused");
        assert_eq!(
            cma_registration(&[paused], &member, "share"),
            Err(Error::Reason(StatusCode::CONFLICT, "cma_paused"))
        );
        assert_eq!(
            cma_registration(std::slice::from_ref(&row), &member, "share").unwrap(),
            &row
        );
    }
}

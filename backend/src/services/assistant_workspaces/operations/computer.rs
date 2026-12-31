//! A computer uses its owner's sign-in and the existing external registration.
//! Neither the browser nor a chat supplies a runtime, principal or external ID.
use super::super::setup::{self, Actor as SetupActor};
use super::*;
use provision::{PersonalAgent, person_pages};

pub(super) mod keys;

const HECA: &str = "heca Guild agent ";

fn heca_label(name: &str) -> Option<String> {
    name.strip_prefix(HECA)
        .map(|suffix| format!("Heca {suffix}"))
}

async fn heca_key(state: &AppState, person: Person, id: Uuid) -> Result<String> {
    let key = setup::inventory::personal_key(&state.db, &person.user.to_string(), &id.to_string())
        .await?;
    heca_label(&key.name).ok_or(Error::Refused)
}

fn issuer<'a>(state: &'a AppState, _client: &str) -> &'a str {
    &state.config.jwt_issuer
}

async fn runtimes(state: &AppState, person: Person) -> Result<Vec<RuntimeId>> {
    let owner = person.user.to_string();
    person_pages(state, person, "listRuntimes", None)
        .await?
        .into_iter()
        .filter(|r| provision::private(r, &owner))
        .map(|r| serde_json::from_value(r["id"].clone()).map_err(|_| Error::Unavailable))
        .collect()
}

pub(super) async fn available(
    state: &AppState,
    person: Person,
) -> Result<(Vec<RuntimeId>, Vec<RuntimeId>)> {
    SetupActor::Human(person).check(state, false).await?;
    let owner = person.user.to_string();
    let mut computers = vec![];
    let mut private = vec![];
    for runtime in person_pages(state, person, "listRuntimes", None).await? {
        if keys::private(&runtime, &owner) {
            let id: RuntimeId =
                serde_json::from_value(runtime["id"].clone()).map_err(|_| Error::Unavailable)?;
            if provision::private(&runtime, &owner) {
                computers.push(id.clone());
            }
            private.push(id);
        }
    }
    Ok((computers, private))
}

// Private runtimes of other members are absent from listRuntimes. A member
// can read a runtime on this connection. Project only its kind, never the
// principal or any runner settings. This is not authority to configure it.
pub(super) async fn connections(state: &AppState, person: Person, bytes: &[u8]) -> Result<Value> {
    use futures::{StreamExt, stream};
    let page = checked_page::<Connection>(bytes)?;
    let mut out = value(&page)?;
    if setup::runner_client(state).is_err() {
        return Ok(out);
    }
    let local = state.guild.as_ref().map(|c| c.runtime_id.as_str());
    let rows = page
        .items
        .into_iter()
        .enumerate()
        .filter(|(_, c)| Some(c.runtime_id.as_str()) != local);
    let inspect = stream::iter(rows)
        .map(|(i, c)| async move {
            let id = &c.runtime_id;
            let req = call(state, "getRuntime", None, Some(Resource::Runtime(id))).ok()?;
            let runtime: Value = parse(&req.send(state, person).await.ok()?).ok()?;
            let owner = runtime["owner_subject"].as_str()?;
            (runtime["id"] == id.as_str()
                && !owner.is_empty()
                && provision::private(&runtime, owner))
            .then_some(i)
        })
        .buffer_unordered(4);
    tokio::pin!(inspect);
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Some(index) = inspect.next().await {
            if let Some(i) = index {
                out["items"][i]["computer"] = json!(true);
            }
        }
    })
    .await;
    person.revalidate(state).await?;
    Ok(out)
}

async fn context(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
) -> Result<(Membership, Workspace)> {
    let me = leave::membership(state, person, ws)
        .await?
        .ok_or(Error::Refused)?;
    if !matches!(me.role, Some(Role::Member | Role::Admin | Role::Owner)) {
        return Err(Error::Refused);
    }
    let place: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
            .send(state, person)
            .await?,
    )?;
    if place.id != *ws
        || place.state != Lifecycle::Active
        || place.spend_unit.as_deref() != Some("credit")
    {
        return Err(Error::Changed);
    }
    if place.stopped.is_some() {
        return Err(Error::Reason(StatusCode::CONFLICT, "workspace_stopped"));
    }
    Ok((me, place))
}

#[derive(Deserialize)]
struct Registration {
    external_id: String,
    #[serde(default)]
    key_ids: Vec<String>,
    #[serde(flatten)]
    agent: Agent,
}

impl Registration {
    fn owned(&self, member: &MemberId) -> bool {
        let a = &self.agent;
        a.owner == AgentOwner::Member(member.clone())
            && a.state == AgentState::Active
            && matches!(
                a.access,
                AgentAccess::Owner | AgentAccess::Workspace | AgentAccess::Department
            )
            && !self.external_id.is_empty()
            && !matches!(self.external_id.as_str(), "." | "..")
            && !self
                .external_id
                .contains(|c: char| c.is_control() || matches!(c, '/' | '\\'))
    }

    fn settings(&self, ws: &WorkspaceId, header: &str) -> Result<Value> {
        let agent = &self.agent;
        let file = |program: &str, access: &str| {
            // Runner registration replaces the description and assignment
            // audience. Omitting offered_by resets it to owner on startup.
            let section = toml::to_string(&json!({
                "agents":[{"id":self.external_id,"name":agent.name,"description":agent.description,
                    "offered_by":agent.access,"workspace":ws,"program":program,"access":access,
                    "repository":"/path/to/your/repository"}]
            }))
            .map_err(|_| Error::Unavailable)?;
            Ok::<_, Error>(format!("{header}{section}"))
        };
        Ok(
            json!({"id":agent.id,"name":agent.name,"last_seen_at":agent.last_seen_at,
            "claude":{"read":file("claude","read")?,"edit":file("claude","edit")?},
            "codex":{"read":file("codex","read")?,"edit":file("codex","edit")?}}),
        )
    }
}

fn header(state: &AppState, runtime: &RuntimeId) -> Result<String> {
    let client = setup::runner_client(state)?;
    let config = state.guild.as_ref().ok_or(Error::Refused)?;
    toml::to_string(&json!({
        "url":config.url.as_str(),"folder":"state","runtime":runtime,
        "nyxid":{"issuer":issuer(state,client),"client":client}
    }))
    .map_err(|_| Error::Unavailable)
}

async fn together(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    proposal: &str,
) -> Result<Value> {
    let (runtime, ids) = setup::computer::completed(state, person, ws, proposal).await?;
    let runtime = RuntimeId::try_from(runtime).map_err(|_| Error::Changed)?;
    let (me, _) = context(state, person, ws).await?;
    verify_runtime(state, person, &runtime).await?;
    let rows = person_pages(state, person, "listAgents", Some(ws)).await?;
    let mut agents = vec![];
    for (id, external, preferences) in ids {
        let current = rows.iter().find(|v| v["id"] == id).ok_or(Error::Changed)?;
        let r: Registration =
            serde_json::from_value(current.clone()).map_err(|_| Error::Changed)?;
        if !r.owned(&me.member_id)
            || r.agent.runtime_id != runtime
            || r.external_id != external
            || !r.key_ids.is_empty()
        {
            return Err(Error::Changed);
        }
        let mut settings = r.settings(ws, "")?;
        if !preferences.is_null() {
            settings["plan"] = preferences;
        }
        agents.push(settings);
    }
    SetupActor::Human(person).check(state, true).await?;
    Ok(json!({"header":header(state,&runtime)?,"agents":agents}))
}

async fn verify_runtime(state: &AppState, person: Person, id: &RuntimeId) -> Result<()> {
    let runtime: Value = parse(
        &call(state, "getRuntime", None, Some(Resource::Runtime(id)))?
            .send(state, person)
            .await?,
    )?;
    if runtime["id"] != id.as_str() || !provision::private(&runtime, &person.user.to_string()) {
        return Err(Error::Refused);
    }
    Ok(())
}

pub(super) async fn read(state: &AppState, person: Person, query: Read) -> Result<Value> {
    let Read {
        contract: None,
        number: None,
        q: None,
        status: None,
        from_comment_id: None,
        view,
        ask: None,
        workspace,
        agent,
        proposal,
        may_start_for: None,
        cursor: None,
        item: None,
        root: None,
        department: None,
        by: None,
        from: None,
        to: None,
        all: None,
        limit: None,
        kind: None,
    } = query
    else {
        return Err(Error::Invalid);
    };
    if matches!(view, View::AgentKeys) {
        if proposal.is_some() {
            return Err(Error::Invalid);
        }
        return Box::pin(keys::read(
            state,
            person,
            workspace.ok_or(Error::Invalid)?,
            agent.ok_or(Error::Invalid)?,
        ))
        .await;
    }
    setup::runner_client(state)?;
    let actor = SetupActor::Human(person);
    actor.check(state, false).await?;
    let response = match (workspace, agent, proposal) {
        (Some(ws), None, Some(proposal)) => {
            Box::pin(together(state, person, &ws, &proposal)).await?
        }
        (Some(ws), Some(id), None) => {
            let (me, _) = context(state, person, &ws).await?;
            let mut request = call(state, "getAgent", Some(&ws), Some(Resource::Agent(&id)))?;
            // As on the agent list, the availability projection includes last_seen_at.
            request.request = request.request.query(&[("may_start_for", StartFor::New)]);
            let row: Registration = parse(&request.send(state, person).await?)?;
            if row.agent.id != id || !row.owned(&me.member_id) {
                return Err(Error::Refused);
            }
            verify_runtime(state, person, &row.agent.runtime_id).await?;
            let keys = &row.key_ids;
            let mut heca = false;
            if !keys.is_empty() {
                let owned =
                    setup::inventory::connected(&state.db, &person.user.to_string()).await?;
                for key in keys {
                    let found = owned.get(key).ok_or(Error::Changed)?;
                    heca |= found.name.starts_with(HECA);
                }
            }
            if heca {
                json!({"id":row.agent.id,"heca":true})
            } else {
                row.settings(&ws, &header(state, &row.agent.runtime_id)?)?
            }
        }
        (Some(ws), None, None) => {
            context(state, person, &ws).await?;
            let keys: Vec<_> = setup::inventory::connected(&state.db, &person.user.to_string())
                .await?
                .into_values()
                .filter_map(|key| {
                    heca_label(&key.name).map(|name| json!({"id":key.id,"name":name}))
                })
                .collect();
            json!({"keys":keys})
        }
        (None, None, Some(id)) => {
            let (ws, intent) = setup::computer::load(state, person, &id).await?;
            let (me, place) = context(state, person, &ws).await?;
            let mut result =
                json!({"workspace":ws,"name":place.name,"conversation":intent.row.conversation_id});
            if intent.button {
                let ids = runtimes(state, person).await?;
                let mut agents = vec![];
                // The availability projection includes contact history even
                // for an agent whose runner has since gone offline.
                let rows = provision::person_pages_for(
                    state,
                    person,
                    "listAgents",
                    Some(&ws),
                    Some(StartFor::New),
                )
                .await?;
                for v in rows {
                    let Ok(r) = serde_json::from_value::<Registration>(v) else {
                        continue;
                    };
                    if r.owned(&me.member_id) && ids.contains(&r.agent.runtime_id) {
                        agents.push(json!({"id":r.agent.id,"name":r.agent.name,
                            "never_connected":r.agent.last_seen_at.is_none()}));
                    }
                }
                result["agents"] = json!(agents);
                result["turn_id"] = json!(intent.row.turn_id);
                result["owner_requested_settings"] =
                    json!(intent.payload["args"]["owner_requested_settings"] == true);
            } else if intent.payload["args"]["heca"] == true {
                result["heca"] = json!(true);
            } else {
                result["add"] = intent.payload["args"]["name"].clone();
            }
            result
        }
        _ => return Err(Error::Invalid),
    };
    actor.check(state, false).await?;
    Ok(response)
}

fn admin_required() -> Error {
    Error::Reason(StatusCode::FORBIDDEN, "connection_admin")
}

pub(super) async fn add(
    state: &AppState,
    person: Person,
    workspace: Option<WorkspaceId>,
    key: Uuid,
    name: Option<String>,
    heca: Option<Uuid>,
    proposal: Option<String>,
) -> Result<Value> {
    setup::runner_client(state)?;
    let actor = SetupActor::Human(person);
    actor.check(state, true).await?;
    let (ws, name, intent) = match (workspace, name, proposal) {
        (Some(ws), Some(name), None) if heca.is_none() => (ws, name, None),
        (Some(ws), None, None) => (
            ws,
            heca_key(state, person, heca.ok_or(Error::Invalid)?).await?,
            None,
        ),
        (None, None, Some(id)) => {
            let (ws, intent) = setup::computer::load(state, person, &id).await?;
            if intent.button {
                return Err(Error::Refused);
            }
            if (intent.payload["args"]["heca"] == true) != heca.is_some() {
                return Err(Error::Invalid);
            }
            let name = if let Some(id) = heca {
                heca_key(state, person, id).await?
            } else {
                intent.payload["args"]["name"]
                    .as_str()
                    .ok_or(Error::Invalid)?
                    .to_owned()
            };
            (ws, name, Some(intent))
        }
        _ => return Err(Error::Invalid),
    };
    let name = name_text(name.trim().to_owned(), 100)?;
    let (me, _) = context(state, person, &ws).await?;
    let admin = matches!(me.role, Some(Role::Admin | Role::Owner));
    let ids = runtimes(state, person).await?;
    if ids.is_empty() && !admin {
        return Err(admin_required());
    }
    if let Some(intent) = intent {
        intent.consume(state, person).await?;
    }
    let owner = person.user.to_string();
    let runtime = if let Some(id) = ids.into_iter().next() {
        id
    } else {
        actor.check(state, true).await?;
        let mut request = provision::create_private(state, &owner)?;
        request.request = request.request.header("Idempotency-Key", key.to_string());
        let v: Value = parse(&request.send(state, person).await?)?;
        let row = v.get("runtime").unwrap_or(&v);
        if !provision::private(row, &owner) {
            return Err(Error::Changed);
        }
        serde_json::from_value(row["id"].clone()).map_err(|_| Error::Unavailable)?
    };
    verify_runtime(state, person, &runtime).await?;
    actor.check(state, true).await?;
    Box::pin(connection::connect_inner(
        state,
        person,
        &ws,
        connection::Target::Private(&runtime),
        None,
        admin,
    ))
    .await?;

    // The browser key identifies this addition, never a caller-chosen PUT target.
    let target = match heca {
        Some(id) => format!("heca/{ws}/{id}"),
        None => format!("computer/{ws}/{key}"),
    };
    let external = Uuid::new_v5(&person.user, target.as_bytes());
    let rows = person_pages(state, person, "listAgents", Some(&ws)).await?;
    // Heca can rename its agent immediately. The binding identifies it
    // even when it was originally registered by the setup worker.
    if let Some(id) = heca
        && let Some(v) = rows.iter().find(|v| {
            v["key_ids"]
                .as_array()
                .is_some_and(|keys| keys.contains(&json!(id)))
        })
    {
        let row: Registration = serde_json::from_value(v.clone()).map_err(|_| Error::Changed)?;
        if !row.owned(&me.member_id) || row.agent.runtime_id != runtime {
            return Err(Error::Changed);
        }
        return Ok(json!({"id":row.agent.id,"workspace":ws}));
    }
    let existing = rows
        .into_iter()
        .find(|r| r["runtime_id"] == runtime.as_str() && r["external_id"] == external.to_string());
    let row: Registration = if let Some(v) = existing {
        serde_json::from_value(v).map_err(|_| Error::Changed)?
    } else {
        actor.check(state, true).await?;
        let req = provision::register(
            state,
            person,
            &ws,
            &runtime,
            &external,
            PersonalAgent {
                name: name.clone(),
                description: String::new(),
                access: AgentAccess::Owner,
            },
        )?;
        parse(&req.send(state, person).await?)?
    };
    if !row.owned(&me.member_id)
        || row.agent.runtime_id != runtime
        || row.external_id != external.to_string()
        || !row.key_ids.is_empty()
        || row.agent.name != name
        || row.agent.access != AgentAccess::Owner
        || !row.agent.enabled
    {
        return Err(Error::Changed);
    }
    if let Some(id) = heca {
        actor.check(state, true).await?;
        if heca_key(state, person, id).await? != name {
            return Err(Error::Changed);
        }
        let req = call(
            state,
            "putAgentKey",
            Some(&ws),
            Some(Resource::Key(&row.agent.id, &id)),
        )?;
        let bound: Registration = parse(&req.send(state, person).await?)?;
        if bound.agent.id != row.agent.id
            || !bound.owned(&me.member_id)
            || bound.agent.runtime_id != runtime
            || bound.external_id != row.external_id
            || bound.key_ids != [id.to_string()]
        {
            return Err(Error::Changed);
        }
    }
    Ok(json!({"id":row.agent.id,"workspace":ws}))
}

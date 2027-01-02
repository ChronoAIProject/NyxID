//! The person authorizes CMA to take workspace work. No local share, work
//! submission, worker lease, spending record or background principal is created.
use super::*;
use crate::{
    mw::auth::AuthUser,
    services::{
        assistant_cma_gateway::{
            CmaAgent, CmaPage, validate_remote_id,
            workspace::{Grant, Links, REFUSED, Share, State},
        },
        feature_flag_service as flags,
    },
};
use chrono::{DateTime, SubsecRound, Utc};
use futures::{StreamExt, TryStreamExt, stream};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct List {
    workspace: WorkspaceId,
    cursor: Option<String>,
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Preset {
    Autonomous,
    Guarded,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Decision {
    Connect {
        workspace: WorkspaceId,
    },
    Link {
        workspace: WorkspaceId,
        agent: String,
        review: String,
        preset: Preset,
        expires_at: DateTime<Utc>,
    },
    Renew {
        workspace: WorkspaceId,
        agent: String,
        review: String,
        preset: Preset,
        expires_at: DateTime<Utc>,
    },
    Stop {
        workspace: WorkspaceId,
        agent: String,
        review: String,
    },
    Unlink {
        workspace: WorkspaceId,
        agent: String,
        review: String,
    },
}

struct Mappings {
    current: HashMap<String, Share>,
    replaced: HashSet<String>,
}

impl Mappings {
    fn take(mut self, agent: &str) -> Result<Option<Share>> {
        if self.replaced.contains(agent) {
            return Err(Error::Reason(StatusCode::CONFLICT, "cma_replaced"));
        }
        Ok(self.current.remove(agent))
    }
}

pub(in crate::services::assistant_workspaces) struct Context<'a> {
    state: &'a AppState,
    person: Person,
    workspace: &'a WorkspaceId,
    member: Membership,
    pub(in crate::services::assistant_workspaces) links: Links<'a>,
}

async fn enabled(state: &AppState, person: Person) -> Result<()> {
    if !flags::personal_flag_enabled(
        &state.db,
        &person.user.to_string(),
        flags::WORKSPACE_CMA_FLAG_KEY,
    )
    .await?
    {
        return Err(Error::Missing);
    }
    Ok(())
}

async fn membership(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    publishing: bool,
) -> Result<Membership> {
    let me: Me = parse(
        &call(state, "getMe", None, None)?
            .send(state, person)
            .await?,
    )?;
    if me.partial && publishing {
        return Err(Error::Reason(StatusCode::CONFLICT, "partial"));
    }
    if me.subject != person.user.to_string() || !me.person_present {
        return Err(Error::Refused);
    }
    me.memberships
        .into_iter()
        .find(|m| {
            m.workspace_id == *ws
                && (!publishing || matches!(m.role, Some(Role::Admin | Role::Member | Role::Owner)))
        })
        .ok_or(if me.partial {
            Error::Reason(StatusCode::CONFLICT, "partial")
        } else {
            Error::Refused
        })
}

enum Intent {
    List,
    Give,
    End,
}

impl<'a> Context<'a> {
    async fn open(
        state: &'a AppState,
        auth: &AuthUser,
        workspace: &'a WorkspaceId,
        intent: Intent,
    ) -> Result<Self> {
        let person = Person::authenticated(auth).map_err(|_| Error::Refused)?;
        person.admit(state).await?;
        person.check(state).await?;
        if !matches!(intent, Intent::End) {
            enabled(state, person).await?;
        }
        let links = Links::open(state, auth).await?;
        let member = membership(state, person, workspace, matches!(intent, Intent::Give)).await?;
        Ok(Self {
            state,
            person,
            workspace,
            member,
            links,
        })
    }

    pub(in crate::services::assistant_workspaces) async fn destination(
        state: &'a AppState,
        session: &super::super::setup::cma::create::Session,
        workspace: &'a WorkspaceId,
    ) -> Result<(Self, Value, bool)> {
        let (person, owner) = session.person();
        enabled(state, person).await?;
        let member = membership(state, person, workspace, true).await?;
        let links = Links::setup(state, session).await?;
        let ctx = Self {
            state,
            person,
            workspace,
            member,
            links,
        };
        let connects = ctx.connection(true).await?;
        let ws: Workspace = parse(
            &call(state, "getWorkspace", Some(workspace), None)?
                .send(state, person)
                .await?,
        )?;
        if ws.id != *workspace || ws.stopped.is_some() || ws.state != Lifecycle::Active {
            return Err(Error::Changed);
        }
        let facts = json!({"subject":owner,"workspace":workspace,"name":ws.name,"owner":ws.owner,
            "role":ctx.member.role,"member":ctx.member.member_id,"deployment":ctx.links.deployment,
            "runtime":state.workspaces.as_ref().and_then(|w| w.cma_runtime.as_ref())});
        Ok((ctx, facts, connects))
    }

    pub(in crate::services::assistant_workspaces) async fn connect_setup(
        &self,
        ticket: &super::super::setup::apply::Ticket,
    ) -> Result<()> {
        let runtime = self
            .state
            .workspaces
            .as_ref()
            .and_then(|w| w.cma_runtime.as_ref())
            .ok_or(Error::Changed)?;
        connection::connect_inner(
            self.state,
            self.person,
            self.workspace,
            connection::Target::Cma(runtime),
            Some(ticket),
            true,
        )
        .await?;
        Ok(())
    }

    pub(in crate::services::assistant_workspaces) async fn current(
        &self,
        id: &str,
    ) -> Result<(Option<Share>, Option<Grant>, String)> {
        let share = self.shares().await?.take(id)?;
        let grant = match &share {
            Some(s) => self.links.latest(s).await?,
            None => None,
        };
        let digest = self.review(id, share.as_ref(), grant.as_ref());
        Ok((share, grant, digest))
    }

    pub(in crate::services::assistant_workspaces) async fn registration(
        &self,
        share: &str,
    ) -> Result<String> {
        let rows = provision::person_pages_for(
            self.state,
            self.person,
            "listAgents",
            Some(self.workspace),
            Some(StartFor::New),
        )
        .await?;
        let row = provision::cma_registration(&rows, &self.member.member_id, share)?;
        let runtime = self
            .state
            .workspaces
            .as_ref()
            .and_then(|w| w.cma_runtime.as_ref())
            .ok_or(Error::Changed)?;
        if row["runtime_id"] != runtime.as_str()
            || !crate::services::guild::assignment::allows_start(
                &serde_json::from_value(row["may_start"].clone())
                    .map_err(|_| Error::Unavailable)?,
            )
        {
            return Err(Error::Changed);
        }
        Ok(serde_json::from_value::<AgentId>(row["id"].clone())
            .map_err(|_| Error::Changed)?
            .to_string())
    }

    // A true result means confirmation would connect CMA. Preview never writes.
    async fn connection(&self, preview: bool) -> Result<bool> {
        let runtime = self
            .state
            .workspaces
            .as_ref()
            .and_then(|config| config.cma_runtime.as_ref())
            .ok_or(Error::Reason(
                StatusCode::SERVICE_UNAVAILABLE,
                "cma_not_available",
            ))?;
        let role = if preview {
            self.member.role
        } else {
            enabled(self.state, self.person).await?;
            let current = membership(self.state, self.person, self.workspace, true).await?;
            if current.member_id != self.member.member_id {
                return Err(Error::Changed);
            }
            current.role
        };
        let admin = matches!(role, Some(Role::Owner | Role::Admin));
        match Box::pin(connection::connect_inner(
            self.state,
            self.person,
            self.workspace,
            connection::Target::Cma(runtime),
            None,
            admin && !preview,
        ))
        .await
        {
            Ok(_) => Ok(false),
            Err(Error::Reason(_, "connection_admin")) if preview && admin => Ok(true),
            Err(
                e @ Error::Reason(
                    _,
                    "connection_admin" | "connection_disabled" | "workspace_stopped",
                ),
            ) => Err(e),
            Err(_) => Err(Error::Reason(
                StatusCode::SERVICE_UNAVAILABLE,
                "connection_failed",
            )),
        }
    }

    // Only display the receiver's own answer for the exact owner and external
    // share. Missing or ambiguous registration never means ready.
    async fn registrations(&self) -> Result<HashMap<String, Value>> {
        #[derive(Deserialize)]
        struct Registration {
            external_id: Option<String>,
            owner: AgentOwner,
            access: Option<String>,
            name: String,
            state: AgentState,
            enabled: bool,
            may_start: Option<MayStart>,
        }
        let mut result = HashMap::new();
        let mut cursor = None;
        for _ in 0..10 {
            let mut request = call(self.state, "listAgents", Some(self.workspace), None)?;
            request.request = request
                .request
                .query(&[("may_start_for", StartFor::New)])
                .query(&[("limit", PAGE_SIZE)]);
            if let Some(after) = cursor.as_ref() {
                request.request = request.request.query(&[("cursor", after)]);
            }
            let page: Page<Registration> = parse(&request.send(self.state, self.person).await?)?;
            map::check_page(
                page.items.len(),
                page.next_cursor.as_deref(),
                cursor.as_deref(),
            )?;
            for row in page.items {
                if row.owner == AgentOwner::Member(self.member.member_id.clone())
                    && let Some(id) = row.external_id.filter(|id| validate_remote_id(id).is_ok())
                {
                    result
                        .entry(id)
                        .and_modify(|v| *v = Value::Null)
                        .or_insert_with(|| {
                            if row.access.as_deref() != Some("owner") {
                                return Value::Null;
                            }
                            json!({
                                "name": label(&row.name),
                                "state": row.state,
                                "enabled": row.enabled,
                                "may_start": row.may_start,
                            })
                        });
                }
            }
            cursor = page.next_cursor;
            if cursor.is_none() {
                return Ok(result);
            }
        }
        Err(Error::Unavailable)
    }

    async fn shares(&self) -> Result<Mappings> {
        let mut by_agent = HashMap::new();
        let mut replaced = HashSet::new();
        for share in self.links.shares(self.workspace.as_str()).await? {
            replaced.extend(
                share
                    .agent_lineage
                    .iter()
                    .filter(|id| **id != share.current_agent_id)
                    .cloned(),
            );
            if by_agent
                .insert(share.current_agent_id.clone(), share)
                .is_some()
            {
                return Err(Error::Unavailable);
            }
        }
        if replaced.iter().any(|id| by_agent.contains_key(id)) {
            return Err(Error::Unavailable);
        }
        Ok(Mappings {
            current: by_agent,
            replaced,
        })
    }

    fn review(&self, agent: &str, share: Option<&Share>, grant: Option<&Grant>) -> String {
        // Stale-form guard only. Authority always comes from fresh reads.
        digest(json!([
            self.person.user,
            self.links.deployment,
            self.workspace,
            self.member.member_id,
            agent,
            share,
            grant.map(|g| (&g.grant_id, g.state, g.stopping(), g.unavailable()))
        ]))
    }
}

fn digest(value: Value) -> String {
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

pub(crate) fn preset(agent: &CmaAgent) -> Option<Preset> {
    serde_json::from_value(agent.profile.as_ref()?.get("permission_mode")?.clone()).ok()
}

fn can_give(share: Option<&Share>, grant: Option<&Grant>) -> bool {
    // CMA has no uninterrupted extension. Only a confirmed end permits renewal.
    share.is_none_or(|s| matches!(s.state, State::Active | State::Cancelled))
        && grant.is_none_or(Grant::renewable)
}

pub(crate) fn label(name: &str) -> String {
    name.chars()
        .filter(|c|!c.is_control() && !matches!(c,'\u{061c}'|'\u{200e}'|'\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .take(120).collect()
}

const PAGE: usize = 8;
const PAGE_READS: usize = 10;

fn deleted(agent: &CmaAgent) -> bool {
    agent.status == "deleted"
}

// CMA cannot leave out deleted agents, so read on until the page is full.
// At the read bound the page is short and keeps its cursor.
async fn page(
    ctx: &Context<'_>,
    shares: &Mappings,
    cursor: Option<String>,
) -> Result<CmaPage<CmaAgent>> {
    let mut page = CmaPage {
        items: Vec::new(),
        next_cursor: cursor,
    };
    for _ in 0..PAGE_READS {
        let read = ctx
            .links
            .agents(page.next_cursor.as_deref(), PAGE - page.items.len())
            .await?;
        page.items.extend(read.items.into_iter().filter(|agent| {
            // Its owner must still be able to unlink a deleted agent.
            !deleted(agent)
                || shares
                    .current
                    .get(&agent.id)
                    .is_some_and(|s| !matches!(s.state, State::Cancelled | State::Closed))
        }));
        page.next_cursor = read.next_cursor;
        if page.next_cursor.is_none() || page.items.len() >= PAGE {
            break;
        }
    }
    Ok(page)
}

pub(crate) async fn list(state: &AppState, auth: &AuthUser, list: List) -> Result<Value> {
    let ctx = Context::open(state, auth, &list.workspace, Intent::List).await?;
    let shares = ctx.shares().await?;
    let page = page(&ctx, &shares, list.cursor).await?;
    let registrations = if shares.current.is_empty() {
        HashMap::new()
    } else {
        ctx.registrations().await?
    };
    // A connection problem must not hide existing stop and unlink controls.
    let connection = match ctx.connection(true).await {
        Ok(false) => None,
        Ok(true) => Some("connect"),
        Err(Error::Reason(_, reason)) => Some(reason),
        Err(e) => return Err(e),
    };
    let ctx = &ctx;
    let shares = &shares;
    let registrations = &registrations;
    let items: Vec<Value> = stream::iter(page.items)
        .map(|agent| async move {
            let share = shares.current.get(&agent.id);
            // The compact inventory can omit the profile. Only the exact
            // Agent detail supplies that missing rule, never a local default.
            let agent = if preset(&agent).is_none() || agent.owner_id.is_none() {
                ctx.links.agent(&agent.id).await?
            } else {
                agent
            };
            let grant = match share {
                Some(s) => ctx.links.latest(s).await?,
                None => None,
            };
            let review = ctx.review(&agent.id, share, grant.as_ref());
            let registration = share.and_then(|s| registrations.get(&s.share_id));
            Ok::<_, Error>(json!({
                "agent": agent.id,
                "name": label(agent.name.as_deref().unwrap_or(&agent.id)),
                "preset": preset(&agent),
                "share": share,
                "grant": grant,
                "renewable": !deleted(&agent) && grant.is_some() && can_give(share, grant.as_ref()),
                "deleted": deleted(&agent),
                "replaced": shares.replaced.contains(&agent.id),
                "review": review,
                "registration": registration,
            }))
        })
        .buffered(4)
        .try_collect()
        .await?;
    Ok(
        json!({"items":items,"next_cursor":page.next_cursor,"now":Utc::now(),"connection":connection}),
    )
}

// The bool is true only when CMA confirms this request changed the mapping.
// Read-back after a lost response cannot exclude a concurrent owner request.
async fn remap(links: &Links<'_>, share: &Share, restore: bool) -> Result<(bool, Share)> {
    match links.mapping(share, restore).await {
        Err(Error::Unavailable) => {
            let observed = links.share(&share.share_id).await?;
            if observed.guild_workspace_id == share.guild_workspace_id
                && observed.current_agent_id == share.current_agent_id
                && observed.mapping_version == share.mapping_version + 1
                && observed.state
                    == if restore {
                        State::Active
                    } else {
                        State::Cancelled
                    }
            {
                Ok((false, observed))
            } else {
                Err(Error::Unavailable)
            }
        }
        other => other.map(|share| (true, share)),
    }
}

async fn give(
    ctx: &Context<'_>,
    share: &Share,
    opened: bool,
    previous: Option<&Grant>,
    review: &str,
    expires: DateTime<Utc>,
) -> Result<Grant> {
    let key = digest(json!(["workspace-cma-v1", review, share, expires]));
    match ctx.links.grant(share, expires, &key).await {
        Ok(grant) => Ok(grant),
        Err(Error::Unavailable) => {
            // A successful write can lose its reply. Never compensate an
            // uncertain grant or retry under a different key.
            ctx.links
                .latest(share)
                .await?
                .filter(|g| g.permits_start(share) && g.expires_at == expires)
                .ok_or(Error::Unavailable)
        }
        Err(e) => {
            if opened && (e == REFUSED || e == Error::Changed) {
                // Undo only this create or restore, never an existing active
                // mapping or a grant another request has since obtained.
                let current = ctx.links.share(&share.share_id).await?;
                if current.current_agent_id == share.current_agent_id
                    && current.guild_workspace_id == share.guild_workspace_id
                    && current.mapping_version == share.mapping_version
                    && current.state == State::Active
                    && ctx
                        .links
                        .latest(&current)
                        .await?
                        .as_ref()
                        .map(|g| (&g.grant_id, g.state))
                        == previous.map(|g| (&g.grant_id, g.state))
                {
                    remap(&ctx.links, &current, false).await?;
                }
            }
            Err(e)
        }
    }
}

// Resolve only the proposed agent inside the signed-in request.
pub(crate) async fn preview(
    state: &AppState,
    auth: &AuthUser,
    ws: &WorkspaceId,
    id: &str,
    ending: bool,
    deployment: &str,
) -> Result<Value> {
    let ctx = Context::open(
        state,
        auth,
        ws,
        if ending { Intent::End } else { Intent::Give },
    )
    .await?;
    if ctx.links.deployment != deployment {
        return Err(Error::Changed);
    }
    let workspace: Workspace = parse(
        &call(state, "getWorkspace", Some(ws), None)?
            .send(state, ctx.person)
            .await?,
    )?;
    if &workspace.id != ws || (!ending && workspace.state != Lifecycle::Active) {
        return Err(Error::Refused);
    }
    if !ending && workspace.stopped.is_some() {
        return Err(Error::Reason(StatusCode::CONFLICT, "workspace_stopped"));
    }
    // Return the reason before the owner can accept or consume a chat card.
    let connects = !ending && ctx.connection(true).await?;
    let agent = ctx.links.agent(id).await?;
    let share = ctx.shares().await?.take(id)?;
    let grant = match &share {
        Some(s) => ctx.links.latest(s).await?,
        None => None,
    };
    let review = ctx.review(id, share.as_ref(), grant.as_ref());
    Ok(
        json!({"workspace_name":label(&workspace.name), "agent_name":label(agent.name.as_deref().unwrap_or(id)),
        "review":review,"preset":preset(&agent),"share":share,"grant":grant,
        "connects":connects,
        "unavailable":share.as_ref().is_some_and(|s| s.state == State::Unknown) || grant.as_ref().is_some_and(Grant::unavailable),
        "can_use":share.as_ref().zip(grant.as_ref()).is_some_and(|(s,g)| g.permits_start(s)),
        "can_give":can_give(share.as_ref(),grant.as_ref())}),
    )
}

pub(crate) async fn change(state: &AppState, auth: &AuthUser, decision: Decision) -> Result<Value> {
    change_from(state, Caller::Browser(auth), decision, None).await
}

pub(in crate::services::assistant_workspaces) type Permit<'a> =
    super::super::setup::cma::create::Permit<'a>;
pub(in crate::services::assistant_workspaces) enum Caller<'a> {
    Browser(&'a AuthUser),
    Setup(Box<Context<'a>>, &'a Permit<'a>),
}
pub(in crate::services::assistant_workspaces) async fn change_from(
    state: &AppState,
    caller: Caller<'_>,
    decision: Decision,
    source_id: Option<&str>,
) -> Result<Value> {
    use Decision::*;
    let (ws, agent, review, grant) = match &decision {
        Connect { workspace } => {
            let Caller::Browser(auth) = caller else {
                return Err(Error::Refused);
            };
            let ctx = Context::open(state, auth, workspace, Intent::Give).await?;
            ctx.connection(false).await?;
            return Ok(json!({"ok":true}));
        }
        Link {
            workspace,
            agent,
            review,
            preset,
            expires_at,
        }
        | Renew {
            workspace,
            agent,
            review,
            preset,
            expires_at,
        } => (
            workspace,
            agent,
            review,
            // CMA takes whole seconds only.
            Some((*preset, expires_at.trunc_subsecs(0))),
        ),
        Stop {
            workspace,
            agent,
            review,
        }
        | Unlink {
            workspace,
            agent,
            review,
        } => (workspace, agent, review, None),
    };
    if validate_remote_id(agent).is_err() || review.len() != 64 {
        return Err(Error::Invalid);
    }
    if let Some((_, expires)) = grant {
        let now = Utc::now();
        if expires <= now || expires > now + chrono::Duration::days(30) {
            return Err(Error::Invalid);
        }
    }
    let (ctx, permit) = match caller {
        Caller::Browser(auth) => {
            let intent = if grant.is_none() {
                Intent::End
            } else {
                Intent::Give
            };
            (Context::open(state, auth, ws, intent).await?, None)
        }
        Caller::Setup(ctx, a) if matches!(decision, Link { .. }) && ctx.workspace == ws => {
            (*ctx, Some(a))
        }
        _ => return Err(Error::Refused),
    };
    let (share, last, current) = ctx.current(agent).await?;
    if &current != review {
        return Err(Error::Changed);
    }
    let links = &ctx.links;
    let Some((choice, expires)) = grant else {
        let share = share.ok_or(Error::Changed)?;
        ctx.person.check(state).await?;
        if matches!(decision, Unlink { .. }) {
            let current = match share.state {
                State::Active => remap(links, &share, false).await?.1,
                State::Cancelled => share,
                _ => return Err(Error::Changed),
            };
            let grant = links.latest(&current).await?;
            return Ok(json!({"share":current,"grant":grant}));
        }
        let previous = last.ok_or(Error::Changed)?;
        let grant = if previous.ended() {
            previous
        } else if previous.reported_active() {
            match links.revoke(&share, &previous.grant_id).await {
                Err(Error::Unavailable) => links
                    .latest(&share)
                    .await?
                    .filter(|g| g.ended() && g.grant_id == previous.grant_id)
                    .ok_or(Error::Unavailable)?,
                other => other?,
            }
        } else {
            return Err(Error::Changed);
        };
        return Ok(json!({"share":share,"grant":grant}));
    };
    if matches!(decision, Renew { .. }) != last.is_some()
        || !can_give(share.as_ref(), last.as_ref())
    {
        return Err(Error::Changed);
    }
    let exact = links.agent(agent).await?;
    if preset(&exact) != Some(choice) || deleted(&exact) {
        return Err(Error::Changed);
    }
    if let Some(a) = permit {
        if share.as_ref().is_some_and(|s| s.state != State::Active) {
            return Err(Error::Changed);
        }
        a.ticket.check_dispatch(state).await?;
    } else {
        ctx.connection(false).await?;
    }
    let creating = share.is_none();
    let (opened, share) = match share {
        None => match links.create(ws.as_str(), agent).await {
            Ok((true, s)) => (true, s),
            // A successful repeat can refer to a concurrent create. Never
            // compensate a mapping we did not create or reuse a prior grant.
            Ok((false, current)) => {
                if current.mapping_version != 1 || links.latest(&current).await?.is_some() {
                    return Err(Error::Changed);
                }
                (false, current)
            }
            Err(Error::Unavailable) => {
                let current = ctx
                    .shares()
                    .await?
                    .take(agent)?
                    .filter(|s| s.state == State::Active && s.mapping_version == 1)
                    .ok_or(Error::Unavailable)?;
                if links.latest(&current).await?.is_some() {
                    return Err(Error::Changed);
                }
                (false, current)
            }
            Err(e) => return Err(e),
        },
        Some(s) if s.state == State::Cancelled => remap(links, &s, true).await?,
        Some(s) => (false, s),
    };
    let expires = if let Some(a) = permit {
        if creating && (!opened || share.mapping_version != 1) {
            return Err(Error::Changed);
        }
        a.spend(&share, review).await?
    } else {
        expires
    };
    let grant = give(
        &ctx,
        &share,
        opened && permit.is_none(),
        last.as_ref(),
        review,
        expires,
    )
    .await?;
    remember(
        &state.db,
        &ctx.person.user.to_string(),
        &share.share_id,
        &grant,
        source_id,
    )
    .await?;
    Ok(json!({"share":share,"grant":grant}))
}

// A delayed response must never replace a newer receipt. These IDs are
// not used by the grant, revoke or unlink preconditions.
pub(in crate::services::assistant_workspaces) async fn remember(
    db: &mongodb::Database,
    owner: &str,
    share: &str,
    grant: &Grant,
    source: Option<&str>,
) -> Result<()> {
    use crate::{
        models::workspace_cma_link::{COLLECTION_NAME, Receipt},
        services::{erasure_admission, transaction_service},
    };
    use mongodb::bson::{self, doc};
    let receipt = Receipt {
        id: uuid::Uuid::new_v4().to_string(),
        user_id: owner.into(),
        share_id: share.into(),
        grant_id: grant.grant_id.clone(),
        source_id: source.map(String::from),
        granted_at: bson::DateTime::from_chrono(grant.granted_at),
    };
    let inputs = (db, &receipt);
    transaction_service::run_db_only(db,&inputs,|tx,&(db,row)|Box::pin(async move{
        erasure_admission::fence_in_session(db,&row.user_id,tx).await?;
        let rows=db.collection::<Receipt>(COLLECTION_NAME);
        let key=doc!{"user_id":&row.user_id,"share_id":&row.share_id};
        if let Some(prior)=rows.find_one(key.clone()).session(&mut *tx).await? {
            if prior.granted_at<=row.granted_at && prior.grant_id!=row.grant_id {
                rows.update_one(key,doc!{"$set":{"grant_id":&row.grant_id,"source_id":&row.source_id,"granted_at":row.granted_at}}).session(&mut *tx).await?;
            }
        }else{
            rows.insert_one(row).session(&mut *tx).await?;
        }
        Ok(())
    })).await?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;

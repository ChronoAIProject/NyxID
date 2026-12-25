//! Build a bounded, positive list of facts with the addressed agent's visibility.
use super::super::requester::goals::facts::{agent_name, label, work_rows};
use super::*;
use guild_client::contract::{
    ask::AskQuery,
    ids::MemberId,
    lifecycle::Status,
    org::{Department, Lifecycle, Member, Role},
    runtime::Agent,
    view::Team,
    work::{ReviewPolicy, RunState, WorkItem, WorkItemQuery},
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub(super) struct Input {
    pub kind: Kind,
    pub payload: Value,
    pub root: Option<String>,
}

pub(super) enum Kind {
    Routing(Vec<Assignee>),
    Review,
    Question,
}

impl Kind {
    pub(super) fn max_chars(&self) -> usize {
        match self {
            Self::Review => limits::REVIEW_CHARS,
            _ => limits::ANSWER_CHARS,
        }
    }
}

pub(super) enum Plan {
    Direct(AgentId),
    Turn(Input),
}
type Facts<T> = Result<T, Failure>;

enum Failure {
    Pass(Reason),
    Retry(Duration),
}
impl From<Reason> for Failure {
    fn from(reason: Reason) -> Self {
        Self::Pass(reason)
    }
}

fn page() -> PageQuery {
    PageQuery {
        limit: Some(200),
        cursor: None,
    }
}

fn input(kind: Kind, root: Option<String>, payload: Value) -> Facts<Plan> {
    Ok(Plan::Turn(Input {
        kind,
        payload,
        root,
    }))
}

const DESCRIPTION_CHARS: usize = 300;
const CAPABILITY_NAMES: usize = 12;

fn short(s: &str, max: usize) -> String {
    let mut chars = s.chars();
    let mut name = chars.by_ref().take(max).collect::<String>();
    if chars.next().is_some() {
        name.push('…');
    }
    name
}

fn card(agent: &Agent, name_field: &str) -> Value {
    let capabilities: Vec<_> = agent
        .capabilities
        .iter()
        .take(CAPABILITY_NAMES)
        .map(|s| short(s, 48))
        .collect();
    let skills: Vec<_> = agent
        .skills
        .iter()
        .take(CAPABILITY_NAMES - capabilities.len())
        .map(|s| short(&s.name, 48))
        .collect();
    json!({(name_field):short(&agent.name,100),"description":short(&agent.description,DESCRIPTION_CHARS),
        "capabilities":capabilities,"skills":skills})
}

// Keep a prefix in department order and the matching authority list.
// Count serialized characters, including escapes, commas and the role.
fn fit_routing(data: &mut Value, options: &mut Vec<Assignee>) -> Result<(), Reason> {
    let mut choices = data["facts"]["options"].take();
    data["facts"]["options"] = json!([]);
    data["facts"]["options_incomplete"] = json!(false);
    let mut remaining = limits::ANSWER_CHARS.saturating_sub(data.to_string().chars().count());
    let choices = choices.as_array_mut().ok_or(Reason::CannotJudge)?;
    let mut count = 0;
    for choice in choices.iter() {
        let size = choice.to_string().chars().count() + usize::from(count > 0);
        let Some(rest) = remaining.checked_sub(size) else {
            break;
        };
        remaining = rest;
        count += 1;
    }
    if count == 0 {
        return Err(Reason::CannotJudge);
    }
    data["facts"]["options_incomplete"] = json!(count < options.len());
    choices.truncate(count);
    options.truncate(count);
    data["facts"]["options"] = json!(choices);
    Ok(())
}

fn work(w: &WorkItem) -> Value {
    json!({"key":w.key,"title":w.title,"goal":w.goal,"criteria":w.acceptance_criteria,
        "labels":w.labels,"status":w.status,"holds":w.holds})
}

impl Access {
    fn unavailable(&self, e: guild_client::Error) -> Failure {
        self.directory.rejected(&e);
        if let Some(delay) = e.repeat() {
            Failure::Retry(delay.max(limits::RETURN_RETRY))
        } else {
            Failure::Pass(Reason::CannotJudge)
        }
    }
    async fn item(&self, id: &str) -> Facts<WorkItem> {
        self.client
            .get_work_item(&self.workspace, id)
            .await
            .map_err(|e| self.unavailable(e))
            .and_then(|w| {
                if w.workspace_id == self.workspace && w.id.as_str() == id {
                    Ok(w)
                } else {
                    Err(Reason::CannotJudge.into())
                }
            })
    }
}

pub(super) async fn load(
    db: &Database,
    row: &Job,
    a: &Access,
    ask: &Ask,
    agent: &Agent,
    workspace: &str,
    deadline: DateTime,
) -> Result<Plan, Reason> {
    let remaining = (deadline.to_chrono() - Utc::now())
        .to_std()
        .map_err(|_| Reason::Timeout)?;
    let until = tokio::time::Instant::now() + remaining.min(limits::ANSWER_TIMEOUT);
    let plan = loop {
        match tokio::time::timeout_at(until, Box::pin(facts(db, row, a, ask))).await {
            Ok(Ok(plan)) => break plan,
            Ok(Err(Failure::Pass(reason))) => return Err(reason),
            Ok(Err(Failure::Retry(delay)))
                if delay < until.saturating_duration_since(tokio::time::Instant::now()) =>
            {
                tokio::time::sleep(delay).await;
                // Only retry the read. A new generation still needs a fresh
                // open revision and the same transactional admission below.
                if store::check(db, row).await.is_err() {
                    return Err(Reason::Interrupted);
                }
            }
            _ => return Err(Reason::Timeout),
        }
    };
    let Plan::Turn(mut input) = plan else {
        return Ok(plan);
    };
    // Only the published role. No private specialist prompt, resources or keys.
    input.payload = json!({"agent":card(agent, "name"),"facts":input.payload});
    if let Kind::Routing(options) = &mut input.kind {
        fit_routing(&mut input.payload, options)?;
    } else if ask.work_item_id.is_none() {
        let mut partial = input.payload["facts"]["partial"] == true;
        input.payload["facts"]["workspace"] = json!(label(workspace, 100, &mut partial));
        input.payload["facts"]["partial"] = json!(partial);
        fit_coordinator(&mut input.payload);
    }
    if input.payload.to_string().chars().count() > input.kind.max_chars() {
        return Err(Reason::CannotJudge);
    }
    Ok(Plan::Turn(input))
}

// Keep the question and role intact. Drop trailing rows, keeping a
// sample of each group and preferring the department roster.
fn fit_coordinator(data: &mut Value) {
    let mut excess = data
        .to_string()
        .chars()
        .count()
        .saturating_sub(limits::ANSWER_CHARS);
    if excess == 0 {
        return;
    }
    let facts = &mut data["facts"];
    facts["partial"] = json!(true);
    for keep in [1, 0] {
        for key in ["visible_work", "agents", "departments"] {
            let Some(group) = facts[key].as_array_mut() else {
                continue;
            };
            while excess > 0 && group.len() > keep {
                if let Some(row) = group.pop() {
                    excess = excess.saturating_sub(
                        row.to_string().chars().count() + usize::from(!group.is_empty()),
                    );
                }
            }
        }
    }
}

fn roster(team: &Team, partial: &mut bool) -> (Vec<Value>, Vec<Value>) {
    let mut departments = Vec::new();
    for dept in &team.departments {
        let lead = match &dept.leader {
            Some(id) => agent_name(team, id, partial),
            None => Some("a person".into()),
        };
        let agents: Vec<_> = team
            .agents
            .iter()
            .filter(|a| a.department_ids.contains(&dept.id) || Some(&a.id) == dept.leader.as_ref())
            .map(|a| label(&a.name, 80, partial))
            .collect();
        *partial |= !dept.person && agents.len() < dept.member_count as usize;
        departments
            .push(json!({"name": label(&dept.name,80,partial), "lead":lead,"agents":agents}));
    }
    let mut agents = Vec::new();
    for a in &team.agents {
        let names: Vec<_> = team
            .departments
            .iter()
            .filter(|d| a.department_ids.contains(&d.id) || d.leader.as_ref() == Some(&a.id))
            .map(|d| label(&d.name, 80, partial))
            .collect();
        *partial |=
            names.len() < a.department_count as usize || names.len() < a.department_ids.len();
        agents.push(json!({"name":label(&a.name,80,partial),"active_runs":a.active_runs,"departments":names}));
    }
    (departments, agents)
}

async fn facts(db: &Database, row: &Job, a: &Access, ask: &Ask) -> Facts<Plan> {
    let Some(item) = &ask.work_item_id else {
        let AskBody::Question { text, choices } = &ask.body else {
            return Err(Reason::CannotJudge.into());
        };
        let team = a
            .client
            .get_team(&a.workspace, &page())
            .await
            .map_err(|e| a.unavailable(e))?;
        if team.coordinator.as_ref() != Some(&a.agent) {
            return Err(Reason::Stopped.into());
        }
        let query = WorkItemQuery {
            limit: Some(40),
            ..Default::default()
        };
        let open = AskQuery {
            state: Some(AskState::Open),
            limit: Some(200),
            ..Default::default()
        };
        let (items, asks) = tokio::join!(
            a.client.list_work_items(&a.workspace, &query),
            a.client.list_asks(&a.workspace, &open)
        );
        let mut items = items.map_err(|e| a.unavailable(e))?;
        let asks = asks.map_err(|e| a.unavailable(e))?;
        let mut partial = team.partial
            || team.next_cursor.is_some()
            || items.next_cursor.is_some()
            || asks.next_cursor.is_some()
            || items.items.iter().any(|w| w.workspace_id != a.workspace);
        items.items.retain(|w| w.workspace_id == a.workspace);
        let (departments, agents) = roster(&team, &mut partial);
        let rows = work_rows(&team, &asks.items, &items.items, None, false, &mut partial);
        return input(
            Kind::Question,
            None,
            json!({"question":text,"choices":choices,"visible_work":rows,
            "departments":departments,"agents":agents,"partial":partial}),
        );
    };
    let w = a.item(item.as_str()).await?;
    let root = Some(w.root_id.to_string());
    match &ask.body {
        AskBody::Routing { .. } if w.status == Status::Queued => Box::pin(route(a, &w)).await,
        AskBody::Review { run_id, .. } if w.status == Status::InReview => {
            let run = a
                .client
                .get_run(&a.workspace, run_id)
                .await
                .map_err(|e| a.unavailable(e))?;
            if run.id != *run_id
                || run.work_item_id != w.id
                || run.state != RunState::Submitted
                || run.holder == Party::Agent(a.agent.clone())
            {
                return Err(Reason::CannotJudge.into());
            }
            // An agent can be re-registered under a different remote ID.
            // Check the durable local identity of the submitter as well.
            if db
                .collection::<Document>(crate::models::guild_run::COLLECTION_NAME)
                .find_one(
                    doc! {"workspace_id":&row.workspace_id, "run_id":run_id.as_str(),
                    "agent_id":&row.agent_id},
                )
                .projection(doc! {"_id":1})
                .await
                .map_err(|_| Failure::Retry(limits::RETURN_RETRY))?
                .is_some()
            {
                return Err(Reason::CannotJudge.into());
            }
            let result = run.result.ok_or(Reason::CannotJudge)?;
            let artifacts = a
                .client
                .list_artifacts(&a.workspace, item, &page())
                .await
                .map_err(|e| a.unavailable(e))?;
            let evidence:Vec<_>=artifacts.items.iter().filter(|r|r.work_item_id==w.id && r.run_id.as_ref()==Some(run_id))
                .map(|r|json!({"name":r.name,"type":r.media_type,"size":r.size_bytes,"digest":r.sha256})).collect();
            if artifacts.next_cursor.is_some() {
                return Err(Reason::CannotJudge.into());
            }
            input(
                Kind::Review,
                root,
                json!({"work":work(&w),"submission":result,"artifact_metadata":evidence}),
            )
        }
        AskBody::Question { text, choices } => {
            let tree = a
                .client
                .get_work_tree(&a.workspace, item.as_str(), &page())
                .await
                .map_err(|e| a.unavailable(e))?;
            if tree.root_id != w.root_id {
                return Err(Reason::CannotJudge.into());
            }
            let related: Vec<_> = tree
                .items
                .iter()
                .filter(|i| {
                    i.parent_id.as_ref() == Some(item)
                        || Some(&i.id) == w.parent_id.as_ref()
                        || w.blocked_by.contains(&i.id)
                })
                .take(20)
                .map(|i| json!({"key":i.key,"title":i.title,"status":i.status,"holds":i.holds}))
                .collect();
            input(
                Kind::Question,
                root,
                json!({"question":text,"choices":choices,"work":work(&w),"visible_related_work":related,
                "partial":tree.partial||tree.left_out>0||tree.next_cursor.is_some()||tree.items.len()>20}),
            )
        }
        _ => Err(Reason::CannotJudge.into()),
    }
}

struct Roster {
    agents: Vec<Agent>,
    departments: Vec<Department>,
    connected: HashSet<AgentId>,
    members: HashMap<MemberId, Role>,
    coordinator: Option<AgentId>,
}

impl Roster {
    fn permits(&self, agent: &Agent, id: &MemberId) -> bool {
        let Some(role) = self.members.get(id) else {
            return false;
        };
        let owner = match &agent.owner {
            AgentOwner::Member(m) => m == id,
            AgentOwner::Workspace => *role >= Role::Admin,
        };
        match agent.access {
            AgentAccess::Workspace => true,
            AgentAccess::Owner => owner,
            AgentAccess::Department => {
                owner
                    || self.departments.iter().any(|d| {
                        d.members.contains(&Party::Agent(agent.id.clone()))
                            && d.members.contains(&Party::Member(id.clone()))
                    })
            }
            AgentAccess::Unknown => false,
        }
    }

    fn choose(&self, me: &AgentId, w: &WorkItem, excluded: &HashSet<AgentId>) -> Facts<Plan> {
        let lead = self
            .agents
            .iter()
            .find(|a| &a.id == me)
            .ok_or(Reason::Stopped)?;
        let AgentOwner::Member(owner) = &lead.owner else {
            return Err(Reason::Stopped.into());
        };
        let own = match &w.assignee {
            Some(Assignee::Department(id)) => Some(
                self.departments
                    .iter()
                    .find(|d| d.id == *id && d.leader == Party::Agent(me.clone()))
                    .ok_or(Reason::Stopped)?,
            ),
            None if self.coordinator.as_ref() == Some(me) => None,
            _ => return Err(Reason::Stopped.into()),
        };
        let local =
            |id: &AgentId| own.is_some_and(|d| d.members.contains(&Party::Agent(id.clone())));
        let mut agents: Vec<_> = self
            .agents
            .iter()
            .filter(|a| {
                a.enabled
                    && a.state == AgentState::Active
                    && self.connected.contains(&a.id)
                    && self.permits(a, owner)
                    && self.permits(a, &w.originator)
                    && !excluded.contains(&a.id)
            })
            .collect();
        agents.sort_by_key(|a| !local(&a.id));
        if own.is_some() && agents.len() == 1 && agents[0].id == *me {
            return Ok(Plan::Direct(me.clone()));
        }
        let mut options = Vec::new();
        let mut choices = Vec::new();
        for agent in agents {
            let mut choice = card(agent, "agent");
            choice["index"] = json!(options.len());
            choice["yourself"] = json!(agent.id == *me);
            choice["own_department"] = json!(local(&agent.id));
            choice["active_runs"] = json!(agent.active_runs);
            choice["capacity"] = json!(agent.max_concurrent_runs);
            choices.push(choice);
            options.push(Assignee::Agent(agent.id.clone()));
        }
        if own.is_none() {
            for d in &self.departments {
                choices.push(
                    json!({"index":options.len(),"department":short(&d.name,100),"description":short(&d.description,DESCRIPTION_CHARS)}),
                );
                options.push(Assignee::Department(d.id.clone()));
            }
        }
        if options.is_empty() {
            return Err(Reason::NoCandidate.into());
        }
        let mut item = work(w);
        // Keep room for choices even for unusually long goals or criteria.
        if item.to_string().chars().count() > limits::ANSWER_CHARS / 2 {
            item["goal"] = json!(short(&w.goal, 4000));
            item["goal_truncated"] = json!(w.goal.chars().count() > 4000);
            if item.to_string().chars().count() > limits::ANSWER_CHARS / 2 {
                item["criteria"] = json!(
                    w.acceptance_criteria
                        .iter()
                        .take(5)
                        .map(|s| short(s, 200))
                        .collect::<Vec<_>>()
                );
                item["labels"] = json!(
                    w.labels
                        .iter()
                        .take(12)
                        .map(|s| short(s, 48))
                        .collect::<Vec<_>>()
                );
                item["details_incomplete"] = json!(true);
            }
        }
        input(
            Kind::Routing(options),
            Some(w.root_id.to_string()),
            json!({"work":item,"options":choices}),
        )
    }
}

async fn route(a: &Access, w: &WorkItem) -> Facts<Plan> {
    let mut excluded = HashSet::new();
    let mut parent = w.parent_id.clone();
    let exclude = |review: &ReviewPolicy, set: &mut HashSet<_>| {
        if let ReviewPolicy::Reviewer {
            reviewer: Party::Agent(id),
        } = review
        {
            set.insert(id.clone());
        }
    };
    exclude(&w.review, &mut excluded);
    for _ in 0..w.depth.min(32) {
        let id = parent.ok_or(Reason::CannotJudge)?;
        let p = a.item(id.as_str()).await?;
        if p.root_id != w.root_id {
            return Err(Reason::CannotJudge.into());
        }
        exclude(&p.review, &mut excluded);
        parent = p.parent_id;
    }
    if parent.is_some() {
        return Err(Reason::CannotJudge.into());
    }
    // Never infer that a lead is alone from a partial roster.
    let mut query = page();
    let mut connected = HashSet::new();
    let mut coordinator = None;
    for _ in 0..16 {
        let team = a
            .client
            .get_team(&a.workspace, &query)
            .await
            .map_err(|e| a.unavailable(e))?;
        coordinator = team.coordinator;
        connected.extend(
            team.agents
                .into_iter()
                .filter(|v| v.enabled && v.connected && v.state == AgentState::Active)
                .map(|v| v.id),
        );
        query.cursor = team.next_cursor;
        if query.cursor.is_none() {
            break;
        }
    }
    if query.cursor.is_some() {
        return Err(Reason::CannotJudge.into());
    }
    macro_rules! pages {
        ($client:expr, $list:ident) => {{
            let mut query = page();
            let mut rows = Vec::new();
            for _ in 0..16 {
                let response = $client
                    .$list(&a.workspace, &query)
                    .await
                    .map_err(|e| a.unavailable(e))?;
                rows.extend(response.items);
                query.cursor = response.next_cursor;
                if query.cursor.is_none() {
                    break;
                }
            }
            if query.cursor.is_some() {
                return Err(Reason::CannotJudge.into());
            }
            rows
        }};
    }
    let agents = pages!(a.client, list_agents);
    let mut departments = pages!(a.client, list_departments);
    departments.retain(|d| d.state == Lifecycle::Active);
    let members: Vec<Member> = pages!(a.directory.client, list_members);
    let members = members
        .into_iter()
        .filter(|m| m.active)
        .map(|m| (m.id, m.role))
        .collect();
    Roster {
        agents,
        departments,
        connected,
        members,
        coordinator,
    }
    .choose(&a.agent, w, &excluded)
}

//! Only public labels and visible work. Never forward a directory or work DTO.
use super::*;
use crate::services::assistant_workspaces::operations;
pub(crate) mod inbox;
mod monthly;
mod waits;
use crate::crypto::aes::RecordContext;
use crate::services::guild::owners::Names;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use guild_client::contract::{
    ask::{Answer, Ask, AskBody, AskQuery, AskState, Choice, Verdict},
    common::{Leader, Page, PageQuery},
    lifecycle::Status,
    operation::EventOrder,
    org::{Department, PeriodUse, PeriodUseQuery},
    runtime::{Agent, AgentQuery, StartFor},
    usage::WorkStatsQuery,
    view::Team,
    work::{Hold, Priority},
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub(in crate::services::guild) fn text(s: &str, max: usize) -> String {
    if team::workspace_credential(s).is_some() {
        return "[withheld]".into();
    }
    let mut chars = s.chars().filter(|c| !c.is_control());
    let mut result: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
}

// Both authorities share the same projection, bounds and redaction. A
// delegated view cannot perform a held-run read or use the runtime client.
pub(super) enum View<'a> {
    Agent(&'a Access),
    Member(&'a delegated::WorkspaceFacts<'a>, &'a Names),
}

impl View<'_> {
    fn info(&self) -> &guild_client::contract::org::Workspace {
        match self {
            Self::Agent(a) => &a.info,
            Self::Member(m, _) => m.info(),
        }
    }
    fn involves(&self) -> Option<String> {
        match self {
            Self::Agent(a) if a.info.coordinator.as_ref() != Some(&a.creator) => {
                Some(a.creator.to_string())
            }
            _ => None,
        }
    }
    fn visibility(&self) -> &'static str {
        match self {
            Self::Agent(a) => visibility(a),
            Self::Member(..) => "workspace",
        }
    }
    fn member(&self) -> &str {
        match self {
            Self::Agent(a) => &a.share.member_id,
            Self::Member(m, _) => m.member.as_str(),
        }
    }
    fn attach(&self, row: &mut Value, owner: &AgentOwner) {
        match self {
            Self::Agent(a) => a.names.attach(row, &a.giver, owner),
            Self::Member(m, names) => {
                names.attach(row, &AgentOwner::Member(m.member.clone()), owner)
            }
        }
    }
    async fn period(&self, q: &PeriodUseQuery) -> Option<PeriodUse> {
        match self {
            Self::Member(m, _) => m.period(q).await.ok(),
            Self::Agent(a) => a.client.get_period_use(&a.workspace, q).await.ok(),
        }
    }
    async fn work(
        &self,
        state: &AppState,
        q: &WorkItemQuery,
    ) -> AppResult<(Page<WorkItem>, HashSet<AgentId>)> {
        let page = match self {
            Self::Agent(a) => match a.client.list_work_items(&a.workspace, q).await {
                Ok(page) => return Ok((page, HashSet::new())),
                Err(guild_client::Error::Unreadable { .. }) => {
                    operations::agent_work_page(state, &a.workspace, &a.creator, q).await
                }
                Err(e) => return Err(a.error(e)),
            },
            Self::Member(m, _) => m.work(q).await,
        }
        .map_err(|error| match error {
            operations::Error::Refused | operations::Error::Missing => invalid(),
            _ => unavailable(),
        })?;
        let mut unranked = HashSet::new();
        let mut items = Vec::with_capacity(page.items.len());
        for mut row in page.items {
            let Some(fields) = row.as_object_mut() else {
                return Err(unavailable());
            };
            let priority = fields.entry("priority").or_insert(Value::Null);
            let unknown = Priority::deserialize(&*priority).is_err();
            if unknown {
                // WorkItem requires this field. Exclude the whole affected queue from ranking.
                *priority = json!(Priority::default());
            }
            let item: WorkItem = serde_json::from_value(row).map_err(|_| unavailable())?;
            if unknown
                && item.status == Status::Queued
                && item.holds == [Hold::Capacity]
                && let Some(Assignee::Agent(id)) = &item.assignee
            {
                unranked.insert(id.clone());
            }
            items.push(item);
        }
        Ok((
            Page {
                items,
                next_cursor: page.next_cursor,
                as_of: page.as_of,
            },
            unranked,
        ))
    }
    async fn agents(&self, q: &AgentQuery) -> AppResult<Page<Agent>> {
        match self {
            Self::Agent(a) => a
                .client
                .list_agents(&a.workspace, q)
                .await
                .map_err(|e| a.error(e)),
            Self::Member(m, _) => m.agents(q).await.map_err(|_| unavailable()),
        }
    }
    async fn verdicts(&self, mut query: AskQuery, verify: Option<&Client>) -> AppResult<Page<Ask>> {
        let a = match self {
            Self::Member(m, _) => return m.asks(&query).await.map_err(|_| unavailable()),
            Self::Agent(a) => a,
        };
        let client = verify.unwrap_or(&a.client);
        let mut history = client
            .list_asks(&a.workspace, &query)
            .await
            .map_err(|e| a.error(e))?;
        if verify.is_some() {
            let mut cursors = HashSet::new();
            for _ in 1..HISTORY_PAGES {
                let Some(cursor) = history.next_cursor.take() else {
                    break;
                };
                if cursor.is_empty() || !cursors.insert(cursor.clone()) {
                    return Err(unavailable());
                }
                query.cursor = Some(cursor);
                let page = client
                    .list_asks(&a.workspace, &query)
                    .await
                    .map_err(|e| a.error(e))?;
                history.items.extend(page.items);
                history.next_cursor = page.next_cursor;
            }
        }
        Ok(history)
    }
    async fn details(
        &self,
        page: &AgentQuery,
        query: &AskQuery,
        empty: bool,
    ) -> AppResult<(Option<Team>, Page<Ask>)> {
        match self {
            Self::Agent(a) => tokio::try_join!(
                a.client.get_team(&a.workspace, page),
                a.client.list_asks(&a.workspace, query)
            )
            .map(|(team, asks)| (Some(team), asks))
            .map_err(|e| a.error(e)),
            // Labels are optional for the person's report. The inbox is
            // independent of the work page and remains a required read.
            Self::Member(m, _) if empty => {
                Ok((None, m.asks(query).await.map_err(|_| unavailable())?))
            }
            Self::Member(m, _) => {
                let (team, asks) = tokio::join!(m.team(), m.asks(query));
                Ok((team.ok(), asks.map_err(|_| unavailable())?))
            }
        }
    }
}

// Scan active states separately, with waiting work first. Closed history
// cannot crowd an old blocked goal out of the first page.
const OPEN: &[Status] = &[
    Status::Waiting,
    Status::Queued,
    Status::InReview,
    Status::Working,
    Status::Backlog,
];
const FINISHED: &[Status] = &[
    Status::Completed,
    Status::Failed,
    Status::Canceled,
    Status::Rejected,
];
const FINISHED_PAGES: usize = 5;
const HISTORY_PAGES: usize = 5;
#[derive(Default, Serialize, Deserialize)]
struct Position {
    state: usize,
    cursor: Option<String>,
    #[serde(default)]
    open_offset: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    open_scan: Option<String>,
    // An older cursor belongs to the open list.
    #[serde(default)]
    finished: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after_agent: Option<String>,
    #[serde(default)]
    departments: Departments,
    // The first page of a timing report fixes the period of all its pages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timing: Option<WorkStatsQuery>,
}

// Both private department reads and held-work routing resume within a department.
#[derive(Default, Serialize, Deserialize)]
struct Departments {
    done: bool,
    skip: usize,
    // A changed page cannot supply the suffix of a prior instruction.
    #[serde(default)]
    fragment: Option<(String, u64, usize)>,
}

fn routing_text(value: &str, limit: usize) -> String {
    text(&value.replace(['\n', '\r', '\t'], " "), limit)
}

/// What a row costs in an answer. NyxAgent passes 10,000 bytes of a result to
/// its model, written as a JSON string, so each quote counts more than once.
fn weight(row: &Value) -> usize {
    json!(row.to_string()).to_string().len()
}

const ROW_BUDGET: usize = 8 * 1024;

// Count the final rows after the fixed fields, leaving space for the cursor
// and trust notice. Always keep one row so that the cursor advances.
fn limit_rows(rows: &mut Vec<Value>, mut used: usize) -> bool {
    let count = rows.iter().position(|row| {
        used += weight(row);
        used > ROW_BUDGET
    });
    if let Some(count) = count.map(|n| n.max(1)).filter(|&n| n < rows.len()) {
        rows.truncate(count);
        return true;
    }
    false
}

pub(super) const OPEN_WORK_CHANGED: &str =
    "Open work changed. Read the list again without a cursor.";
pub(super) const DEPARTMENT_CHANGED: &str =
    "A department changed. Read the list again without a cursor.";

// Membership comes from the department. A missing agent label must not
// hide the lead, the roster or the department's rules.
async fn department_agents(m: &delegated::WorkspaceFacts<'_>) -> Vec<Agent> {
    let mut agents = Vec::new();
    let mut query = AgentQuery {
        limit: Some(200),
        ..Default::default()
    };
    for _ in 0..5 {
        let Ok(page) = m.agents(&query).await else {
            break;
        };
        if page.items.len() > 200 {
            break;
        }
        agents.extend(page.items);
        query.cursor = page.next_cursor;
        if query.cursor.is_none() {
            break;
        }
    }
    agents
}

fn roster(d: &Department, agents: &[Agent], names: &Names) -> (Value, Vec<Value>) {
    let label = |party: &Party| match party {
        Party::Agent(id) => {
            let name = agents
                .iter()
                .find(|a| &a.id == id)
                .map(|a| text(&a.name, 80))
                .unwrap_or_else(|| "unknown".into());
            json!({"id":id,"name":name})
        }
        Party::Member(id) => json!({"name":"a person","label":names.member(id.as_str())}),
    };
    let lead = d
        .leader
        .as_ref()
        .and_then(Leader::agent)
        .map(|id| Party::Agent(id.clone()));
    let leader = lead
        .as_ref()
        .map(label)
        .unwrap_or_else(|| json!({"name":"unknown"}));
    let members = lead
        .iter()
        .chain(d.members.iter().filter(|p| Some(*p) != lead.as_ref()))
        .map(label)
        .collect();
    (leader, members)
}

async fn department_rows(
    view: &View<'_>,
    agents: &[Agent],
    pos: &mut Position,
    limit: u32,
    budget: &mut usize,
) -> AppResult<Vec<Value>> {
    use guild_client::contract::{common::ExternalIdQuery, org::Lifecycle};
    let mut rows = Vec::new();
    let at = &mut pos.departments;
    if at.done {
        return Ok(rows);
    }
    let query = ExternalIdQuery {
        limit: Some(limit.min(10)),
        cursor: pos.cursor.clone(),
        ..Default::default()
    };
    let page = match view {
        View::Agent(a) => a
            .client
            .list_departments(&a.workspace, &query)
            .await
            .map_err(|e| a.error(e))?,
        View::Member(m, _) => m.departments(&query).await.map_err(|_| unavailable())?,
    };
    let mut offset = 0;
    if let Some((id, revision, start)) = at.fragment.take() {
        if page.items.get(at.skip).is_none_or(|d| {
            d.id.as_str() != id || d.revision.0 != revision || d.state != Lifecycle::Active
        }) {
            return Err(AppError::ValidationError(DEPARTMENT_CHANGED.into()));
        }
        offset = start;
    }
    for d in page.items.iter().skip(at.skip) {
        if d.state != Lifecycle::Active {
            at.skip += 1;
            continue;
        }
        let (field, labels, members) = match view {
            View::Agent(a) => {
                let eligible: Vec<_> = agents
                    .iter()
                    .filter(|v| {
                        v.id != a.creator
                            && a.allowed(v).is_ok()
                            && access::department_member(d, &v.id)
                    })
                    .map(|v| &v.id)
                    .collect();
                ("eligible_agents", json!(eligible), Vec::new())
            }
            View::Member(_, names) => {
                let (leader, members) = roster(d, agents, names);
                ("leader", leader, members)
            }
        };
        // The sealed position counts members first, then text characters.
        // A held-work row has no member prefix, so its cursor is unchanged.
        let mut member = offset.min(members.len());
        offset -= member;
        // Redact each field in full before splitting it across pages.
        const CHUNK: usize = 1400;
        let description = routing_text(&d.description, 2000);
        let instructions = routing_text(&d.instructions, 20000);
        let boundary = description.chars().count();
        let total = boundary + instructions.chars().count();
        let mut chunk = CHUNK;
        loop {
            let end = (member + 12).min(members.len());
            let take = if end < members.len() { 0 } else { chunk };
            let continued = end < members.len() || total > offset + take;
            let description_chars = boundary.saturating_sub(offset).min(take);
            let mut row = json!({"id":d.id,"name":text(&d.name,100),
                "description":description.chars().skip(offset).take(take).collect::<String>(),
                "instructions":instructions.chars().skip(offset.saturating_sub(boundary))
                    .take(take - description_chars).collect::<String>(),
                "offset":offset,"continued":continued});
            row[field] = labels.clone();
            if matches!(view, View::Member(..)) {
                row["members"] = json!(&members[member..end]);
            }
            let size = weight(&row);
            if size > *budget {
                if !rows.is_empty() {
                    if member + offset > 0 {
                        at.fragment = Some((d.id.to_string(), d.revision.0, member + offset));
                    }
                    return Ok(rows);
                }
                // A page needs one part to make progress, so make it shorter.
                if chunk > 100 {
                    chunk /= 2;
                    continue;
                }
            }
            *budget = budget.saturating_sub(size);
            rows.push(row);
            if !continued {
                break;
            }
            member = end;
            offset += take;
        }
        offset = 0;
        at.skip += 1;
    }
    pos.cursor = page.next_cursor;
    at.skip = 0;
    at.done = pos.cursor.is_none();
    Ok(rows)
}

/// Read a bounded part of the history from its new end and return what finished
/// last first. The flag tells whether something was left out.
async fn finished(state: &AppState, view: &View<'_>) -> AppResult<(Vec<WorkItem>, bool)> {
    let history = async |status: Status| -> AppResult<(Vec<WorkItem>, bool)> {
        let mut query = WorkItemQuery {
            status: Some(status),
            order: Some(EventOrder::Newest),
            limit: Some(200),
            involves_id: view.involves(),
            ..Default::default()
        };
        let mut items: Vec<WorkItem> = Vec::new();
        for _ in 0..FINISHED_PAGES {
            let (page, _) = view.work(state, &query).await?;
            if page
                .items
                .iter()
                .any(|w| w.workspace_id != view.info().id || w.status != status)
            {
                return Err(unavailable());
            }
            items.extend(page.items);
            query.cursor = page.next_cursor;
            if query.cursor.is_none() {
                return Ok((items, false));
            }
        }
        Ok((items, true))
    };
    let pages = futures::future::try_join_all(FINISHED.iter().map(|s| history(*s))).await?;
    let left_out = pages.iter().any(|(_, more)| *more);
    let mut items: Vec<_> = pages.into_iter().flat_map(|(items, _)| items).collect();
    items.sort_by(|a, b| {
        let at = |w: &WorkItem| w.closed_at.unwrap_or(w.updated_at);
        at(b)
            .cmp(&at(a))
            .then_with(|| b.id.as_str().cmp(a.id.as_str()))
    });
    items.dedup_by(|a, b| a.id == b.id);
    Ok((items, left_out))
}

// A runtime can also be connected by an administrator with wider scopes.
// Do not let a guessed key borrow those scopes. Ask the service for proof of
// historical involvement only when the item itself cannot establish it.
async fn involved(
    state: &AppState,
    c: &ChatAuthority,
    a: &Access,
    w: &WorkItem,
) -> AppResult<bool> {
    if a.info.coordinator.as_ref() == Some(&a.creator)
        || matches!(&w.created_by,Actor::Agent(id) if id==&a.creator)
        || matches!(&w.assignee,Some(Assignee::Agent(id)) if id==&a.creator)
    {
        return Ok(true);
    }
    if let (Some(Authority::Worker(m)), Some(parent)) = (&c.guild, &w.parent_id)
        && state
            .db
            .collection::<Document>(guild_run::COLLECTION_NAME)
            .find_one(doc! {
                "_id":&m.run_id,"epoch":m.worker_epoch,"workspace_id":a.workspace.as_str(),
                "remote_id":a.creator.as_str(),"item":parent.as_str(),"turn_id":&c.turn_id
            })
            .projection(doc! {"_id":1})
            .await?
            .is_some()
    {
        return Ok(true);
    }
    let mut scan = operations::Search::new(&w.key, 25, None, Some(a.creator.to_string()))
        .map_err(|_| unavailable())?;
    loop {
        let page = a
            .client
            .list_work_items(&a.workspace, scan.query())
            .await
            .map_err(|e| a.error(e))?;
        if page
            .items
            .iter()
            .any(|v| v.workspace_id == a.workspace && v.id == w.id && v.revision == w.revision)
        {
            return Ok(true);
        }
        if !scan
            .advance(page.items.len(), page.next_cursor)
            .map_err(|_| unavailable())?
        {
            return Ok(false);
        }
    }
}

// The holder can read a direct blocker even without workspace-wide read
// permission. Do not fetch questions, runs or other details on that path.
async fn held_page(
    state: &AppState,
    thread: &AssistantConversation,
    share: &Share,
    a: &Access,
    key: &str,
    offset: usize,
    assignment: bool,
) -> AppResult<Value> {
    let run = contacts::held(&state.db, thread, share)
        .await?
        .ok_or_else(invalid)?;
    let client = a.client.during(&worker::held(&run)?);
    let held = client
        .get_work_item(&a.workspace, &run.item)
        .await
        .map_err(|e| a.error(e))?;
    if held.workspace_id != a.workspace
        || held.id.as_str() != run.item
        || held.run_id.as_ref().map(|id| id.as_str()) != run.run_id.as_deref()
        || held.fence.map(|f| f.0 as i64) != run.fence
    {
        return Err(unavailable());
    }
    if assignment {
        if held.id.as_str() != key && held.key != key {
            return Err(unavailable());
        }
        let text = json!({"title":held.title,"goal":held.goal,"acceptance_criteria":held.acceptance_criteria}).to_string();
        if team::workspace_credential(&text).is_some() {
            return Ok(json!({"assignment":"[withheld]"}));
        }
        contacts::held(&state.db, thread, share)
            .await?
            .ok_or_else(invalid)?;
        let (page, next) = text_page(&text, offset)?;
        return Ok(
            json!({"revision":held.revision,"assignment_json":page,"next_assignment_offset":next}),
        );
    }
    let w = client
        .get_work_item(&a.workspace, key)
        .await
        .map_err(|e| a.error(e))?;
    if w.workspace_id != a.workspace
        || (w.id.as_str() != key && w.key != key)
        || !(held.blocked_by.contains(&w.id) || w.parent_id.as_ref() == Some(&held.id))
    {
        return Err(unavailable());
    }
    let result = w.result.ok_or_else(unavailable)?;
    if team::workspace_credential(&result.summary).is_some()
        || result
            .output
            .as_ref()
            .is_some_and(|v| team::workspace_credential(&v.to_string()).is_some())
    {
        return Ok(json!({"result":"[withheld]"}));
    }
    contacts::held(&state.db, thread, share)
        .await?
        .ok_or_else(invalid)?;
    let (page, next) = text_page(&json!(result).to_string(), offset)?;
    Ok(json!({"result_json":page,"next_result_offset":next}))
}

fn text_page(text: &str, offset: usize) -> AppResult<(String, Option<usize>)> {
    // Scan for secrets before splitting. Bound the encoded page including
    // escaping the JSON a second time in the tool response.
    let mut chars = text.chars().skip(offset).peekable();
    if chars.peek().is_none() {
        return Err(invalid());
    }
    let mut remaining = MAX_BYTES - 512;
    let mut page = String::new();
    while let Some(&c) = chars.peek() {
        let cost = match c {
            '"' | '\\' => 2,
            _ => c.len_utf8(),
        };
        let Some(left) = remaining.checked_sub(cost) else {
            break;
        };
        remaining = left;
        page.push(c);
        chars.next();
    }
    let next = chars.peek().map(|_| offset + page.chars().count());
    Ok((page, next))
}

// A later page may repeat the dates of the first one or leave them out. The
// default period moves at midnight UTC, so it is never calculated again.
pub(super) fn timing_query(
    args: &Value,
    first: Option<WorkStatsQuery>,
    today: chrono::NaiveDate,
) -> AppResult<Option<WorkStatsQuery>> {
    let Some(by) = args.get("timing") else {
        if ["from", "to", "all"].iter().any(|k| args.get(*k).is_some()) {
            return Err(invalid());
        }
        return Ok(None);
    };
    if ["q", "finished", "month", "by"]
        .iter()
        .any(|k| args.get(*k).is_some())
    {
        return Err(invalid());
    }
    let mut query: WorkStatsQuery = serde_json::from_value(json!({
        "by":by,"from":args["from"],"to":args["to"],"all":args["all"]
    }))
    .map_err(|_| invalid())?;
    let bounded = query.all == Some(false);
    query.all = query.all.filter(|all| *all);
    let dated = query.all.is_some() || query.from.is_some() || query.to.is_some();
    if let Some(first) = first {
        if (dated && json!(query) != json!(first)) || (bounded && first.all.is_some()) {
            return Err(invalid());
        }
        return Ok(Some(first));
    }
    if !dated {
        let date = |d: chrono::NaiveDate| {
            d.to_string()
                .parse()
                .map(guild_client::contract::usage::Date)
                .map_err(|_| invalid())
        };
        query.from = Some(date(today - chrono::Days::new(6))?);
        query.to = Some(date(today)?);
    }
    Ok(Some(query))
}

pub(super) async fn read(
    state: &AppState,
    c: &ChatAuthority,
    thread: &AssistantConversation,
    view: View<'_>,
    name: &str,
    args: &Value,
) -> AppResult<Value> {
    if name == "guild_get_work" {
        if args.get("assignment_offset").is_some()
            && (args.get("result_offset").is_some() || args["comments"] == true)
        {
            return Err(invalid());
        }
        if args["comments"] == true {
            let View::Agent(a) = &view else {
                return Err(invalid());
            };
            if args.get("result_offset").is_some() {
                return Err(invalid());
            }
            let run = contacts::held(&state.db, thread, &a.share)
                .await?
                .ok_or_else(invalid)?;
            let data = Box::pin(worker::comments::older(&run, &a.directory, args))
                .await
                .map_err(|_| unavailable())?;
            contacts::held(&state.db, thread, &a.share)
                .await?
                .ok_or_else(invalid)?;
            return Ok(data);
        }
        if ["q", "from_comment_id", "comment_offset"]
            .iter()
            .any(|key| args.get(*key).is_some())
        {
            return Err(invalid());
        }
    }
    let binding = args["workspace"].as_str().ok_or_else(unavailable)?;
    let profile = match view {
        View::Agent(_) => "workspace_tool_page",
        View::Member(..) => "workspace_member_page",
    };
    let search = args["q"].as_str().map(str::trim);
    let month = args["month"].as_str();
    if (search.is_some() && month.is_some())
        || ((search.is_some() || month.is_some()) && args["finished"] == true)
        || (month.is_none() && args.get("by").is_some())
    {
        return Err(invalid());
    }
    let mut fields = vec![profile, name, binding];
    // Held work always uses the combined roster and its original cursor.
    let held = matches!(c.guild, Some(Authority::Worker(_)));
    let departments_only = name == "guild_list_agents" && !held && args["view"] == "departments";
    let agent_offset =
        name == "guild_list_agents" && !held && !departments_only && matches!(view, View::Agent(_));
    if departments_only {
        fields.push("departments");
    } else if agent_offset {
        // An availability-ordered offset cannot resume in service order, or vice versa.
        fields.push("service_order");
    }
    if name == "guild_list_agents" && held {
        fields.push("routing");
        if args["include_unavailable"] == true {
            fields.push("include_unavailable");
        }
    }
    if let Some(q) = search {
        fields.extend(["q", q]);
    }
    if let Some(month) = month {
        fields.extend(["month", month, args["by"].as_str().unwrap_or("workspace")]);
    }
    if let Some(by) = args["timing"].as_str() {
        fields.extend(["timing", by]);
    }
    let ctx = RecordContext::new(
        assistant_conversation::COLLECTION_NAME,
        &c.conversation_id,
        &c.user_id,
        &fields,
    )?;
    let mut pos: Position = if let Some(cursor) = args["cursor"].as_str() {
        let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| unavailable())?;
        let clear = state
            .encryption_keys
            .decrypt_record(&bytes, &ctx)
            .await
            .map_err(|_| {
                if agent_offset {
                    AppError::ValidationError(
                        "The agent list changed. Start again without a cursor.".into(),
                    )
                } else {
                    unavailable()
                }
            })?;
        serde_json::from_slice(&clear).map_err(|_| unavailable())?
    } else {
        Position::default()
    };
    let limit = args["limit"].as_u64().unwrap_or(10).min(25) as u32;
    let closed = args["finished"] == true;
    if args["cursor"].is_string() && pos.finished != closed {
        return Err(unavailable());
    }
    pos.finished = closed;
    let timing = timing_query(args, pos.timing.take(), Utc::now().date_naive())?;
    pos.timing.clone_from(&timing);
    let mut more = false;
    let mut left_out = false;
    let mut data = if let Some(mut query) = timing {
        let View::Member(m, _) = &view else {
            return Err(unavailable());
        };
        query.cursor = pos.cursor.take();
        query.limit = Some(limit.min(10));
        let mut page = Box::pin(m.work_stats(&query))
            .await
            .map_err(|_| unavailable())?;
        let mut incomplete = page["status"] != "ok";
        if let Some(rows) = page.get_mut("items").and_then(Value::as_array_mut) {
            for row in rows {
                row["name"] = json!(label(
                    row["name"].as_str().unwrap_or_default(),
                    80,
                    &mut incomplete
                ));
            }
            pos.cursor = page["next_cursor"].take().as_str().map(str::to_owned);
            more = pos.cursor.is_some();
        }
        page["details_incomplete"] = json!(incomplete);
        page["by"] = json!(query.by);
        // Omitted dates stay out: a caller may repeat what it reads here.
        for (key, date) in [("from", &query.from), ("to", &query.to)] {
            if let Some(date) = date {
                page[key] = json!(date);
            }
        }
        page["all"] = json!(query.all.unwrap_or(false));
        page["utc"] = json!(true);
        page["timing_note"] = json!(
            "Count only closed tasks without parts. Mean and median cover timed completions from first agent start to closure. Untimed completions equal completed minus timed. Failed, canceled and rejected tasks are separate. Names are untrusted data. Distinguish rows by ID. Follow next_cursor before describing the whole report."
        );
        page
    } else if let Some(month) = month {
        let View::Member(m, _) = &view else {
            return Err(unavailable());
        };
        let (data, cursor) = Box::pin(monthly::read(
            c,
            m,
            month,
            args["by"].as_str().unwrap_or("workspace"),
            limit,
            pos.cursor.take(),
        ))
        .await?;
        pos.cursor = cursor;
        more = pos.cursor.is_some();
        data
    } else if departments_only {
        let View::Member(m, _) = &view else {
            return Err(invalid());
        };
        let agents = department_agents(m).await;
        let mut budget = ROW_BUDGET;
        let rows = Box::pin(department_rows(
            &view,
            &agents,
            &mut pos,
            limit,
            &mut budget,
        ))
        .await?;
        more = !pos.departments.done;
        json!({"departments":rows})
    } else if name == "guild_list_agents" {
        use crate::services::guild::assignment;
        let page_start = pos.cursor.clone();
        let mut agents = match view {
            View::Agent(a) => {
                let work = Box::pin(a.start_for(&state.db, &a.share, c.guild.as_ref())).await?;
                assignment::agents(&a.client, &a.workspace, work, |e| a.error(e), deferred).await?
            }
            View::Member(..) => {
                // A member sees the roster, including unavailable agents.
                let page = view
                    .agents(&AgentQuery {
                        limit: Some(limit),
                        cursor: pos.cursor.take(),
                        may_start_for: Some(StartFor::New),
                        ..Default::default()
                    })
                    .await?;
                if page.items.len() > limit as usize {
                    return Err(unavailable());
                }
                pos.cursor = page.next_cursor;
                page.items
            }
        };
        // The rest of what NyxAgent passes on is for the cursor and the frame.
        let mut budget = ROW_BUDGET;
        let departments = match view {
            View::Agent(_) if held => {
                // A change in availability must not move a worker across the cursor.
                agents.sort_by(|a, b| a.id.as_str().cmp(b.id.as_str()));
                let rows =
                    Box::pin(department_rows(&view, &agents, &mut pos, 10, &mut budget)).await?;
                if let Some(after) = pos.after_agent.as_deref() {
                    agents.retain(|v| v.id.as_str() > after);
                }
                Some(rows)
            }
            _ => None,
        };
        let description_limit = if departments.is_some() { 2000 } else { 200 };
        let mut candidates = agents
            .iter()
            .filter(|a| !assignment::runs_commands(&a.supports))
            .filter_map(|v| {
                let reason = match view {
                    View::Agent(a) if v.id == a.creator => Some("This is the assigning agent."),
                    View::Agent(a) => a.allowed(v).err().map(|r| r.message()),
                    View::Member(..) => assignment::check(v).err().map(|r| r.message()),
                };
                (matches!(view, View::Member(..))
                    || reason.is_none()
                    || args["include_unavailable"] == true)
                    .then_some((v, reason))
            })
            .skip(pos.state);
        let mut incomplete = false;
        let mut rows = Vec::new();
        for (v, reason) in candidates.by_ref().take(limit as usize) {
            incomplete |= v.may_start.is_none()
                || v.description.chars().count() > description_limit
                || v.capabilities.len() > 12
                || v.capabilities.iter().any(|v| v.chars().count() > 48);
            let description = if departments.is_some() {
                routing_text(&v.description, description_limit)
            } else {
                text(&v.description, description_limit)
            };
            let mut row = json!({"id":v.id,"name":text(&v.name,80),"description":description,
                "capabilities":v.capabilities.iter().take(12).map(|s|text(s,48)).collect::<Vec<_>>(),
                "supports_expected_values":v.returns_values(),
                "capabilities_incomplete":v.capabilities.len()>12,
                "active_runs":v.active_runs,"capacity":v.max_concurrent_runs,"connected":assignment::connected(v),"waiting":assignment::wait(v),
                "last_seen_at":v.last_seen_at,
                "state":v.state,"enabled":v.enabled,"eligible":reason.is_none(),"reason":reason,
                "paused_for_questions":assignment::paused(v)});
            if matches!(view, View::Member(..)) {
                row["removed"] = json!(v.removed.is_some());
            }
            view.attach(&mut row, &v.owner);
            if let Some(departments) = &departments {
                let mut size = weight(&row);
                if size > budget && !(rows.is_empty() && departments.is_empty()) {
                    more = true;
                    break;
                }
                // A page needs one agent to make progress, so cut its text.
                while size > budget {
                    let kept = row["description"].as_str().unwrap_or_default();
                    let kept: String = kept.chars().take(kept.chars().count() / 2).collect();
                    if kept.is_empty() {
                        break;
                    }
                    row["description"] = json!(kept);
                    incomplete = true;
                    size = weight(&row);
                }
                budget = budget.saturating_sub(size);
                pos.after_agent = Some(v.id.to_string());
            }
            rows.push(row);
        }
        match view {
            View::Agent(_) => {
                more |= candidates.next().is_some();
                if departments.is_none() {
                    more |= limit_rows(&mut rows, 0);
                    pos.state += rows.len();
                    // The offset follows service order even when availability changes.
                    rows.sort_by_key(|v| (v["connected"] != true, !v["waiting"].is_null()));
                }
            }
            View::Member(..) => {
                more = pos.cursor.is_some();
            }
        }
        let mut data = json!({"agents":rows,"coordinator":view.info().coordinator,"details_incomplete":incomplete});
        if let Some(departments) = departments {
            data["departments"] = json!(departments);
            more |= !pos.departments.done;
        }
        if matches!(view, View::Member(..)) {
            use crate::services::guild::capacity::{Surface, annotate};
            Box::pin(annotate(
                state,
                view.info().id.as_str(),
                Some(&c.user_id),
                Surface::Team,
                &mut data,
            ))
            .await?;
            // Resume on the same service page before sorting for display.
            let rows = data["agents"].as_array_mut().ok_or_else(invalid)?;
            if limit_rows(rows, 0) {
                pos.cursor = page_start;
                pos.state += rows.len();
                more = true;
            } else {
                pos.state = 0;
            }
            rows.sort_by_key(|v| (v["connected"] != true, !v["waiting"].is_null()));
        }
        data
    } else {
        let detail = name == "guild_get_work";
        let whole_workspace = !detail && !closed && search.is_none() && view.involves().is_none();
        let start = (pos.state, pos.cursor.clone());
        let mut interrupted = false;
        let mut stalled = false;
        let mut as_of = None;
        let mut unranked = HashSet::new();
        let mut held = None;
        let items = if detail {
            let normalized =
                operations::Search::normalized(args["item"].as_str().ok_or_else(invalid)?);
            let key = normalized.as_str();
            let assignment = args.get("assignment_offset");
            if let Some(value) = assignment.or_else(|| args.get("result_offset")) {
                let offset = value
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(invalid)?;
                let View::Agent(a) = view else {
                    return Err(unavailable());
                };
                return Box::pin(held_page(
                    state,
                    thread,
                    &a.share,
                    a,
                    key,
                    offset,
                    assignment.is_some(),
                ))
                .await;
            }
            let w = match view {
                View::Agent(a) => {
                    if matches!(c.guild, Some(Authority::Worker(_))) {
                        let parent = contacts::held(&state.db, thread, &a.share)
                            .await?
                            .ok_or_else(invalid)?;
                        let client = a.client.during(&worker::held(&parent)?);
                        held = Some((parent, client));
                    }
                    let client = held.as_ref().map_or(&a.client, |(_, client)| client);
                    let w = client.get_work_item(&a.workspace, key).await.map_err(|e| {
                        a.directory.rejected(&e);
                        unavailable()
                    })?;
                    if w.workspace_id != a.workspace
                        || (w.id.as_str() != key && w.key != key)
                        || !Box::pin(involved(state, c, a, &w)).await?
                    {
                        return Err(unavailable());
                    }
                    w
                }
                View::Member(m, _) => {
                    let w = m.item(key).await.map_err(|_| unavailable())?;
                    if w.workspace_id != m.info().id || (w.id.as_str() != key && w.key != key) {
                        return Err(unavailable());
                    }
                    w
                }
            };
            vec![w]
        } else if let Some(q) = search {
            let mut scan = operations::Search::new(q, limit, pos.cursor.take(), view.involves())
                .map_err(|_| invalid())?;
            let mut rows = Vec::new();
            loop {
                let (page, _) = view.work(state, scan.query()).await?;
                if page.items.iter().any(|w| w.workspace_id != view.info().id) {
                    return Err(unavailable());
                }
                let again = scan
                    .advance(page.items.len(), page.next_cursor)
                    .map_err(|_| unavailable())?;
                rows.extend(page.items);
                if !again {
                    break;
                }
            }
            pos.cursor = scan.cursor();
            more = pos.cursor.is_some();
            rows
        } else if closed {
            let (all, older) = Box::pin(finished(state, &view)).await?;
            left_out = older;
            let items: Vec<_> = all
                .iter()
                .skip(pos.state)
                .take(limit as usize)
                .cloned()
                .collect();
            pos.state += items.len();
            more = pos.state < all.len();
            items
        } else {
            let mut items = Vec::new();
            // A workspace-wide answer needs evidence beyond the displayed rows.
            // Keep the five-read bound even across short or empty service pages.
            for read in 0..OPEN.len() {
                let Some(status) = OPEN.get(pos.state) else {
                    break;
                };
                let query = WorkItemQuery {
                    status: Some(*status),
                    limit: Some(if whole_workspace {
                        200
                    } else {
                        limit - items.len() as u32
                    }),
                    cursor: pos.cursor.clone(),
                    involves_id: view.involves(),
                    ..Default::default()
                };
                let (page, unknown) = match view.work(state, &query).await {
                    Ok(page) => page,
                    Err(error) => {
                        if !whole_workspace
                            || items.len() <= pos.open_offset
                            || matches!(error, AppError::AssistantTurnRequired)
                        {
                            return Err(error);
                        }
                        interrupted = true;
                        break;
                    }
                };
                if page.items.is_empty()
                    && page.next_cursor.is_some()
                    && page.next_cursor == query.cursor
                {
                    stalled = true;
                    break;
                }
                unranked.extend(unknown);
                if read == 0 {
                    as_of = page.as_of;
                } else if page.as_of != as_of {
                    as_of = None;
                }
                if page.items.len() > 200 {
                    return Err(unavailable());
                }
                for w in page.items {
                    if w.workspace_id != view.info().id
                        || &w.status != status
                        || (!whole_workspace && items.len() >= limit as usize)
                    {
                        return Err(unavailable());
                    }
                    if let Some(i) = items.iter().position(|old: &WorkItem| old.id == w.id) {
                        if w.revision.0 > items[i].revision.0 {
                            items[i] = w;
                        }
                    } else {
                        items.push(w);
                    }
                }
                pos.cursor = page.next_cursor;
                if pos.cursor.is_none() {
                    pos.state += 1;
                }
                if !whole_workspace && items.len() >= limit as usize {
                    break;
                }
            }
            more = !stalled && pos.state < OPEN.len();
            items
        };
        // A recovered read can extend the scan beyond the rows already shown.
        let scan = |end: usize| {
            let ids: Vec<_> = items[..end].iter().map(|w| (&w.id, w.revision)).collect();
            digest(&json!(ids).to_string())
        };
        if pos.open_offset > items.len()
            || (pos.open_offset > 0 && pos.open_scan.as_ref() != Some(&scan(pos.open_offset)))
        {
            return Err(AppError::ValidationError(OPEN_WORK_CHANGED.into()));
        }
        let (mut page, sources) = Box::pin(describe(
            &view,
            &items,
            held.as_ref(),
            detail,
            closed || search.is_some(),
            &state.config.frontend_url,
        ))
        .await?;
        if held.is_some()
            && let View::Agent(a) = &view
        {
            contacts::held(&state.db, thread, &a.share)
                .await?
                .ok_or_else(invalid)?;
        }
        use crate::services::guild::capacity::{Surface, annotate};
        if search.is_some() {
            page["searched"] = json!(
                "All states, title words or exact key only. Goals and results were not searched."
            );
        }
        if detail && let View::Member(m, _) = &view {
            page["items"][0]["cost"] = Box::pin(m.cost(&items[0])).await;
            page["spend_unit"] = json!(text(&view.info().spend_unit, 32));
            page["cost_note"] = json!(monthly::note(&view.info().spend_unit));
        }
        // A worker can submit its answer to everyone in the workspace.
        let viewer = c.guild.is_none().then_some(c.user_id.as_str());
        Box::pin(annotate(
            state,
            view.info().id.as_str(),
            viewer,
            Surface::Facts,
            &mut page,
        ))
        .await?;
        if !detail && !closed {
            let visible = whole_workspace && start == (0, None);
            let offset = pos.open_offset;
            let end = (offset + limit as usize).min(items.len());
            sources.annotate(
                &mut page,
                &items,
                if visible { &OPEN[..pos.state] } else { &[] },
                as_of.is_some(),
                &unranked,
                offset..end,
            );
            if interrupted || stalled {
                page["details_incomplete"] = json!(true);
            }
            let mut rows = std::mem::take(page["items"].as_array_mut().ok_or_else(invalid)?);
            limit_rows(&mut rows, weight(&page));
            let end = offset + rows.len();
            page["items"] = Value::Array(rows);
            // Recheck the entire shown prefix on recovery, even if the
            // interrupted scan had no other rows left to display.
            if interrupted || end < items.len() {
                pos.open_scan = Some(scan(end));
                (pos.state, pos.cursor) = start;
                pos.open_offset = end;
                more = true;
            } else {
                pos.open_offset = 0;
                pos.open_scan = None;
            }
        }
        page
    };
    if more {
        let bytes = serde_json::to_vec(&pos).map_err(|_| invalid())?;
        data["next_cursor"] = json!(
            URL_SAFE_NO_PAD.encode(state.encryption_keys.encrypt_record(&bytes, &ctx).await?)
        );
    }
    if left_out {
        data["older_work_left_out"] = json!(true);
    }
    data["partial"] = json!(
        more || left_out
            || data["details_incomplete"] == true
            || (name != "guild_list_agents" && view.involves().is_some())
    );
    fit(&mut data);
    Ok(data)
}

// Preserve item identity, status and pagination. The detail read
// can recover omitted notes without losing rows between page requests.
fn fit(data: &mut Value) {
    // The caller adds a trust notice before quoting the result.
    const BUDGET: usize = 10_000 - 256;
    if weight(data) <= BUDGET {
        return;
    }
    data["details_incomplete"] = json!(true);
    data["partial"] = json!(true);
    if let Some(keys) = data.get_mut("stuck_keys").and_then(Value::as_array_mut) {
        keys.truncate(25);
    }
    for keys in [
        &[
            "description",
            "capabilities",
            "goal",
            "result",
            "failure",
            "expected_values",
            "values",
        ][..],
        &["title", "asks", "dependencies", "waiting_for"][..],
        &["assigned_to", "not_before", "review"][..],
        &["belongs_to", "limits_reached"][..],
        &["availability"][..],
        &["name"][..],
    ] {
        if weight(data) <= BUDGET {
            return;
        }
        for group in ["agents", "items"] {
            if let Some(rows) = data.get_mut(group).and_then(Value::as_array_mut) {
                for row in rows {
                    if let Some(fields) = row.as_object_mut() {
                        for key in keys {
                            fields.remove(*key);
                        }
                    }
                }
            }
        }
    }
    // Keep at least the most urgent action even when its work is on another page.
    while weight(data) > BUDGET {
        let Some(entries) = data
            .get_mut("waiting_for_you")
            .and_then(Value::as_array_mut)
            .filter(|p| p.len() > 1)
        else {
            break;
        };
        entries.pop();
    }
    for max in [100, 50, 25] {
        if weight(data) <= BUDGET {
            return;
        }
        let Some(ask) = data.pointer_mut("/waiting_for_you/0") else {
            break;
        };
        inbox::shorten_question(ask, max);
    }
    // Long keys can still crowd out the first row and the question.
    if weight(data) > BUDGET
        && let Some(keys) = data.get_mut("stuck_keys")
    {
        *keys = json!([]);
    }
    if weight(data) <= BUDGET {
        return;
    }
    // If a single row still exceeds the budget, preserve each row's
    // identity and wait without changing where the cursor resumes.
    for group in ["items", "agents", "departments"] {
        for row in data
            .get_mut(group)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(fields) = row.as_object_mut() {
                fields.retain(|key, _| {
                    matches!(
                        key.as_str(),
                        "id" | "revision"
                            | "key"
                            | "status"
                            | "wait"
                            | "waiting"
                            | "eligible"
                            | "reason"
                    )
                });
            }
        }
    }
}

pub(crate) fn label(s: &str, max: usize, partial: &mut bool) -> String {
    let value = text(s, max);
    *partial |= value != s;
    value
}

pub(in crate::services::guild) fn agent_name(
    team: &Team,
    id: &AgentId,
    partial: &mut bool,
) -> Option<String> {
    let found = team.agents.iter().find(|a| a.id == *id);
    *partial |= found.is_none();
    found.map(|a| label(&a.name, 80, partial))
}

// Only the owner's private view uses "you" and actionable agent IDs.
// The coordinator can be answering another person or agent.
fn agent(team: Option<&Team>, id: &AgentId, owner: Option<&str>, partial: &mut bool) -> Value {
    let mut value = json!({"name":team.and_then(|t|agent_name(t,id,partial))});
    if owner.is_some() {
        value["agent"] = json!(id);
    }
    value
}

fn participant(
    team: Option<&Team>,
    owner: Option<&str>,
    party: &Party,
    partial: &mut bool,
) -> Value {
    match party {
        Party::Agent(id) => agent(team, id, owner, partial),
        Party::Member(id) if owner == Some(id.as_str()) => json!("you"),
        Party::Member(_) if owner.is_some() => json!("another person"),
        Party::Member(_) => json!("a person"),
    }
}

fn question(to: Value, ask: &Ask, partial: &mut bool) -> Value {
    let kind = match &ask.body {
        AskBody::Routing { .. } => "routing",
        AskBody::Review { .. } => "review",
        AskBody::Question { .. } => "question",
        AskBody::Decision { .. } => "decision",
        AskBody::Unknown => "unknown",
    };
    let mut result = json!({"kind":kind,"waiting_for":to});
    if let AskBody::Review { round, .. } = &ask.body {
        result["round"] = json!(round);
    }
    if let AskBody::Decision { reason, .. } = &ask.body {
        result["reason"] = json!(reason);
    }
    if let AskBody::Question { text: s, .. } = &ask.body {
        result["question"] = json!(label(s, 180, partial));
    }
    result
}

async fn review_approval(
    client: &Client,
    item: &WorkItem,
    asks: &[Ask],
) -> AppResult<Option<Value>> {
    let Some(round) = item.revisions_requested.checked_add(1) else {
        return Ok(None);
    };
    let mut approval = None;
    let mut rounds = HashSet::new();
    let mut reviewed = HashSet::new();
    let mut ids = HashSet::new();
    for ask in asks {
        if ask.state != AskState::Answered
            || ask.work_item_id.as_ref() != Some(&item.id)
            || !ids.insert(&ask.id)
        {
            return Ok(None);
        }
        let AskBody::Review { run_id, round: n } = &ask.body else {
            if matches!(
                ask.answer,
                Some(
                    Answer::Decision {
                        choice: Choice::Accept,
                        ..
                    } | Answer::Review { .. }
                )
            ) {
                return Ok(None);
            }
            continue;
        };
        if *n == 0
            || !rounds.insert(*n)
            || !reviewed.insert(run_id)
            || ask.answered_by.as_ref() != Some(&ask.to)
        {
            return Ok(None);
        }
        let Some(Answer::Review { verdict, .. }) = &ask.answer else {
            return Ok(None);
        };
        match verdict {
            Verdict::RequestChanges if *n < round => {}
            Verdict::Approve if *n == round => approval = Some((run_id, &ask.id)),
            _ => return Ok(None),
        }
    }
    let (Some((run_id, ask_id)), Some(fence)) = (approval, item.fence) else {
        return Ok(None);
    };
    let fields = create::text_fields(item);
    if rounds.len() != round as usize {
        return Ok(None);
    }
    let mut query = PageQuery {
        limit: Some(200),
        cursor: None,
    };
    let mut matched = false;
    let mut cursors = HashSet::new();
    for _ in 0..HISTORY_PAGES {
        let page = client
            .list_runs(&item.workspace_id, &item.id, &query)
            .await
            .map_err(|_| unavailable())?;
        if let Some(cursor) = &page.next_cursor
            && (cursor.is_empty() || !cursors.insert(cursor.clone()))
        {
            return Err(unavailable());
        }
        for run in page.items {
            if run.work_item_id != item.id || run.fence.0 > fence.0 {
                return Ok(None);
            }
            if run.fence == fence || run.id == *run_id {
                if matched
                    || run.fence != fence
                    || run.id != *run_id
                    || run.state != RunState::Submitted
                    || run.result != item.result
                {
                    return Ok(None);
                }
                matched = true;
            }
        }
        query.cursor = page.next_cursor;
        if query.cursor.is_none() {
            return Ok(matched.then(|| {
                json!({
                    "status":"verified", "run_id":run_id, "round":round,
                    "ask_id":ask_id, "text_fields":fields
                })
            }));
        }
    }
    Err(unavailable())
}

async fn describe(
    view: &View<'_>,
    items: &[WorkItem],
    held: Option<&(Run, Client)>,
    detail: bool,
    closed: bool,
    frontend: &str,
) -> AppResult<(Value, waits::Sources)> {
    let inbox = matches!(view, View::Member(..)) && !detail && !closed;
    if items.is_empty() && !inbox {
        return Ok((
            json!({"items":[],"visibility":view.visibility()}),
            waits::Sources::default(),
        ));
    }
    let query = AskQuery {
        state: Some(AskState::Open),
        work_item_id: detail.then(|| items[0].id.clone()),
        limit: Some(200),
        ..Default::default()
    };
    let check_start = match view {
        View::Member(..) => true,
        View::Agent(a) => {
            a.giver != AgentOwner::Workspace && !detail && !closed && view.involves().is_none()
        }
    };
    let page = AgentQuery {
        may_start_for: check_start.then_some(StartFor::New),
        limit: Some(200),
        ..Default::default()
    };
    let (team, asks) = view.details(&page, &query, items.is_empty()).await?;
    if team
        .as_ref()
        .is_some_and(|t| t.coordinator != view.info().coordinator)
    {
        return Err(unavailable());
    }
    let mut incomplete = asks.next_cursor.is_some()
        || (!items.is_empty()
            && team
                .as_ref()
                .is_none_or(|t| t.partial || t.next_cursor.is_some()));
    let mut rows = work_rows(
        team.as_ref(),
        &asks.items,
        items,
        Some(view.member()),
        detail,
        match view {
            View::Member(m, _) => Some((frontend, m)),
            View::Agent(_) => None,
        },
        &mut incomplete,
    );
    if items.iter().any(|w| w.holds.contains(&Hold::Limit)) {
        incomplete |= Box::pin(limit_details(
            view,
            team.as_ref(),
            items,
            &mut rows,
            frontend,
        ))
        .await;
    }
    let verify = if let Some((parent, client)) = held
        && items[0].status == Status::Completed
    {
        rows[0]["review_approval"] = json!({"status":"unverified"});
        create::completed_child(parent, &items[0]).then_some(client)
    } else {
        None
    };
    if items.iter().any(|w| {
        matches!(
            w.review,
            ReviewPolicy::Reviewer { .. } | ReviewPolicy::Leader { .. }
        )
    }) {
        let recent = AskQuery {
            state: Some(AskState::Answered),
            order: Some(EventOrder::Newest),
            ..query.clone()
        };
        match Box::pin(view.verdicts(recent, verify)).await {
            Ok(history) => {
                incomplete |= history.next_cursor.is_some();
                if let Some(client) = verify
                    && history.next_cursor.is_none()
                {
                    match Box::pin(review_approval(client, &items[0], &history.items)).await {
                        Ok(Some(approval)) => rows[0]["review_approval"] = approval,
                        Ok(None) => {}
                        Err(_) => incomplete = true,
                    }
                }
                for (w, row) in items.iter().zip(&mut rows) {
                    if !row["review"].is_object() {
                        continue;
                    }
                    if let Some((round, verdict)) = history
                        .items
                        .iter()
                        .filter_map(|ask| match (&ask.body, &ask.answer) {
                            (
                                AskBody::Review { round, .. },
                                Some(Answer::Review { verdict, .. }),
                            ) if ask.state == AskState::Answered
                                && ask.work_item_id.as_ref() == Some(&w.id) =>
                            {
                                Some((*round, verdict))
                            }
                            _ => None,
                        })
                        .max_by_key(|(round, _)| *round)
                    {
                        row["review"]["last_verdict"] = json!(verdict);
                        row["review"]["last_round"] = json!(round);
                    }
                }
            }
            Err(_) => incomplete = true,
        }
    }
    // Team snapshots identify participants but do not necessarily include
    // their owners. Join just the visible IDs against one bounded roster.
    let agents = if items.is_empty() {
        None
    } else {
        view.agents(&page).await.ok()
    };
    let sources = waits::Sources {
        stopped: view.info().stopped.is_some(),
        team,
        agents,
        asks: asks.items,
        asks_complete: asks.next_cursor.is_none(),
    };
    if let Some(page) = &sources.agents {
        if matches!(view, View::Member(..)) {
            incomplete |= page.next_cursor.is_some();
        }
        let roster: std::collections::HashMap<_, _> = page
            .items
            .iter()
            .map(|agent| (agent.id.as_str(), agent))
            .collect();
        let qualify = |actor: &mut Value| {
            if let Some(agent) = actor["agent"].as_str().and_then(|id| roster.get(id)) {
                view.attach(actor, &agent.owner);
            }
        };
        for (row, item) in rows.iter_mut().zip(items) {
            if let Some(reviewer) = row
                .get_mut("review")
                .and_then(|review| review.get_mut("reviewer"))
            {
                qualify(reviewer);
            }
            qualify(&mut row["assigned_to"]);
            if row["status"] == "queued"
                && let Some(agent) = row["assigned_to"]["agent"]
                    .as_str()
                    .and_then(|id| roster.get(id))
                && sources.availability(&agent.id).offline
            {
                row["assigned_to"]["offline"] = json!(true);
                row["assigned_to"]["last_seen_at"] = json!(agent.last_seen_at);
                // Nothing moves while the workspace is stopped, so only the fact stays.
                if item.step.is_none() && item.contract.is_none() && !sources.stopped {
                    row["availability"] = if row["unclaimed_until"].is_string() {
                        json!(
                            "The agent's computer is offline. If still unclaimed at unclaimed_until, the department lead or coordinator chooses another agent. If neither can, the person who started the work decides."
                        )
                    } else {
                        json!(crate::services::guild::assignment::OFFLINE)
                    };
                }
            }
            for ask in row["asks"].as_array_mut().into_iter().flatten() {
                qualify(&mut ask["waiting_for"]);
            }
        }
    } else if !items.is_empty() && matches!(view, View::Member(..)) {
        incomplete = true;
    }
    let mut data = json!({"items":rows,"visibility":view.visibility()});
    if inbox && let View::Member(m, _) = view {
        let mut pending = Vec::new();
        // Even an empty page may have a continuation. Keep the same
        // bounded inbox and flag incomplete details if there is more.
        let mut extra = Vec::new();
        let candidates = if !sources.asks_complete {
            let mut targeted = AskQuery {
                to_id: Some(view.member().to_owned()),
                ..query
            };
            for _ in 0..FINISHED_PAGES {
                let page = m.asks(&targeted).await.map_err(|_| unavailable())?;
                extra.extend(page.items);
                targeted.cursor = page.next_cursor;
                if targeted.cursor.is_none() || extra.len() >= 10 {
                    break;
                }
            }
            &extra
        } else {
            &sources.asks
        };
        let mut mine: Vec<_> = candidates
            .iter()
            .filter(|ask| {
                ask.state == AskState::Open
                    && matches!(&ask.to,Party::Member(id) if id.as_str()==view.member())
            })
            .collect();
        mine.sort_by_key(|ask| !matches!(ask.body, AskBody::Question { .. }));
        incomplete |= mine.len() > 10;
        for ask in mine.into_iter().take(10) {
            if let Some(row) =
                Box::pin(inbox::entry(frontend, m, ask, Some(items), &mut incomplete)).await
            {
                pending.push(row);
            } else {
                incomplete = true;
            }
        }
        data["waiting_for_you"] = json!(pending);
    }
    data["details_incomplete"] = json!(incomplete);
    Ok((data, sources))
}

// A hold can also be due to a parent or a root budget. Only name exhausted
// meters returned by Guild. One read per distinct visible department, capped.
async fn limit_details(
    view: &View<'_>,
    team: Option<&Team>,
    items: &[WorkItem],
    rows: &mut [Value],
    frontend: &str,
) -> bool {
    use guild_client::contract::ask::StopReason;
    let mut meters = std::collections::HashMap::new();
    let mut incomplete = false;
    for (item, row) in items.iter().zip(rows) {
        if !item.holds.contains(&Hold::Limit) {
            continue;
        }
        let department_id = item.department_id.clone();
        row["waiting_for_limit"] = json!(true);
        if let Some(m) = &item.used_up_limit {
            // This can be an ancestor's budget. A period snapshot alone
            // cannot identify that budget or the agent that spent it.
            let scope = match m.reason {
                StopReason::RunsPerDay | StopReason::SpendPerDay => "deployment",
                StopReason::SpendPerRoot
                | StopReason::RunsPerPeriod
                | StopReason::SpendPerPeriod => {
                    if m.agent_id.is_some() {
                        "agent"
                    } else if m.work_item_id.is_some() {
                        "work_item"
                    } else if m.department_id.is_some() {
                        "department"
                    } else {
                        "workspace"
                    }
                }
                _ => "unknown",
            };
            let mut entry = json!({"limit":m.reason,"maximum":m.limit,"scope":scope,
                "room_again":m.resets_at,"work_item":m.work_item_id,"department":m.department_id,"agent":m.agent_id});
            // Use only labels already visible in the same read. A later
            // kind of limit must not be attributed to the workspace.
            if let (Some(id), Some(team)) = (&m.agent_id, team)
                && scope == "agent"
            {
                entry["agent_name"] = json!(agent_name(team, id, &mut incomplete));
            }
            if scope == "department"
                && let Some(team) = team
                && let Some(dept) = team
                    .departments
                    .iter()
                    .find(|d| Some(&d.id) == m.department_id.as_ref())
            {
                entry["department_name"] = json!(label(&dept.name, 80, &mut incomplete));
            }
            if let Some(owner) = items
                .iter()
                .find(|w| Some(&w.id) == m.work_item_id.as_ref())
            {
                entry["work_item_key"] = json!(owner.key);
            }
            if let Some(used) = m.used {
                entry["used"] = json!(used);
            }
            if matches!(
                m.reason,
                StopReason::SpendPerPeriod | StopReason::SpendPerDay | StopReason::SpendPerRoot
            ) {
                entry["unit_millionths"] = json!(text(&view.info().spend_unit, 32));
            }
            if m.resets_at.is_none() && scope != "unknown" {
                entry["waiting_frees_room"] = json!(false);
            }
            if scope == "workspace"
                && m.reason == StopReason::RunsPerPeriod
                && matches!(view,View::Member(m,_) if m.can_manage)
            {
                entry["workspace_settings"] = json!(format!(
                    "{}/assistant/workspaces?workspace={}",
                    frontend.trim_end_matches('/'),
                    view.info().id
                ));
            }
            row["limits_reached"] = json!([entry]);
            continue;
        }
        if !meters.contains_key(&department_id) && meters.len() < 4 {
            let q = PeriodUseQuery {
                department_id: department_id.clone(),
            };
            let reading = view.period(&q).await;
            meters.insert(department_id.clone(), reading);
        }
        let Some(Some(page)) = meters.get(&department_id) else {
            incomplete = true;
            continue;
        };
        let mut limits = vec![];
        for m in page.limits.iter().filter(|m| m.used_up).take(6) {
            if m.department_id.is_some() && m.department_id != department_id {
                incomplete = true;
                continue;
            }
            let mut entry = json!({"limit":m.reason,"used":m.used,"maximum":m.limit,
                "period_seconds":m.period_seconds,"room_again":m.resets_at,
                "scope":if m.department_id.is_some() {"department"} else if matches!(m.reason,StopReason::RunsPerDay|StopReason::SpendPerDay) {"deployment"} else {"workspace"}});
            if matches!(
                m.reason,
                StopReason::SpendPerPeriod | StopReason::SpendPerDay
            ) {
                entry["unit_millionths"] = json!(text(&view.info().spend_unit, 32));
            }
            if matches!(view,View::Member(m,_) if m.can_manage)
                && m.department_id.is_none()
                && m.reason == StopReason::RunsPerPeriod
            {
                entry["workspace_settings"] = json!(format!(
                    "{}/assistant/workspaces?workspace={}",
                    frontend.trim_end_matches('/'),
                    view.info().id
                ));
            }
            limits.push(entry);
        }
        incomplete |= limits.is_empty();
        row["limits_reached"] = json!(limits);
    }
    incomplete
}

pub(in crate::services::guild) fn work_rows(
    team: Option<&Team>,
    asks: &[Ask],
    items: &[WorkItem],
    owner: Option<&str>,
    detail: bool,
    personal: Option<(&str, &delegated::WorkspaceFacts<'_>)>,
    partial: &mut bool,
) -> Vec<Value> {
    let mut rows = Vec::new();
    for w in items {
        let assigned = match &w.assignee {
            Some(Assignee::Agent(id)) => agent(team, id, owner, partial),
            Some(Assignee::Department { id, .. }) => {
                let dept = team.and_then(|t| t.departments.iter().find(|d| d.id == *id));
                *partial |= dept.is_none();
                json!({"department":dept.map(|d|label(&d.name,80,partial))})
            }
            Some(Assignee::Member(_)) => json!("a person"),
            None => Value::Null,
        };
        let open: Vec<_> = asks
            .iter()
            .filter(|q| q.state == AskState::Open && q.work_item_id.as_ref() == Some(&w.id))
            .collect();
        let waiting = match &w.waiting_for {
            Some(WaitFor::Authorization { reason, .. }) => {
                json!({"type":"authorization","reason":label(reason,200,partial)})
            }
            Some(WaitFor::Time { until }) => json!({"type":"time","until":until}),
            Some(WaitFor::Asks { ask_ids }) => {
                *partial |= ask_ids.iter().any(|id| !open.iter().any(|q| q.id == *id));
                json!("answers")
            }
            Some(WaitFor::Decision { ask_id }) => {
                *partial |= !open.iter().any(|q| q.id == *ask_id);
                json!("decision")
            }
            Some(WaitFor::Children { .. }) => json!("children"),
            Some(WaitFor::Unknown) => json!("unknown"),
            None => Value::Null,
        };
        let questions: Vec<_> = open
            .into_iter()
            .map(|q| {
                let mut row = question(participant(team, owner, &q.to, partial), q, partial);
                answers::movement(&mut row, q);
                if let Some((frontend, m)) = personal {
                    inbox::on_item(&mut row, frontend, m, q, w, partial);
                }
                row
            })
            .collect();
        let dependencies: Vec<_> = w
            .blocked_by
            .iter()
            .take(20)
            .filter_map(|id| {
                items
                    .iter()
                    .find(|v| v.id == *id)
                    .map(|v| v.key.as_str())
                    .or_else(|| owner.map(|_| id.as_str()))
            })
            .collect();
        *partial |= dependencies.len() != w.blocked_by.len();
        let mut row = json!({"key":w.key,"title":label(&w.title,180,partial),
            "status":w.status,"closed":crate::services::guild::work_over(w),"assigned_to":assigned,"holds":w.holds,"dependencies":dependencies,
            "not_before":w.not_before,"waiting_for":waiting,"asks":questions});
        if let Some(until) = &w.unclaimed_until {
            row["unclaimed_until"] = json!(until);
        }
        match &w.review {
            ReviewPolicy::None => {}
            ReviewPolicy::Unknown => row["review"] = json!("another kind of review"),
            policy => {
                let current = asks.iter().find_map(|q| match q.body {
                    AskBody::Review { round, .. }
                        if q.state == AskState::Open && q.work_item_id.as_ref() == Some(&w.id) =>
                    {
                        Some((&q.to, round))
                    }
                    _ => None,
                });
                let reviewer = match (current, policy) {
                    (Some((party, _)), _) | (_, ReviewPolicy::Reviewer { reviewer: party }) => {
                        participant(team, owner, party, partial)
                    }
                    _ => json!("department lead"),
                };
                let round = current.map(|(_, round)| round).or_else(|| {
                    (!crate::services::guild::work_over(w)
                        && !matches!(w.waiting_for, Some(WaitFor::Decision { .. })))
                    .then(|| w.revisions_requested.saturating_add(1))
                });
                row["review"] = json!({"reviewer":reviewer, "round":round, "max_revisions":w.limits.max_revisions});
            }
        }
        if owner.is_some() {
            row["id"] = json!(w.id);
            row["root"] = json!(w.root_id);
            row["parent"] = json!(w.parent_id);
            row["revision"] = json!(w.revision);
        }
        if let Some(at) = w.closed_at.filter(|_| owner.is_some() && !detail) {
            row["finished_at"] = json!(at);
            // A short answer to "what got done". The detail read has the rest.
            if let Some(s) = &w.result {
                row["result"] = json!(text(&s.summary, 300));
            }
            if let Some(f) = &w.failure {
                row["failure"] = json!(text(&f.message, 300));
            }
        }
        if detail {
            row["goal"] = json!(label(&w.goal, 1000, partial));
            if !w.expected_values.is_empty() {
                let fields = json!(w.expected_values);
                if team::workspace_credential(&fields.to_string()).is_some() {
                    *partial = true;
                } else {
                    row["expected_values"] = fields;
                }
            }
            if let Some(values) = super::super::render::result_values(w) {
                if team::workspace_credential(&values.to_string()).is_some() {
                    *partial = true;
                } else {
                    row["values"] = values.clone();
                }
            }
            row["result"] = json!(w.result.as_ref().map(|s| label(&s.summary, 2000, partial)));
            row["failure"] = json!(w.failure.as_ref().map(|f| label(&f.message, 500, partial)));
        }
        rows.push(row);
    }
    rows
}

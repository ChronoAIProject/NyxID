//! Only public labels and visible work. Never forward a directory or work DTO.
use super::*;
use crate::crypto::aes::RecordContext;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use guild_client::contract::{
    ask::{Ask, AskBody, AskQuery, AskState},
    lifecycle::Status,
    operation::EventOrder,
    runtime::AgentQuery,
    view::Team,
};
use serde::{Deserialize, Serialize};

pub(in crate::services::guild) fn text(s: &str, max: usize) -> String {
    if team::looks_secret(s) {
        return "[withheld]".into();
    }
    let mut chars = s.chars().filter(|c| !c.is_control());
    let mut result: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        result.push('…');
    }
    result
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
#[derive(Default, Serialize, Deserialize)]
struct Position {
    state: usize,
    cursor: Option<String>,
    // An older cursor belongs to the open list.
    #[serde(default)]
    finished: bool,
}

/// Read a bounded part of the history from its new end and return what finished
/// last first. The flag tells whether something was left out.
async fn finished(a: &Access) -> AppResult<(Vec<WorkItem>, bool)> {
    let history = async |status: Status| -> AppResult<(Vec<WorkItem>, bool)> {
        let mut query = WorkItemQuery {
            status: Some(status),
            order: Some(EventOrder::Newest),
            limit: Some(200),
            involves_id: (a.info.coordinator.as_ref() != Some(&a.creator))
                .then(|| a.creator.to_string()),
            ..Default::default()
        };
        let mut items: Vec<WorkItem> = Vec::new();
        for _ in 0..FINISHED_PAGES {
            let page = a
                .client
                .list_work_items(&a.workspace, &query)
                .await
                .map_err(|e| a.error(e))?;
            if page
                .items
                .iter()
                .any(|w| w.workspace_id != a.workspace || w.status != status)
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
    let query = WorkItemQuery {
        q: Some(w.key.clone()),
        involves_id: Some(a.creator.to_string()),
        limit: Some(25),
        ..Default::default()
    };
    let page = a
        .client
        .list_work_items(&a.workspace, &query)
        .await
        .map_err(|e| a.error(e))?;
    Ok(page
        .items
        .iter()
        .any(|v| v.workspace_id == a.workspace && v.id == w.id && v.revision == w.revision))
}

// The holder can read a direct blocker even without workspace-wide read
// permission. Do not fetch questions, runs or other details on that path.
async fn related_result(
    state: &AppState,
    thread: &AssistantConversation,
    share: &Share,
    a: &Access,
    key: &str,
    offset: usize,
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
    if team::looks_secret(&result.summary)
        || result
            .output
            .as_ref()
            .is_some_and(|v| team::looks_secret(&v.to_string()))
    {
        return Ok(json!({"result":"[withheld]"}));
    }
    contacts::held(&state.db, thread, share)
        .await?
        .ok_or_else(invalid)?;
    result_page(&json!(result).to_string(), offset)
}

fn result_page(text: &str, offset: usize) -> AppResult<Value> {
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
    Ok(json!({"result_json":page,"next_result_offset":next}))
}

pub(super) async fn read(
    state: &AppState,
    c: &ChatAuthority,
    thread: &AssistantConversation,
    share: &Share,
    a: &Access,
    name: &str,
    args: &Value,
) -> AppResult<Value> {
    let binding = selection(chat_of(c), a);
    let fields = ["workspace_tool_page", name, &binding];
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
            .map_err(|_| unavailable())?;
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
    let mut more = false;
    let mut left_out = false;
    let mut data = if name == "guild_list_agents" {
        use crate::services::guild::assignment;
        let work = Box::pin(a.start_for(&state.db, share, c.guild.as_ref())).await?;
        let mut agents =
            assignment::agents(&a.client, &a.workspace, work, |e| a.error(e), deferred).await?;
        agents.sort_by_key(|v| (!assignment::connected(v), assignment::wait(v).is_some()));
        let mut candidates = agents
            .iter()
            .filter_map(|v| {
                let reason = if v.id == a.creator {
                    Some("This is the assigning agent.")
                } else {
                    a.allowed(v).err().map(|r| r.message())
                };
                (reason.is_none() || args["include_unavailable"] == true).then_some((v, reason))
            })
            .skip(pos.state);
        let mut incomplete = false;
        let rows:Vec<_>=candidates.by_ref().take(limit as usize).map(|(v,reason)|{
            incomplete |= v.description.chars().count() > 200
                || v.capabilities.len() > 12
                || v.capabilities.iter().any(|v| v.chars().count() > 48);
            let mut row=json!({"id":v.id,"name":text(&v.name,80),"description":text(&v.description,200),
                "capabilities":v.capabilities.iter().take(12).map(|s|text(s,48)).collect::<Vec<_>>(),
                "supports_expected_values":v.returns_values(),
                "capabilities_incomplete":v.capabilities.len()>12,
                "active_runs":v.active_runs,"capacity":v.max_concurrent_runs,"connected":assignment::connected(v),"waiting":assignment::wait(v),
                "last_seen_at":v.last_seen_at,
                "state":v.state,"enabled":v.enabled,"eligible":reason.is_none(),"reason":reason});
            a.names.attach(&mut row, &a.giver, &v.owner);
            row
        }).collect();
        pos.state += rows.len();
        more = candidates.next().is_some();
        json!({"agents":rows,"coordinator":a.info.coordinator,"details_incomplete":incomplete})
    } else {
        let detail = name == "guild_get_work";
        let items = if detail {
            let key = args["item"].as_str().ok_or_else(invalid)?;
            if let Some(value) = args.get("result_offset") {
                let offset = value
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(invalid)?;
                return Box::pin(related_result(state, thread, share, a, key, offset)).await;
            }
            let w = a
                .client
                .get_work_item(&a.workspace, key)
                .await
                .map_err(|e| {
                    a.directory.rejected(&e);
                    unavailable()
                })?;
            if w.workspace_id != a.workspace
                || (w.id.as_str() != key && w.key != key)
                || !Box::pin(involved(state, c, a, &w)).await?
            {
                return Err(unavailable());
            }
            vec![w]
        } else if closed {
            let (all, older) = Box::pin(finished(a)).await?;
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
            while let Some(status) = OPEN.get(pos.state) {
                let query = WorkItemQuery {
                    status: Some(*status),
                    limit: Some(limit - items.len() as u32),
                    cursor: pos.cursor.take(),
                    involves_id: (a.info.coordinator.as_ref() != Some(&a.creator))
                        .then(|| a.creator.to_string()),
                    ..Default::default()
                };
                let page = a
                    .client
                    .list_work_items(&a.workspace, &query)
                    .await
                    .map_err(|e| a.error(e))?;
                for w in page.items {
                    if w.workspace_id != a.workspace
                        || &w.status != status
                        || items.len() >= limit as usize
                    {
                        return Err(unavailable());
                    }
                    if !items.iter().any(|old: &WorkItem| old.id == w.id) {
                        items.push(w);
                    }
                }
                pos.cursor = page.next_cursor;
                if pos.cursor.is_some() {
                    break;
                }
                pos.state += 1;
                if items.len() >= limit as usize {
                    break;
                }
            }
            more = pos.state < OPEN.len();
            items
        };
        let mut page = Box::pin(describe(a, share, &items, detail)).await?;
        use crate::services::guild::capacity::{Surface, annotate};
        // A worker can submit its answer to everyone in the workspace.
        let viewer = c.guild.is_none().then_some(c.user_id.as_str());
        Box::pin(annotate(
            state,
            a.workspace.as_str(),
            viewer,
            Surface::Items,
            &mut page,
        ))
        .await?;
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
            || (name != "guild_list_agents" && a.info.coordinator.as_ref() != Some(&a.creator))
    );
    fit(&mut data)?;
    Ok(data)
}

// Preserve item identity, status, assignee and pagination. The detail read
// can recover omitted notes without losing rows between page requests.
fn fit(data: &mut Value) -> AppResult<()> {
    const BUDGET: usize = MAX_BYTES - 256;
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
        &["assigned_to", "not_before"][..],
        &["belongs_to"][..],
    ] {
        if data.to_string().len() <= BUDGET {
            return Ok(());
        }
        data["details_incomplete"] = json!(true);
        data["partial"] = json!(true);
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
    if data.to_string().len() > BUDGET {
        return Err(unavailable());
    }
    Ok(())
}

pub(in crate::services::guild) fn label(s: &str, max: usize, partial: &mut bool) -> String {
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
fn agent(team: &Team, id: &AgentId, owner: Option<&Share>, partial: &mut bool) -> Value {
    let mut value = json!({"name":agent_name(team,id,partial)});
    if owner.is_some() {
        value["agent"] = json!(id);
    }
    value
}

fn question(team: &Team, owner: Option<&Share>, ask: &Ask, partial: &mut bool) -> Value {
    let to = match &ask.to {
        Party::Agent(id) => agent(team, id, owner, partial),
        Party::Member(id) if owner.is_some_and(|s| s.member_id == id.as_str()) => json!("you"),
        Party::Member(_) if owner.is_some() => json!("another person"),
        Party::Member(_) => json!("a person"),
    };
    let kind = match &ask.body {
        AskBody::Routing { .. } => "routing",
        AskBody::Review { .. } => "review",
        AskBody::Question { .. } => "question",
        AskBody::Decision { .. } => "decision",
        AskBody::Unknown => "unknown",
    };
    let mut result = json!({"kind":kind,"waiting_for":to,"pass_reason":ask.pass_reason});
    if let AskBody::Decision { reason, .. } = &ask.body {
        result["reason"] = json!(reason);
    }
    if let AskBody::Question { text: s, .. } = &ask.body {
        result["question"] = json!(label(s, 180, partial));
    }
    result
}

async fn describe(a: &Access, share: &Share, items: &[WorkItem], detail: bool) -> AppResult<Value> {
    if items.is_empty() {
        return Ok(json!({"items":[],"visibility":visibility(a)}));
    }
    let query = AskQuery {
        state: Some(AskState::Open),
        work_item_id: detail.then(|| items[0].id.clone()),
        limit: Some(200),
        ..Default::default()
    };
    let page = AgentQuery {
        limit: Some(200),
        ..Default::default()
    };
    let (team, asks) = tokio::join!(
        a.client.get_team(&a.workspace, &page),
        a.client.list_asks(&a.workspace, &query)
    );
    let team = team.map_err(|e| a.error(e))?;
    if team.coordinator != a.info.coordinator {
        return Err(unavailable());
    }
    let asks = asks.map_err(|e| a.error(e))?;
    let mut incomplete = team.partial || team.next_cursor.is_some() || asks.next_cursor.is_some();
    let mut rows = work_rows(
        &team,
        &asks.items,
        items,
        Some(share),
        detail,
        &mut incomplete,
    );
    // Team snapshots identify participants but do not necessarily include
    // their owners. Join just the visible IDs against one bounded roster.
    if let Ok(page) = a.client.list_agents(&a.workspace, &page).await {
        let owners: std::collections::HashMap<_, _> = page
            .items
            .iter()
            .map(|agent| (agent.id.as_str(), &agent.owner))
            .collect();
        let qualify = |actor: &mut Value| {
            if let Some(owner) = actor["agent"].as_str().and_then(|id| owners.get(id)) {
                a.names.attach(actor, &a.giver, owner);
            }
        };
        for row in &mut rows {
            qualify(&mut row["assigned_to"]);
            for ask in row["asks"].as_array_mut().into_iter().flatten() {
                qualify(&mut ask["waiting_for"]);
            }
        }
    }
    Ok(json!({"items":rows,"details_incomplete":incomplete,"visibility":visibility(a)}))
}

pub(in crate::services::guild) fn work_rows(
    team: &Team,
    asks: &[Ask],
    items: &[WorkItem],
    owner: Option<&Share>,
    detail: bool,
    partial: &mut bool,
) -> Vec<Value> {
    let mut rows = Vec::new();
    for w in items {
        let assigned = match &w.assignee {
            Some(Assignee::Agent(id)) => agent(team, id, owner, partial),
            Some(Assignee::Department(id)) => {
                let dept = team.departments.iter().find(|d| d.id == *id);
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
            Some(WaitFor::Children) => json!("children"),
            Some(WaitFor::Unknown) => json!("unknown"),
            None => Value::Null,
        };
        let questions: Vec<_> = open
            .into_iter()
            .map(|q| question(team, owner, q, partial))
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
            "status":w.status,"assigned_to":assigned,"holds":w.holds,"dependencies":dependencies,
            "not_before":w.not_before,"waiting_for":waiting,"asks":questions});
        if matches!(
            w.review,
            guild_client::contract::work::ReviewPolicy::Unknown
        ) {
            row["review"] = json!("another kind of review");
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
                if team::looks_secret(&fields.to_string()) {
                    *partial = true;
                } else {
                    row["expected_values"] = fields;
                }
            }
            if let Some(values) = super::super::render::result_values(w) {
                if team::looks_secret(&values.to_string()) {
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

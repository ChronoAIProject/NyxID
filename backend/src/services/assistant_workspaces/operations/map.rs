//! Project one bounded page. Remote identifiers alone never select a local conversation.
use std::collections::HashMap;

use bson::{Document, doc};
use futures::TryStreamExt;
use guild_client::contract::{
    ask::PassReason,
    common::{Leader, Page},
    event::AskKind,
    ids::{AgentId, RuntimeId, WorkspaceId},
    view::{Team, WorkTree},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{AppState, AskState, Error, PAGE_SIZE, Person, Result, parse};
use crate::models::{assistant_agent, guild_share};

pub(super) fn check_page(len: usize, next: Option<&str>, after: Option<&str>) -> Result<()> {
    if len > PAGE_SIZE || next.is_some_and(|s| s.is_empty() || s.len() > 512 || Some(s) == after) {
        return Err(Error::Unavailable);
    }
    Ok(())
}

#[derive(Deserialize)]
struct OpenAsk {
    #[serde(default)]
    id: Option<super::AskId>,
    #[serde(default)]
    pass_reason: Option<PassReason>,
    created_at: Option<super::Timestamp>,
    escalates_at: Option<super::Timestamp>,
    from: Option<super::Actor>,
    work_item_id: Option<super::WorkItemId>,
    to: super::Party,
    state: AskState,
    body: Kind,
}

#[derive(Deserialize)]
struct Kind {
    kind: AskKind,
}

pub(super) fn waits(bytes: &[u8], after: Option<&str>) -> Result<Value> {
    let page: Page<OpenAsk> = parse(bytes)?;
    check_page(page.items.len(), page.next_cursor.as_deref(), after)?;
    let rows: Vec<_> = page
        .items
        .iter()
        .filter(|a| a.state == AskState::Open)
        .filter_map(|a| {
            let item = a.work_item_id.as_ref()?;
            let mut row = json!({"item":item, "to":a.to, "kind":a.body.kind});
            if let Some(id) = &a.id {
                row["id"] = json!(id);
            }
            if let Some(reason) = a.pass_reason {
                row["pass_reason"] = json!(reason);
            }
            if let Some(value) = &a.created_at {
                row["created_at"] = json!(value);
            }
            if let Some(value) = &a.escalates_at {
                row["escalates_at"] = json!(value);
            }
            if let Some(value) = &a.from {
                row["from"] = json!(value);
            }
            Some(row)
        })
        .collect();
    Ok(json!({"items":rows, "next_cursor":page.next_cursor, "as_of":page.as_of}))
}

type Chats = HashMap<String, Value>;

// Resolve only this person's matching local shares. Neither the runtime's
// external ID nor a conversation ID supplied by another product is a link.
async fn chats<'a>(
    state: &AppState,
    person: Person,
    workspace: &WorkspaceId,
    agents: impl Iterator<Item = (&'a AgentId, &'a RuntimeId, &'a String)>,
) -> Result<Chats> {
    let Some(config) = &state.guild else {
        return Ok(Chats::new());
    };
    let ids: HashMap<_, _> = agents
        .filter(|(_, runtime, _)| runtime.as_str() == config.runtime_id)
        .map(|(id, _, external)| (id.as_str(), external.as_str()))
        .collect();
    if ids.is_empty() {
        return Ok(Chats::new());
    }
    let owner = person.user.to_string();
    let mut shares = state.db.collection::<Document>(guild_share::COLLECTION_NAME)
        .find(doc!{"workspace_id":workspace.as_str(),"runtime_id":&config.runtime_id,
            "user_id":&owner,"desired":true,"remote_id":{"$in":ids.keys().copied().collect::<Vec<_>>()}})
        .projection(doc!{"agent_id":1,"remote_id":1}).await.map_err(|_| Error::Unavailable)?;
    let mut local = HashMap::new();
    while let Some(row) = shares.try_next().await.map_err(|_| Error::Unavailable)? {
        if let (Ok(id), Ok(remote)) = (row.get_str("agent_id"), row.get_str("remote_id"))
            && ids.get(remote).copied() == Some(id)
        {
            local.insert(id.to_owned(), remote.to_owned());
        }
    }
    if local.is_empty() {
        return Ok(Chats::new());
    }
    let mut agents = state
        .db
        .collection::<Document>(assistant_agent::COLLECTION_NAME)
        .find(
            doc! {"user_id":owner,"destroyed_at":null,"kind":{"$in":["nyxbot","specialist"]},
            "_id":{"$in":local.keys().cloned().collect::<Vec<_>>()}},
        )
        .projection(doc! {"kind":1})
        .await
        .map_err(|_| Error::Unavailable)?;
    let mut result = Chats::new();
    while let Some(row) = agents.try_next().await.map_err(|_| Error::Unavailable)? {
        if let (Ok(id), Ok(kind)) = (row.get_str("_id"), row.get_str("kind"))
            && let Some(remote) = local.remove(id)
        {
            result.insert(remote, json!({"agent":id,"kind":kind}));
        }
    }
    Ok(result)
}

pub(super) async fn snapshot(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    tree: bool,
    after: Option<&str>,
    bytes: &[u8],
) -> Result<Value> {
    if tree {
        const QUESTIONS: usize = 20;
        let mut page: WorkTree = parse(bytes)?;
        check_page(page.items.len(), page.next_cursor.as_deref(), after)?;
        // The directory can also name recipients of omitted questions.
        let extra = page
            .items
            .iter()
            .map(|i| i.asks.len().saturating_sub(QUESTIONS))
            .sum::<usize>();
        if page.items.iter().any(|row| row.blocked_by.len() > 50)
            || page.outside.len() > 50 * PAGE_SIZE
            || page.agents.len() > (2 + QUESTIONS) * PAGE_SIZE + extra
        {
            return Err(Error::Unavailable);
        }
        let chats = chats(
            state,
            person,
            ws,
            page.agents
                .iter()
                .map(|a| (&a.id, &a.runtime_id, &a.external_id)),
        )
        .await?;
        let agents: Vec<_> = page
            .agents
            .iter()
            .map(|a| json!({"id":a.id,"name":a.name,"chat":chats.get(a.id.as_str())}))
            .collect();
        let items:Vec<_> = page.items.iter_mut().map(|i| {
            i.asks.sort_unstable_by(|a, b| b.id.as_str().cmp(a.id.as_str()));
            let asks:Vec<_> = i.asks.iter().take(QUESTIONS).map(|a| {
                let mut ask = json!({"id":a.id,"kind":a.kind,"to":a.to});
                if let Some(reason) = a.pass_reason {
                    ask["pass_reason"] = json!(reason);
                }
                ask
            }).collect();
            json!({"id":i.id,"title":i.title,"key":i.key,"parent_id":i.parent_id,
                "assignee":i.assignee,"department_id":i.department_id,"status":i.status,"closed":i.closed || i.status.is_terminal(),"holds":i.holds,
                "used_up_limit":i.used_up_limit.as_ref().map(super::activity::hold),
                "holder":i.last_run.as_ref().map(|r|&r.holder),"blocked_by":i.blocked_by,
                "asks":asks,"asks_left_out":i.asks.len()-asks.len(),"handoffs":i.handoffs})
        }).collect();
        let outside: Vec<_> = page
            .outside
            .iter()
            .map(|o| json!({"id":o.id,"key":o.key,"title":o.title,"status":o.status,"closed":o.closed || o.status.is_some_and(|s| s.is_terminal())}))
            .collect();
        Ok(
            json!({"root_id":page.root_id,"items":items,"agents":agents,"outside":outside,
            "partial":page.partial,"left_out":page.left_out,"as_of":page.as_of,"next_cursor":page.next_cursor}),
        )
    } else {
        let page: Team = parse(bytes)?;
        check_page(
            page.departments.len() + page.agents.len(),
            page.next_cursor.as_deref(),
            after,
        )?;
        if page.agents.iter().any(|a| {
            a.department_ids.len() > 10 || a.works_on.as_ref().is_some_and(|w| w.len() > 10)
        }) {
            return Err(Error::Unavailable);
        }
        let chats = chats(
            state,
            person,
            ws,
            page.agents
                .iter()
                .map(|a| (&a.id, &a.runtime_id, &a.external_id)),
        )
        .await?;
        let departments: Vec<_> = page
            .departments
            .iter()
            .map(|d| json!({"id":d.id,"name":d.name,"leader":crate::services::guild::team_leader(d).as_ref().and_then(|l| l.agent()),"unknown_leader":matches!(d.led_by,Some(Leader::Unknown)),"person":d.person,"has_roles":!d.roles.is_empty()}))
            .collect();
        let agents:Vec<_> = page.agents.iter().map(|a| {
            let work = a.works_on.as_ref().map(|rows|rows.iter().map(|w|json!({"id":w.work_item_id,"root_id":w.root_id,"key":w.key,"title":w.title})).collect::<Vec<_>>());
            let asks = a.asks.as_ref().map(|rows|rows.iter().map(|q|json!({"kind":q.kind,"count":q.count})).collect::<Vec<_>>());
            json!({"id":a.id,"name":a.name,"chat":chats.get(a.id.as_str()),"capabilities":a.capabilities,
                "enabled":a.enabled,"connected":a.connected,"state":a.state,"department_ids":a.department_ids,
                "offline":a.may_start.as_ref().is_some_and(|v| v.obstacles.contains(&guild_client::contract::runtime::StartObstacle::Offline)),
                "last_seen_at":a.last_seen_at,
                "department_count":a.department_count,"active_runs":a.active_runs,"work":work,"asks":asks})
        }).collect();
        Ok(
            json!({"coordinator":page.coordinator,"departments":departments,"agents":agents,
            "partial":page.partial,"as_of":page.as_of,"next_cursor":page.next_cursor}),
        )
    }
}

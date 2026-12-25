//! The only selectable destinations are server-derived edges of existing
//! work. A contact expires with the turn, share and (for a worker) fence.
use super::*;
use crate::models::guild_link::Communication;
use access::Access;
use futures::{StreamExt, TryStreamExt, stream};
use guild_client::contract::{ids::WorkItemId, runtime::AgentOwner};

#[derive(Clone)]
pub(super) struct Label {
    pub name: String,
    pub owner: Option<AgentOwner>,
    suffix: String,
}
impl Label {
    fn unnamed(name: &str) -> Self {
        Self {
            name: name.into(),
            owner: None,
            suffix: String::new(),
        }
    }
    pub fn text(&self) -> String {
        format!("{}{}", self.name, self.suffix)
    }
}

pub(super) struct Contact {
    pub edge: Communication,
    pub key: String,
    pub label: Label,
}

// The first half identifies one local relationship in this conversation.
// The second binds first use to this turn, including the held lease fence.
// Neither half is an address or authority.
fn key(thread: &AssistantConversation, share: &Share, edge: &Communication) -> AppResult<String> {
    let turn = thread.active_turn.as_ref().ok_or_else(invalid)?;
    let local = digest(&json!([thread.id, share.id, share.generation, edge]).to_string());
    let current = digest(
        &json!([
            local,
            turn.turn_id,
            turn.guild.as_ref().map(|m| (&m.run_id, m.worker_epoch))
        ])
        .to_string(),
    );
    Ok(format!("{}{}", &local[..32], &current[..32]))
}

pub(super) async fn held(
    db: &Database,
    thread: &AssistantConversation,
    share: &Share,
) -> AppResult<Option<Run>> {
    let Some(m) = thread.active_turn.as_ref().and_then(|t| t.guild.as_ref()) else {
        return Ok(None);
    };
    worker::check_turn(db, thread).await?;
    let mut filter = worker::live(&m.run_id, m.worker_epoch, m.share_generation);
    filter.extend(doc!{"workspace_id":&share.workspace_id,"user_id":&share.user_id,"agent_id":&share.agent_id,
        "conversation_id":&thread.id,"phase":"running"});
    let row = db
        .collection::<Run>(guild_run::COLLECTION_NAME)
        .find_one(filter)
        .await?
        .ok_or_else(invalid)?;
    Ok(Some(row))
}

async fn parts(
    db: &Database,
    thread: &AssistantConversation,
    share: &Share,
    run: Option<&Run>,
) -> AppResult<Vec<Link>> {
    let mut filter = doc! {"phase":"linked","communication":null,"terminal":false,"user_id":&share.user_id,
    "runtime_id":&share.runtime_id,"agent_id":&share.agent_id,"workspace_id":&share.workspace_id,
    "generation":share.generation,"conversation_id":&thread.id,"credential_id":&thread.credential_api_key_id};
    if let Some(run) = run {
        filter.insert("parent.run", &run.id);
    } else {
        filter.insert("parent", bson::Bson::Null);
    }
    let mut rows: Vec<Link> = links(db)
        .find(filter)
        .sort(doc! {"created_at":-1,"_id":1})
        .limit(limits::CONTACTS as i64)
        .await?
        .try_collect()
        .await?;
    rows.retain(|link| link.item.is_some() && access::matches(link, thread));
    Ok(rows)
}

fn part(link: &Link) -> AppResult<Communication> {
    Ok(Communication::Part {
        item: link.item.clone().ok_or_else(invalid)?,
        link: link.id.clone(),
    })
}

// For a chat approval the new turn can use the old contact only after
// consuming its exact one-use card. A worker never inherits a contact.
pub(super) async fn select(
    db: &Database,
    thread: &AssistantConversation,
    share: &Share,
    run: Option<&Run>,
    args: &Value,
    approved: bool,
) -> AppResult<Communication> {
    let selected = args["contact"].as_str().ok_or_else(invalid)?;
    if let Some(run) = run {
        let requester = Communication::Requester {
            item: run.item.clone(),
        };
        if key(thread, share, &requester)? == selected {
            return Ok(requester);
        }
        if run.parent_hash.is_some() {
            for (item, _) in run.peers.iter().take(limits::CONTACTS) {
                let edge = Communication::Neighbour { item: item.clone() };
                if key(thread, share, &edge)? == selected {
                    return Ok(edge);
                }
            }
        }
    }
    for link in parts(db, thread, share, run).await? {
        let edge = part(&link)?;
        let token = key(thread, share, &edge)?;
        if token == selected || (approved && run.is_none() && selected.starts_with(&token[..32])) {
            return Ok(edge);
        }
    }
    Err(invalid())
}

async fn requester(a: &Access, run: &Run) -> AppResult<Option<WorkItem>> {
    let held = a
        .client
        .get_work_item(&a.workspace, &run.item)
        .await
        .map_err(|e| a.error(e))?;
    if held.workspace_id != a.workspace
        || held.id.as_str() != run.item
        || held.run_id.as_ref().map(|r| r.as_str()) != run.run_id.as_deref()
        || held.fence.map(|f| f.0 as i64) != run.fence
    {
        return Err(invalid());
    }
    Ok(
        (held.parent_id.is_some() || matches!(&held.created_by,Actor::Agent(id) if *id!=a.creator))
            .then_some(held),
    )
}

// The service resolves a requester to the current parent holder. A
// missing optional label must not remove the relationship or change it.
async fn requester_label(a: &Access, held: &WorkItem) -> Option<Label> {
    let id = if let Some(parent) = &held.parent_id {
        let item = a
            .client
            .get_work_item(&a.workspace, parent.as_str())
            .await
            .ok()?;
        if item.workspace_id != a.workspace || item.id != *parent {
            return None;
        }
        let Some(Assignee::Agent(id)) = item.assignee else {
            return None;
        };
        id
    } else {
        let Actor::Agent(id) = &held.created_by else {
            return None;
        };
        id.clone()
    };
    agent_label(a, id.as_str()).await.ok()
}

async fn label(a: &Access, link: &Link) -> AppResult<Option<Label>> {
    let item = match a.read(link).await {
        Ok(w) if !w.status.is_terminal() => w,
        Ok(_) | Err(AppError::AssistantTurnRequired) => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut name = if let Some(Assignee::Agent(id)) = &item.assignee {
        if id == &a.creator {
            return Ok(None);
        }
        agent_label(a, id.as_str()).await?
    } else {
        Label::unnamed("Worker")
    };
    name.suffix = format!(" · {}", goals::facts::text(&item.key, 80));
    Ok(Some(name))
}

pub(super) async fn preview(
    db: &Database,
    thread: &AssistantConversation,
    share: &Share,
    a: &Access,
    args: &Value,
) -> AppResult<(
    String,
    Option<crate::models::assistant_message::WorkspaceAgentLabel>,
)> {
    for link in parts(db, thread, share, None).await? {
        if args["contact"] == key(thread, share, &part(&link)?)? {
            let recipient = label(a, &link).await?.ok_or_else(invalid)?;
            let prefix = "Send a message to ";
            let label = recipient
                .owner
                .as_ref()
                .and_then(|o| a.label(o, prefix, &recipient.name));
            return Ok((
                format!(
                    "{prefix}{} in {}.",
                    recipient.text(),
                    goals::facts::text(&a.info.name, 100)
                ),
                label,
            ));
        }
    }
    Err(invalid())
}

pub(super) async fn list(
    db: &Database,
    thread: &AssistantConversation,
    share: &Share,
    a: &Access,
    run: Option<&Run>,
) -> AppResult<Vec<Contact>> {
    let mut contacts = Vec::new();
    if let Some(run) = run {
        if let Some(held) = requester(a, run).await? {
            let edge = Communication::Requester {
                item: run.item.clone(),
            };
            contacts.push(Contact {
                key: key(thread, share, &edge)?,
                edge,
                label: Box::pin(requester_label(a, &held))
                    .await
                    .unwrap_or_else(|| Label::unnamed("Agent that delegated this work")),
            });
        }
        if run.parent_hash.is_some() {
            let peers: Vec<_> = stream::iter(run.peers.clone())
                .take(limits::CONTACTS)
                .map(|(item, agent)| async move {
                    let label = match agent {
                        Some(id) => agent_label(a, &id).await?,
                        None => Label::unnamed("Worker of a neighbouring part"),
                    };
                    let edge = Communication::Neighbour { item };
                    Ok::<_, AppError>(Contact {
                        key: key(thread, share, &edge)?,
                        edge,
                        label,
                    })
                })
                .buffered(4)
                .try_collect()
                .await?;
            contacts.extend(peers);
        }
    }
    let delegated: Vec<_> = stream::iter(parts(db, thread, share, run).await?)
        .map(|link| async move {
            let Some(label) = label(a, &link).await? else {
                return Ok(None);
            };
            let edge = part(&link)?;
            Ok::<_, AppError>(Some(Contact {
                key: key(thread, share, &edge)?,
                edge,
                label,
            }))
        })
        .buffered(4)
        .try_collect()
        .await?;
    contacts.extend(delegated.into_iter().flatten());
    Ok(contacts)
}

pub(super) async fn agent_label(a: &Access, id: &str) -> AppResult<Label> {
    if let Some(profile) = a.profiles.lock().unwrap().get(id) {
        return Ok(profile.clone());
    }
    let id = AgentId::try_from(id.to_owned()).map_err(|_| invalid())?;
    let agent = a
        .client
        .get_agent(&a.workspace, &id, &Default::default())
        .await
        .map_err(|e| a.error(e))?;
    if agent.id != id {
        return Err(invalid());
    }
    let profile = Label {
        name: goals::facts::text(&agent.name, 80),
        owner: Some(agent.owner),
        suffix: String::new(),
    };
    a.profiles
        .lock()
        .unwrap()
        .insert(id.to_string(), profile.clone());
    Ok(profile)
}

pub(super) async fn destination(
    db: &Database,
    a: &Access,
    row: &Link,
    run: Option<&Run>,
    edge: &Communication,
) -> AppResult<(WorkItemId, Recipient)> {
    let (item, to) = match edge {
        Communication::Requester { item } if run.is_some_and(|r| r.item == *item) => {
            if requester(a, run.ok_or_else(invalid)?).await?.is_none() {
                return Err(invalid());
            }
            (item, Recipient::Requester)
        }
        Communication::Neighbour { item }
            if run.is_some_and(|r| r.peers.iter().any(|(peer, _)| peer == item)) =>
        {
            (item, Recipient::Worker)
        }
        Communication::Part { item, link } => {
            let origin = links(db)
                .find_one(doc! {"_id":link,"phase":"linked","user_id":&row.user_id,
                "workspace_id":&row.workspace_id,"conversation_id":&row.conversation_id,
                "agent_id":&row.agent_id,"generation":row.generation,"item":item,"terminal":false})
                .await?
                .ok_or_else(invalid)?;
            let current = a.read(&origin).await?;
            if origin.parent.as_ref().map(|p| &p.run) != run.map(|r| &r.id)
                || current.status.is_terminal()
                || matches!(current.assignee, Some(Assignee::Agent(id)) if id == a.creator)
            {
                return Err(invalid());
            }
            (item, Recipient::Worker)
        }
        _ => return Err(invalid()),
    };
    Ok((
        WorkItemId::try_from(item.clone()).map_err(|_| invalid())?,
        to,
    ))
}

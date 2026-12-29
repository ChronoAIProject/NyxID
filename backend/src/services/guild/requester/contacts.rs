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
    pub title: Option<String>,
}

// For direct contacts the first half identifies a local relationship.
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

// Only a person's own turn can cross from a root conversation to work
// that NyxBot created in a separate execution thread.
fn personal(thread: &AssistantConversation) -> bool {
    thread.role == assistant_conversation::AgentRole::Orchestrator
        && thread.guild_continuation.is_none()
        && access::private(thread, false)
        && thread.active_turn.as_ref().is_some_and(|t| {
            matches!(t.origin, TurnOrigin::User | TurnOrigin::Channel) && t.events.is_empty()
        })
}

fn scope(share: &Share) -> AppResult<Document> {
    Ok(doc! {"communication":null,"user_id":&share.user_id,
    "runtime_id":&share.runtime_id,"agent_id":&share.agent_id,"workspace_id":&share.workspace_id,
    "generation":share.generation,"member_id":&share.member_id,
    "remote_id":share.remote_id.as_deref().ok_or_else(invalid)?})
}

fn chat_root(link: &Link, thread: &AssistantConversation) -> bool {
    link.owner_kind.is_person()
        && link.parent.is_none()
        && !link.source_event
        && link.item.is_some()
        && link.root == link.item
        && access::matches(link, thread)
}

fn below(child: &Link, root: &Link) -> bool {
    child.owner_kind.is_person()
        && child.root == root.item
        && child.item.is_some()
        && child.item != root.item
        && child.originator.as_deref() == Some(root.member_id.as_str())
        && child.parent.as_ref().is_some_and(|p| {
            p.origin_link.as_ref() == Some(&root.id)
                && p.depth < limits::MAX_DEPTH
                && (p.depth == 0) == (Some(&p.item) == root.item.as_ref())
        })
}

async fn parts(
    db: &Database,
    thread: &AssistantConversation,
    share: &Share,
    run: Option<&Run>,
    include_parts: bool,
) -> AppResult<Vec<Link>> {
    let mut filter = scope(share)?;
    filter.extend(doc! {"phase":"linked","terminal":false});
    let mut direct = filter.clone();
    direct
        .extend(doc! {"conversation_id":&thread.id,"credential_id":&thread.credential_api_key_id});
    if let Some(run) = run {
        direct.insert("parent.run", &run.id);
    } else {
        direct.insert("parent", bson::Bson::Null);
    }
    let mut rows: Vec<Link> = links(db)
        .find(direct)
        .sort(doc! {"created_at":-1,"_id":1})
        .limit(limits::CONTACTS as i64)
        .await?
        .try_collect()
        .await?;
    rows.retain(|link| {
        link.item.is_some()
            && link.owner_kind == share.owner_kind()
            && access::matches(link, thread)
    });
    if run.is_some() || !include_parts {
        return Ok(rows);
    }

    // The creator recorded the exact origin link while checking ancestry.
    // The item alone is insufficient to connect two private conversations.
    let roots: Vec<_> = rows
        .iter()
        .filter(|r| chat_root(r, thread))
        .map(|r| {
            doc! {"root":r.item.as_deref(),"parent.origin_link":&r.id}
        })
        .collect();
    if roots.is_empty() {
        return Ok(rows);
    }
    filter.insert("$or", roots);
    // Keep recently finished parts after the open ones solely to explain a
    // contact going stale between list, confirmation and dispatch.
    filter.remove("terminal");
    let mut children: Vec<Link> = links(db)
        .find(filter)
        .sort(doc! {"terminal":1,"created_at":-1,"_id":1})
        .limit(limits::CONTACTS as i64)
        .await?
        .try_collect()
        .await?;
    children.retain(|child| {
        rows.iter()
            .any(|root| chat_root(root, thread) && below(child, root))
    });
    let ended = children.split_off(children.partition_point(|child| !child.terminal));
    // Before delegation, guidance belongs to the goal itself. Never use
    // that address as a substitute for a selected worker.
    rows.retain(|root| {
        root.target != root.remote_id
            || (chat_root(root, thread) && !children.iter().any(|c| below(c, root)))
    });
    children.extend(rows);
    children.truncate(limits::CONTACTS);
    children.extend(ended);
    Ok(children)
}

fn extended(link: &Link, thread: &AssistantConversation) -> bool {
    personal(thread)
        && (link.parent.is_some() || (chat_root(link, thread) && link.target == link.remote_id))
}

fn part(link: &Link, assignment: Option<String>) -> AppResult<Communication> {
    Ok(Communication::Part {
        item: link.item.clone().ok_or_else(invalid)?,
        link: link.id.clone(),
        assignment,
    })
}

fn assignment(item: &WorkItem, active: bool) -> String {
    let run = item.run_id.as_ref().filter(|_| active);
    digest(&json!([item.id, item.assignee, run]).to_string())[..20].to_owned()
}

// Keep the 64-hex contact shape. A local prefix finds candidates without
// looking up every worker on send. The turn comparison covers the assignment.
// Both preview and dispatch independently compare it to the live item.
fn bound_key(
    thread: &AssistantConversation,
    share: &Share,
    link: &Link,
    stamp: &str,
) -> AppResult<String> {
    let local = key(thread, share, &part(link, None)?)?;
    let turn = digest(&json!([local, stamp]).to_string());
    Ok(format!("{}{stamp}{}", &local[..24], &turn[..20]))
}

fn selected_part(
    thread: &AssistantConversation,
    share: &Share,
    link: &Link,
    selected: &str,
    approved: bool,
) -> AppResult<Option<Communication>> {
    let edge = part(link, None)?;
    let token = key(thread, share, &edge)?;
    if extended(link, thread) {
        let stamp = selected.get(24..44).ok_or_else(unavailable)?;
        if selected.starts_with(&token[..24])
            && (approved || selected == bound_key(thread, share, link, stamp)?)
        {
            if link.terminal {
                return Err(AppError::ValidationError(ENDED.into()));
            }
            return Ok(Some(part(link, Some(stamp.to_owned()))?));
        }
        return Ok(None);
    }
    Ok((token == selected || (approved && selected.starts_with(&token[..32]))).then_some(edge))
}

pub(super) const ENDED: &str =
    "The selected run has ended. Offer to start the work again with the new instruction.";
fn unavailable() -> AppError {
    AppError::ValidationError("Use a current contact from nyxid__guild_list_contacts for this work in this chat. If the run ended, offer to start it again with the new instruction.".into())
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
    let selected = args["contact"].as_str().ok_or_else(unavailable)?;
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
    for link in Box::pin(parts(db, thread, share, run, personal(thread))).await? {
        if let Some(edge) =
            selected_part(thread, share, &link, selected, approved && run.is_none())?
        {
            return Ok(edge);
        }
    }
    Err(unavailable())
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
    let Actor::Agent(id) = &held.created_by else {
        return None;
    };
    agent_label(a, id.as_str()).await.ok()
}

async fn label(
    a: &Access,
    link: &Link,
    item: &WorkItem,
    extended: bool,
) -> AppResult<Option<Label>> {
    let mut name = if let Some(Assignee::Agent(id)) = &item.assignee {
        if id == &a.creator && (!extended || link.parent.is_some()) {
            return Ok(None);
        }
        agent_label(a, id.as_str()).await?
    } else if extended {
        return Ok(None);
    } else {
        Label::unnamed("Worker")
    };
    name.suffix = format!(" · {}", goals::facts::text(&item.key, 80));
    Ok(Some(name))
}

fn check_assignment(item: &WorkItem, stamp: Option<&str>) -> AppResult<()> {
    // A queued goal can be claimed by the same assignee between list
    // and send. A contact for a live run cannot move to its successor.
    if crate::services::guild::work_over(item)
        || stamp.is_some_and(|s| s != assignment(item, true) && s != assignment(item, false))
    {
        return Err(AppError::ValidationError(ENDED.into()));
    }
    Ok(())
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
    let selected = args["contact"].as_str().ok_or_else(unavailable)?;
    for link in Box::pin(parts(db, thread, share, None, personal(thread))).await? {
        if let Some(Communication::Part { assignment, .. }) =
            selected_part(thread, share, &link, selected, false)?
        {
            let item = a.read(&link).await?;
            check_assignment(&item, assignment.as_deref())?;
            let recipient = label(a, &link, &item, assignment.is_some())
                .await?
                .ok_or_else(|| AppError::ValidationError("There is no agent to message for that assignment. Check its current assignee.".into()))?;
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
    Err(unavailable())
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
                title: None,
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
                        title: None,
                        label,
                    })
                })
                .buffered(4)
                .try_collect()
                .await?;
            contacts.extend(peers);
        }
    }
    let delegated: Vec<_> =
        stream::iter(Box::pin(parts(db, thread, share, run, personal(thread))).await?)
            .filter(|link| std::future::ready(!link.terminal))
            .map(|link| async move {
                let item = match a.read(&link).await {
                    Ok(w) if !crate::services::guild::work_over(&w) => w,
                    Ok(_) | Err(AppError::AssistantTurnRequired) => return Ok(None),
                    Err(e) => return Err(e),
                };
                let bound = extended(&link, thread);
                let Some(label) = label(a, &link, &item, bound).await? else {
                    return Ok(None);
                };
                let edge = part(&link, None)?;
                let key = if bound {
                    bound_key(thread, share, &link, &assignment(&item, true))?
                } else {
                    key(thread, share, &edge)?
                };
                Ok::<_, AppError>(Some(Contact {
                    key,
                    edge,
                    label,
                    title: bound.then(|| goals::facts::text(&item.title, 120)),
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
    thread: &AssistantConversation,
    run: Option<&Run>,
    edge: &Communication,
) -> AppResult<(WorkItemId, Recipient)> {
    let (item, to) = match edge {
        Communication::Requester { item } if run.is_some_and(|r| r.item == *item) => {
            if !row.dispatched && requester(a, run.ok_or_else(invalid)?).await?.is_none() {
                return Err(invalid());
            }
            (item, Recipient::Requester)
        }
        Communication::Neighbour { item }
            if run.is_some_and(|r| r.peers.iter().any(|(peer, _)| peer == item)) =>
        {
            (item, Recipient::Worker)
        }
        Communication::Part {
            item,
            link,
            assignment,
        } => {
            let bound = assignment.is_some();
            if bound
                && (row.source_event
                    || run.is_some()
                    || !row.owner_kind.is_person()
                    || thread.role != assistant_conversation::AgentRole::Orchestrator)
            {
                return Err(invalid());
            }
            // The sender was fenced on the person's turn. Retries may
            // outlive it. Resolve the same local relationship again.
            let origin = Box::pin(parts(db, thread, &a.share, run, bound))
                .await?
                .into_iter()
                .find(|l| !l.terminal && l.id == *link && l.item.as_ref() == Some(item))
                .ok_or_else(|| AppError::ValidationError(ENDED.into()))?;
            if !row.dispatched || bound {
                let current = a.read(&origin).await?;
                check_assignment(&current, assignment.as_deref())?;
                if matches!(current.assignee, Some(Assignee::Agent(ref id)) if *id == a.creator)
                    && !(bound && origin.parent.is_none() && origin.target == origin.remote_id)
                {
                    return Err(invalid());
                }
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

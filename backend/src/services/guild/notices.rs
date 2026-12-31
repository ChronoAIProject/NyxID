//! Personal Guild asks. Neither the runtime event stream nor an agent's
//! share proves who may read an ask. Only the current member can do so.
mod chat;
pub(crate) use chat::{Destination, Post, Transport};
mod discovery;
#[cfg(test)]
mod tests;

use super::{directory::Directory, owners, registration, requester, worker};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_notification::{
            AssistantNotification as Row, NotificationSource, SourceType, WorkspaceAsk,
        },
        guild_share,
        nyxbot_channel::NoticeLanguage,
        user,
    },
    services::{
        assistant_notification_service as feed,
        assistant_service_execution::COLLECTION,
        assistant_settings_service as settings, assistant_team_service as team,
        assistant_workspaces::operations::{Error, delegated::AskReader},
        erasure_admission, feature_flag_service as flags, transaction_service,
    },
};
use bson::{DateTime, Document, doc};
use chrono::{TimeDelta, Utc};
use futures::{StreamExt, TryStreamExt, stream};
use guild_client::contract::{
    ask::{Ask, AskBody, AskState},
    common::{Actor, PageQuery, Party},
    ids::{AgentId, AskId, MemberId, RuntimeId, WorkItemId, WorkspaceId},
    org::{Lifecycle, Role, Workspace},
    runtime::{Agent, AgentOwner, AgentState, Scope},
};
use mongodb::{Database, IndexModel, options::IndexOptions};
use std::{
    collections::{BTreeMap, HashMap},
    time::Duration,
};
use uuid::Uuid;

pub(crate) const READINESS: &str = "assistant:workspace-ask-notices-v1";
const SOURCE: &str = "workspace_ask";
const BATCH: i64 = 64;

fn unavailable() -> AppError {
    AppError::Internal("Workspace notice deferred".into())
}

fn key(value: &str) -> String {
    Uuid::new_v5(
        &Uuid::NAMESPACE_URL,
        format!("nyxid:workspace-ask:{value}").as_bytes(),
    )
    .to_string()
}

pub(crate) fn open_filter() -> Document {
    doc! {"source.type": SOURCE, "resolved_at": null}
}

pub(crate) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    let index = |keys| {
        IndexModel::builder()
            .keys(keys)
            .options(
                IndexOptions::builder()
                    .partial_filter_expression(doc! {"source.type":SOURCE})
                    .build(),
            )
            .build()
    };
    db.collection::<Document>(COLLECTION)
        .create_indexes([
            index(doc! {"user_id":1,"resolved_at":1,"updated_at":-1,"_id":-1}),
            index(doc! {"resolved_at":1,"check_at":1,"_id":1}),
            index(doc! {"push.state":1,"created_at":1}),
            index(doc! {"user_id":1,"source.id":1,"source.workspace_ask.ask":1}),
            index(doc! {"user_id":1,"source.id":1,"resolved_at":1,"chat_due":1}),
            index(doc! {"resolved_at":1,"chat_due":1,"_id":1}),
            IndexModel::builder()
                .keys(doc! {"pending_at":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! {"kind":"workspace_ask_chat"})
                        .build(),
                )
                .build(),
        ])
        .await?;
    Ok(())
}

pub(crate) async fn enabled(db: &Database, user: &str) -> AppResult<bool> {
    if Uuid::parse_str(user).is_err() {
        return Ok(false);
    }
    let required = [
        feed::FLAG_KEY,
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        flags::ASSISTANT_GUILD_FLAG_KEY,
        flags::WORKSPACES_FLAG_KEY,
    ];
    if !flags::personal_batch(db, &[user], &required)
        .await?
        .contains(user)
    {
        return Ok(false);
    }
    Ok(db
        .collection::<user::User>(user::COLLECTION_NAME)
        .find_one(doc! {"_id":user,"is_active":true,"platform_personal_deleting":{"$ne":true}})
        .await?
        .is_some_and(|u| u.user_type.is_person()))
}

async fn close(db: &Database, mut filter: Document) -> AppResult<()> {
    filter.extend(open_filter());
    db.collection::<Document>(COLLECTION)
        .update_many(
            filter,
            doc! {
                "$set":{"unread":false,"resolution":"closed","resolved_at":DateTime::now()},
                "$unset":{"chat_due":1,"chat_try":1,"chat_cutoffs":1,"check_at":1}
            },
        )
        .await?;
    Ok(())
}

// Do not turn a successful remote answer into a failed request if this
// optimization fails. Live joins and the sweep independently repair the row.
pub(crate) async fn answered(db: &Database, user: &str, workspace: &WorkspaceId, ask: &AskId) {
    let filter = doc! {
        "user_id":user, "source.id":workspace.as_str(), "source.workspace_ask.ask":ask.as_str()
    };
    if close(db, filter).await.is_err() {
        tracing::warn!("Workspace notice closure deferred");
    }
}

pub(crate) async fn ready(state: &AppState) -> AppResult<bool> {
    Ok(state.guild.is_some()
        && state.workspaces.is_some()
        && registration::capability_ready(&state.db, READINESS).await?)
}

pub(crate) async fn tick(state: &AppState, posts: &dyn Transport) -> AppResult<()> {
    if !ready(state).await? {
        return Ok(());
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(25);
    feed::with_worker_lease(
        &state.db,
        "workspace_asks",
        Duration::from_secs(25),
        Box::pin(pass(state, posts, deadline)),
    )
    .await
}

async fn pass(
    state: &AppState,
    posts: &dyn Transport,
    deadline: tokio::time::Instant,
) -> AppResult<()> {
    let dir = Directory::connect(state).await.map_err(|_| unavailable())?;
    let (discovery, refresh, send) = tokio::join!(
        Box::pin(discovery::scan(state, &dir)),
        Box::pin(refresh(state, &dir)),
        Box::pin(chat::sweep_until(state, &dir, posts, deadline)),
    );
    discovery.and(refresh).and(send)
}

async fn refresh(state: &AppState, dir: &Directory) -> AppResult<()> {
    let db = &state.db;
    let mut filter = open_filter();
    filter.insert("check_at", doc! {"$lte":DateTime::now()});
    let rows: Vec<Row> = db
        .collection(COLLECTION)
        .find(filter)
        .sort(doc! {"check_at":1,"_id":1})
        .limit(BATCH)
        .await?
        .try_collect()
        .await?;
    if rows.is_empty() {
        return Ok(());
    }
    // Rotate even when one workspace or a single subject is unavailable.
    db.collection::<Document>(COLLECTION)
        .update_many(
            doc! {"_id":{"$in":rows.iter().map(|r|&r.id).collect::<Vec<_>>()},"resolved_at":null},
            doc! {"$set":{"check_at":DateTime::from_chrono(Utc::now()+TimeDelta::seconds(12))}},
        )
        .await?;
    // Refresh retains one reader and one in-flight check per workspace.
    join(state, dir, &rows, 1).await?;
    Ok(())
}

// A live source can be hidden by a transient failure. Only a positive
// refusal, a current different recipient or a terminal state closes it.
fn read<T>(value: Result<T, Error>) -> AppResult<Option<T>> {
    match value {
        Ok(v) => Ok(Some(v)),
        Err(Error::Missing | Error::Refused) => Ok(None),
        Err(_) => Err(unavailable()),
    }
}

async fn workspace(dir: &Directory, id: &WorkspaceId) -> AppResult<Option<Workspace>> {
    match dir.client.get_workspace(id).await {
        Ok(ws) if ws.id == *id => {
            Ok((ws.state == Lifecycle::Active && ws.stopped.is_none()).then_some(ws))
        }
        Err(e) if worker::denied(&e) => Ok(None),
        Err(e) => {
            dir.rejected(&e);
            Err(unavailable())
        }
        _ => Err(unavailable()),
    }
}

async fn agent(dir: &Directory, ws: &WorkspaceId, id: &AgentId) -> AppResult<Option<Agent>> {
    match dir.client.get_agent(ws, id, &Default::default()).await {
        Ok(a) if a.id == *id => Ok((matches!(a.state, AgentState::Active | AgentState::Paused)
            && a.removed.is_none())
        .then_some(a)),
        Err(e) if worker::denied(&e) => Ok(None),
        Err(e) => {
            dir.rejected(&e);
            Err(unavailable())
        }
        _ => Err(unavailable()),
    }
}

// No Debug or Serialize. These fields live only during an authorized read.
pub(crate) struct Preview {
    pub sender: String,
    pub sender_fallback: bool,
    pub title_fallback: bool,
    pub title: String,
    pub question: String,
    pub url: String,
    pub kind: &'static str,
    shortened: bool,
    root: Option<String>,
}

fn addressed(ask: &Ask, member: &MemberId) -> bool {
    ask.state == AskState::Open
        && ask.answered_at.is_none()
        && ask.answer.is_none()
        && matches!(&ask.to, Party::Member(id) if id==member)
        && !matches!(ask.body, AskBody::Unknown)
        && (ask.work_item_id.is_some() || matches!(ask.body, AskBody::Question { .. }))
        && ask
            .escalates_at
            .is_none_or(|at| at.0.as_millisecond() > Utc::now().timestamp_millis())
}

struct Audience<'a> {
    state: &'a AppState,
    dir: &'a Directory,
    ws: Workspace,
    reader: AskReader<'a>,
    member: MemberId,
    user: &'a str,
}

impl<'a> Audience<'a> {
    async fn open(
        state: &'a AppState,
        dir: &'a Directory,
        user: &'a str,
        ws: &str,
        source: &WorkspaceAsk,
    ) -> AppResult<Option<Self>> {
        if state
            .guild
            .as_ref()
            .is_none_or(|cfg| cfg.runtime_id != source.runtime)
        {
            return Ok(None);
        }
        let id = WorkspaceId::try_from(ws.to_owned()).map_err(|_| unavailable())?;
        let member = MemberId::try_from(source.member.clone()).map_err(|_| unavailable())?;
        let Some(ws) = workspace(dir, &id).await? else {
            return Ok(None);
        };
        let Some(reader) = read(AskReader::open(state, user, &id, &member).await)? else {
            return Ok(None);
        };
        Ok(Some(Self {
            state,
            dir,
            ws,
            reader,
            member,
            user,
        }))
    }

    // A remote id alone must never select a local agent. Check its exact
    // publication, generation and live local owner, including withdrawals.
    async fn published(&self, a: &Agent) -> AppResult<bool> {
        let db = &self.state.db;
        let mut filter = doc! {"workspace_id":self.ws.id.as_str(),"runtime_id":a.runtime_id.as_str(),
        "remote_id":a.id.as_str(),"agent_id":&a.external_id,"desired":true,
        "status":{"$in":["active","disabled","pending","retrying"]}};
        match &a.owner {
            AgentOwner::Member(m) => {
                filter.extend(doc! {"member_id":m.as_str(),"organization":null})
            }
            AgentOwner::Workspace => {
                let guild_client::contract::org::Owner::Organization(org) = &self.ws.owner else {
                    return Ok(false);
                };
                filter.extend(doc! {
                    "user_id":org, "organization.requires_confirmation":false,"member_id":"",
                    "organization.publication_id":{"$type":"string"},
                });
            }
        }
        let Some(share) = db
            .collection::<Document>(guild_share::COLLECTION_NAME)
            .find_one(filter)
            .projection(doc! {"user_id":1,"status":1,"generation":1,"observed_generation":1,
                "ended_generation":1,"may_be_live":1,"organization.publication_id":1,"observed_publication":1})
            .await?
        else {
            return Ok(false);
        };
        if matches!(share.get_str("status"), Ok("pending" | "retrying")) {
            return Err(unavailable());
        }
        let observed = match &a.owner {
            AgentOwner::Member(_) => {
                share.get("generation").is_some()
                    && share.get("generation") == share.get("observed_generation")
                    && share.get("generation") != share.get("ended_generation")
            }
            AgentOwner::Workspace => share
                .get_document("organization")
                .and_then(|o| o.get_str("publication_id"))
                .is_ok_and(|id| {
                    !id.is_empty() && share.get_str("observed_publication").ok() == Some(id)
                }),
        };
        if !observed || !share.get_bool("may_be_live").unwrap_or(false) {
            return Ok(false);
        }
        let owner = share.get_str("user_id").map_err(|_| unavailable())?;
        if a.owner == AgentOwner::Member(self.member.clone()) && owner != self.user {
            return Ok(false);
        }
        Ok(db
            .collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
            .find_one(doc! {"_id":&a.external_id,"user_id":owner,"destroyed_at":null})
            .projection(doc! {"_id":1})
            .await?
            .is_some())
    }

    async fn preview(&self, source: &WorkspaceAsk) -> AppResult<Option<Preview>> {
        let id = AskId::try_from(source.ask.clone()).map_err(|_| unavailable())?;
        let Some(ask) = read(self.reader.ask(&id).await)? else {
            return Ok(None);
        };
        if ask.id != id || ask.work_item_id.as_ref().map(|i| i.as_str()) != source.item.as_deref() {
            return Err(unavailable());
        }
        let revision = i64::try_from(ask.revision.0).map_err(|_| unavailable())?;
        if revision < source.revision {
            // A stale remote read cannot close a newer local receipt.
            return Err(unavailable());
        }
        if revision > source.revision || !addressed(&ask, &self.member) {
            return Ok(None);
        }
        let name = owners::plain(&self.ws.name);
        let title_fallback = name.is_none();
        let mut title = name.unwrap_or_else(|| "Workspace".into());
        let mut root = None;
        if let Some(item) = &ask.work_item_id {
            let Some(work) = read(self.reader.item(item).await)? else {
                return Ok(None);
            };
            if work.id != *item || work.workspace_id != self.ws.id {
                return Err(unavailable());
            }
            if super::work_over(&work) {
                return Ok(None);
            }
            root = Some(work.root_id.to_string());
            for text in [&work.key, &work.title] {
                if let Some(name) = owners::plain(text) {
                    title.push_str(" · ");
                    title.push_str(&name);
                }
            }
        }
        let sender = match &ask.from {
            Actor::Agent(id) => {
                let Some(a) = agent(self.dir, &self.ws.id, id).await? else {
                    return Ok(None);
                };
                if a.runtime_id.as_str() == source.runtime && !self.published(&a).await? {
                    return Ok(None);
                }
                owners::plain(&a.name)
            }
            Actor::Member(id) => {
                let page = self
                    .dir
                    .client
                    .list_members(
                        &self.ws.id,
                        &PageQuery {
                            limit: Some(200),
                            cursor: None,
                        },
                    )
                    .await
                    .map_err(|_| unavailable())?;
                page.items
                    .iter()
                    .find(|m| m.id == *id && m.active)
                    .and_then(|m| owners::plain(&m.display_name))
            }
            _ => None,
        };
        let sender_fallback = sender.is_none();
        let sender = sender.unwrap_or_else(|| match ask.from {
            Actor::Agent(_) => "A workspace agent".into(),
            Actor::Member(_) => owners::MEMBER_SPEAKER.into(),
            _ => "The workspace".into(),
        });
        let (kind, raw) = match &ask.body {
            AskBody::Question { text, .. } => ("question", text.as_str()),
            AskBody::Review { .. } => ("review", "Review the result"),
            AskBody::Routing { .. } => ("routing", "Choose a worker"),
            AskBody::Decision { detail, .. } => {
                match detail.as_deref().filter(|v| !v.trim().is_empty()) {
                    Some(detail) => ("detail", detail),
                    None => ("decision", "Decision needed"),
                }
            }
            AskBody::Unknown => return Ok(None),
        };
        let mut shortened = false;
        let question = requester::goals::label(&super::one_line(raw), 180, &mut shortened);
        let url = requester::goals::inbox::link(
            &self.state.config.frontend_url,
            &self.ws.id,
            ask.work_item_id.as_ref(),
            &id,
        );
        Ok(Some(Preview {
            title_fallback,
            sender_fallback,
            title,
            question,
            sender,
            url,
            kind,
            shortened,
            root,
        }))
    }
}

// One membership check per workspace batch. A missing result means
// temporary unavailability. An explicit None means confirmed closure.
pub(crate) fn push_previews<'a>(
    state: &'a AppState,
    rows: &'a [Row],
    until: tokio::time::Instant,
) -> futures::stream::BoxStream<'a, (usize, Option<Preview>)> {
    use tokio::time::timeout_at;
    Box::pin(async_stream::stream! {
        let first = &rows[0];
        let Some(source) = first.source.workspace_ask.as_ref() else { return };
        if !matches!(timeout_at(until, ready(state)).await, Ok(Ok(true))) {
            return;
        }
        let Ok(Ok(dir)) = timeout_at(until, Directory::connect(state)).await else { return };
        let access = Audience::open(state, &dir, &first.user_id, &first.source.id, source);
        let Ok(Ok(access)) = timeout_at(until, access).await else { return };
        let jobs = rows.iter().enumerate().map(|(index, row)| {
            let access = access.as_ref();
            async move {
                let reference = row.source.workspace_ask.as_ref()?;
                if row.user_id != first.user_id || row.source.id != first.source.id
                    || reference.runtime != source.runtime || reference.member != source.member {
                    return None;
                }
                let view = match access {
                    Some(a) => a.preview(reference).await.ok()?,
                    None => None,
                };
                Some((index, view))
            }
        }).collect::<Vec<_>>();
        let mut reads = stream::iter(jobs).buffer_unordered(4);
        let mut closed = Vec::new();
        while let Ok(Some(result)) = timeout_at(until, reads.next()).await {
            match result {
                Some((i, Some(view))) => yield (i, Some(view)),
                Some((i, None)) => closed.push(i),
                None => {}
            }
        }
        if !closed.is_empty() {
            let ids = closed.iter().map(|&i| &rows[i].id).collect::<Vec<_>>();
            if close(&state.db, doc! {"_id":{"$in":ids},"user_id":&first.user_id}).await.is_ok() {
                for i in closed { yield (i, None); }
            }
        }
    })
}

const PREVIEW_BATCH: usize = 8;

// A missing entry means a temporary failure. An explicit None means
// confirmed closure.
async fn visible(
    state: &AppState,
    dir: &Directory,
    rows: &[&Row],
    concurrency: usize,
) -> AppResult<HashMap<String, Option<Preview>>> {
    use crate::services::assistant_workspaces::operations::delegated::TTL;
    use tokio::time::{Instant, timeout_at};
    let mut result = HashMap::new();
    let first = rows[0];
    let source = first
        .source
        .workspace_ask
        .as_ref()
        .ok_or_else(unavailable)?;
    // Expiration uses whole seconds. Allow for rounding down at issue time.
    let until = Instant::now() + Duration::from_secs((TTL - 1) as u64);
    let open = Audience::open(state, dir, &first.user_id, &first.source.id, source);
    let Ok(Ok(audience)) = timeout_at(until, open).await else {
        return Ok(result);
    };
    let jobs = rows
        .iter()
        .map(|row| {
            let audience = audience.as_ref();
            async move {
                let view = match audience {
                    Some(a) => a.preview(row.source.workspace_ask.as_ref()?).await.ok()?,
                    None => None,
                };
                Some((&row.id, view))
            }
        })
        .collect::<Vec<_>>();
    let mut reads = stream::iter(jobs).buffer_unordered(concurrency);
    let mut closed = Vec::new();
    while let Ok(Some(item)) = timeout_at(until, reads.next()).await {
        let Some((id, view)) = item else { continue };
        if view.is_none() {
            closed.push(id);
        }
        result.insert(id.clone(), view);
    }
    drop(reads);
    if !closed.is_empty() {
        close(
            &state.db,
            doc! {"_id":{"$in":closed},"user_id":&first.user_id},
        )
        .await?;
    }
    Ok(result)
}

async fn join(
    state: &AppState,
    dir: &Directory,
    rows: &[Row],
    concurrency: usize,
) -> AppResult<HashMap<String, Option<Preview>>> {
    let mut groups = BTreeMap::new();
    for row in rows {
        if row.source.source_type == SourceType::WorkspaceAsk
            && row.resolved_at.is_none()
            && let Some(r) = &row.source.workspace_ask
        {
            groups
                .entry((&row.user_id, &row.source.id, &r.runtime, &r.member))
                .or_insert_with(Vec::new)
                .push(row);
        }
    }
    let jobs = groups
        .into_values()
        .map(|group| async move { Box::pin(visible(state, dir, &group, concurrency)).await })
        .collect::<Vec<_>>();
    let mut reads = stream::iter(jobs).buffer_unordered(4);
    let mut result = HashMap::new();
    while let Some(batch) = reads.next().await {
        result.extend(batch?);
    }
    Ok(result)
}

pub(crate) async fn previews(
    state: &AppState,
    user: &str,
    rows: &[Row],
) -> AppResult<HashMap<String, Preview>> {
    if !rows
        .iter()
        .any(|r| r.source.source_type == SourceType::WorkspaceAsk)
        || rows.iter().any(|r| r.user_id != user)
        || !ready(state).await?
    {
        return Ok(HashMap::new());
    }
    let mut views = HashMap::new();
    if let Ok(dir) = Directory::connect(state).await {
        // Split before grouping so the cap covers all workspaces and
        // each group opens a fresh reader for at most eight previews.
        for batch in rows.chunks(PREVIEW_BATCH) {
            views.extend(Box::pin(join(state, &dir, batch, PREVIEW_BATCH)).await?);
        }
    }
    let mut result = HashMap::new();
    let mut checked = false;
    for row in rows {
        let Some(reference) = &row.source.workspace_ask else {
            continue;
        };
        if row.source.source_type != SourceType::WorkspaceAsk
            || row.resolved_at.is_some()
            || state
                .guild
                .as_ref()
                .is_none_or(|cfg| cfg.runtime_id != reference.runtime)
        {
            continue;
        }
        let view = match views.remove(&row.id) {
            Some(Some(view)) => view,
            Some(None) => continue,
            None => {
                // A failed directory connection may precede the reader's
                // access check. Never return workspace content on failure.
                if !checked && !enabled(&state.db, user).await? {
                    return Ok(HashMap::new());
                }
                checked = true;
                unavailable_preview(state, row, reference)?
            }
        };
        result.insert(row.id.clone(), view);
    }
    Ok(result)
}

fn unavailable_preview(
    state: &AppState,
    row: &Row,
    reference: &WorkspaceAsk,
) -> AppResult<Preview> {
    let workspace = WorkspaceId::try_from(row.source.id.clone()).map_err(|_| unavailable())?;
    let item = reference
        .item
        .clone()
        .map(WorkItemId::try_from)
        .transpose()
        .map_err(|_| unavailable())?;
    let ask = AskId::try_from(reference.ask.clone()).map_err(|_| unavailable())?;
    Ok(Preview {
        title: "Workspace".into(),
        title_fallback: true,
        sender: "The workspace".into(),
        sender_fallback: true,
        kind: "unavailable",
        question: "Workspace details unavailable".into(),
        url: requester::goals::inbox::link(
            &state.config.frontend_url,
            &workspace,
            item.as_ref(),
            &ask,
        ),
        root: None,
        shortened: false,
    })
}

pub(crate) async fn counts(state: &AppState, user: &str) -> AppResult<BTreeMap<String, i64>> {
    let mut counts = BTreeMap::new();
    if state.workspaces.is_none() {
        return Ok(counts);
    }
    let mut filter = open_filter();
    filter.extend(doc! {"user_id":user,"unread":true});
    let mut batches = state
        .db
        .collection::<Row>(COLLECTION)
        .find(filter)
        .sort(doc! {"source.id":1})
        .await?
        .try_chunks(BATCH as usize);
    while let Some(batch) = batches.next().await {
        let rows = batch.map_err(|e| e.1)?;
        let views = Box::pin(previews(state, user, &rows)).await?;
        for row in rows {
            if views.contains_key(&row.id) {
                *counts.entry(row.source.id).or_default() += 1;
            }
        }
    }
    Ok(counts)
}

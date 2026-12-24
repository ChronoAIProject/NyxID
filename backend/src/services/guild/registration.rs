//! Personal consent. Remote verification precedes the transaction. Only a
//! committed choice can cause publication, and only the worker publishes.
use chrono::Utc;
use guild_client::contract::ids::WorkspaceId;
use mongodb::{
    ClientSession, Database, IndexModel,
    bson::{self, doc},
    options::IndexOptions,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_agent::{AgentKind, COLLECTION_NAME as AGENTS},
        guild_share::{COLLECTION_NAME, Share, Status, Tools},
        user::COLLECTION_NAME as USERS,
    },
    mw::auth::{AuthUser, require_first_party_human},
    services::{
        assistant_team_service as team,
        audit_service::{self, AuditActor},
        erasure_admission, feature_flag_service as flags, org_membership_authority,
        security_effect_service, security_readiness_service, transaction_service,
    },
};

use super::{
    READINESS,
    directory::{Directory, Unavailable},
    limits,
};

pub(super) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<Share>(COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id":1, "_id":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"agent_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"runtime_id":1, "workspace_id":1, "remote_id":1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"remote_id":{"$type":"string"}})
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"runtime_id":1,"desired":1,"due_at":1,"_id":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"runtime_id":1, "due_at":1})
                .build(),
        ])
        .await?;
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Choice {
    workspace_id: WorkspaceId,
    #[serde(default)]
    tools: Option<Tools>,
}

#[derive(Serialize)]
pub(crate) struct Selection {
    pub enabled: bool,
    pub workspace_id: Option<String>,
    pub tools: Tools,
    pub status: Status,
}

impl From<Option<Share>> for Selection {
    fn from(row: Option<Share>) -> Self {
        match row {
            None => Self {
                enabled: false,
                workspace_id: None,
                tools: Tools::Off,
                status: Status::Archived,
            },
            Some(row) => Self {
                enabled: row.desired,
                tools: row.tools,
                workspace_id: (row.desired || row.may_be_live).then_some(row.workspace_id),
                status: row.status,
            },
        }
    }
}

#[derive(Deserialize)]
pub(super) struct Agent {
    pub(super) kind: AgentKind,
    pub name: String,
}

fn absent() -> AppError {
    AppError::NotFound("Agent not found".into())
}

fn live_agent(owner: &str, id: &str) -> bson::Document {
    doc! {"_id":id, "user_id":owner, "destroyed_at":null, "kind":{"$in":["nyxbot","specialist"]}}
}

pub(super) async fn agent(db: &Database, owner: &str, id: &str) -> AppResult<Option<Agent>> {
    let person = db
        .collection::<bson::Document>(USERS)
        .find_one(
            doc! {"_id":owner, "is_active":true, "platform_personal_deleting":{"$ne":true},
            "$or":[{"user_type":"person"},{"user_type":{"$exists":false}}]},
        )
        .projection(doc! {"_id":1})
        .await?;
    if person.is_none() {
        return Ok(None);
    }
    let row = db
        .collection::<Agent>(AGENTS)
        .find_one(live_agent(owner, id))
        .projection(doc! {"name":1, "kind":1})
        .await?;
    Ok(row.filter(valid_agent))
}

fn valid_agent(a: &Agent) -> bool {
    match a.kind {
        AgentKind::Nyxbot => a.name == team::NYXBOT_NAME,
        AgentKind::Specialist => team::valid_name(&a.name),
    }
}

pub(super) async fn eligible_names(
    db: &Database,
    rows: &[Share],
) -> AppResult<std::collections::HashMap<String, String>> {
    use futures::TryStreamExt;
    let mut names = std::collections::HashMap::new();
    if !ready(db).await? {
        return Ok(names);
    }
    let owners: Vec<_> = rows.iter().map(|s| s.user_id.as_str()).collect();
    let users: Vec<bson::Document> = db
        .collection(USERS)
        .find(doc! {
            "_id":{"$in":&owners},"is_active":true,"platform_personal_deleting":{"$ne":true},
            "$or":[{"user_type":"person"},{"user_type":{"$exists":false}}]
        })
        .projection(doc! {"_id":1})
        .await?
        .try_collect()
        .await?;
    let ids: Vec<_> = users.iter().filter_map(|u| u.get_str("_id").ok()).collect();
    let enabled = flags::personal_batch(
        db,
        &ids,
        &[
            flags::ASSISTANT_GUILD_FLAG_KEY,
            flags::NYXAGENT_ENGINE_FLAG_KEY,
        ],
    )
    .await?;
    let mut filter = live_agent("", "");
    filter.insert(
        "_id",
        doc! {"$in":rows.iter().map(|s|&s.agent_id).collect::<Vec<_>>()},
    );
    filter.insert(
        "user_id",
        doc! {"$in":enabled.into_iter().collect::<Vec<_>>()},
    );
    #[derive(Deserialize)]
    struct Entry {
        _id: String,
        user_id: String,
        #[serde(flatten)]
        agent: Agent,
    }
    let mut agents = db
        .collection::<Entry>(AGENTS)
        .find(filter)
        .projection(doc! {"user_id":1,"name":1,"kind":1})
        .await?;
    while let Some(a) = agents.try_next().await? {
        if valid_agent(&a.agent)
            && rows
                .iter()
                .any(|s| s.agent_id == a._id && s.user_id == a.user_id)
        {
            names.insert(a._id, a.agent.name);
        }
    }
    Ok(names)
}

#[cfg(test)]
tokio::task_local!(pub(super) static TEST_READY: ());

pub(crate) async fn enabled(db: &Database, owner: &str) -> AppResult<bool> {
    let features = flags::personal_feature_snapshot(db, owner).await?;
    if ![
        flags::NYXAGENT_ENGINE_FLAG_KEY,
        flags::ASSISTANT_GUILD_FLAG_KEY,
    ]
    .iter()
    .all(|key| features.enabled.iter().any(|f| f == key))
    {
        return Ok(false);
    }
    ready(db).await
}

pub(super) async fn ready(db: &Database) -> AppResult<bool> {
    capability_ready(db, READINESS).await
}

pub(super) async fn capability_ready(db: &Database, capability: &str) -> AppResult<bool> {
    #[cfg(test)]
    if TEST_READY.try_with(|_| ()).is_ok() {
        return Ok(true);
    }
    match security_readiness_service::require_serving(db, capability).await {
        Ok(()) => Ok(true),
        Err(AppError::SecurityReadinessUnavailable) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn current(db: &Database, owner: &str, id: &str) -> AppResult<Option<Share>> {
    Ok(db
        .collection(COLLECTION_NAME)
        .find_one(doc! {"agent_id":id, "user_id":owner})
        .await?)
}

pub(crate) async fn get(db: &Database, auth: &AuthUser, id: &str) -> AppResult<Selection> {
    require_first_party_human(auth)?;
    let owner = auth.user_id.to_string();
    agent(db, &owner, id).await?.ok_or_else(absent)?;
    Ok(current(db, &owner, id).await?.into())
}

use crate::services::assistant_workspaces::setup::apply::Ticket;
struct Change<'a> {
    setup: Option<&'a Ticket>,
    db: &'a Database,
    actor: AuditActor,
    agent_id: &'a str,
    agent: Agent,
    previous: Option<i64>,
    target: Option<Target>,
}

struct Target {
    runtime_id: String,
    workspace_id: String,
    member_id: String,
    tools: Tools,
}

fn changed() -> AppError {
    AppError::Conflict("Workspace sharing changed or the agent is still being archived.".into())
}

pub(crate) async fn update(
    state: &AppState,
    auth: &AuthUser,
    id: &str,
    choice: Option<Choice>,
) -> AppResult<()> {
    require_first_party_human(auth)?;
    update_as(state, AuditActor::from_auth_user(auth), id, choice, None).await
}

/// Use the same directory proof, owner consent, audit and publication worker as Share.
pub(crate) async fn share_for_setup(
    state: &AppState,
    id: &str,
    workspace_id: WorkspaceId,
    ticket: &Ticket,
    previous: Option<i64>,
) -> AppResult<()> {
    let actor = ticket.actor(state).await?;
    update_as(
        state,
        actor,
        id,
        Some(Choice {
            workspace_id,
            tools: None,
        }),
        Some((ticket, previous)),
    )
    .await
}

async fn update_as(
    state: &AppState,
    actor: AuditActor,
    id: &str,
    choice: Option<Choice>,
    setup: Option<(&Ticket, Option<i64>)>,
) -> AppResult<()> {
    let db = &state.db;
    let owner = &actor.user_id;
    let agent = agent(db, owner, id).await?.ok_or_else(absent)?;
    let previous = current(db, owner, id).await?;
    if let Some((_, expected)) = setup
        && (previous.as_ref().map(|s| s.generation) != expected
            || previous
                .as_ref()
                .is_some_and(|s| s.desired || s.may_be_live))
    {
        return Err(changed());
    }
    let target = if let Some(choice) = choice {
        let config = state.guild.as_ref().ok_or_else(absent)?;
        if !enabled(db, owner).await? {
            return Err(absent());
        }
        if previous.as_ref().is_some_and(|row| {
            (row.desired || row.may_be_live || row.lease_id.is_some())
                && (row.runtime_id != config.runtime_id
                    || row.workspace_id != choice.workspace_id.as_str())
        }) {
            return Err(changed());
        }
        let tools = match agent.kind {
            AgentKind::Specialist => choice.tools.unwrap_or_default(),
            AgentKind::Nyxbot if choice.tools.is_none() => Tools::ReadAndCreate,
            AgentKind::Nyxbot => {
                return Err(AppError::BadRequest(
                    "Tool choice requires a specialist".into(),
                ));
            }
        };
        let binding = tokio::time::timeout(limits::DIRECTORY_TIMEOUT, async {
            Directory::connect(state)
                .await?
                .binding(choice.workspace_id.clone(), owner)
                .await
        })
        .await
        .unwrap_or(Err(Unavailable))
        .map_err(|_| AppError::Conflict("NyxID could not verify workspace sharing.".into()))?
        .filter(|b| b.publish)
        .ok_or_else(|| AppError::BadRequest("Sharing is unavailable in this workspace.".into()))?;
        if !enabled(db, owner).await? {
            return Err(absent());
        }
        Some(Target {
            runtime_id: config.runtime_id.clone(),
            workspace_id: choice.workspace_id.into(),
            member_id: binding.member.into(),
            tools,
        })
    } else {
        None
    };
    let change = Change {
        setup: setup.map(|p| p.0),
        db,
        actor,
        agent_id: id,
        agent,
        previous: previous.map(|row| row.generation),
        target,
    };
    transaction_service::run_db_only(db, &change, |tx, change| Box::pin(apply(tx, change))).await
}

async fn apply(tx: &mut ClientSession, change: &Change<'_>) -> AppResult<()> {
    let db = change.db;
    let owner = &change.actor.user_id;
    let id = change.agent_id;
    erasure_admission::fence_in_session(db, owner, tx).await?;
    org_membership_authority::fence_live_member(db, owner, tx).await?;
    let mut live = live_agent(owner, id);
    live.insert("name", &change.agent.name);
    if let Some(ticket) = change.setup {
        let current = db
            .collection::<crate::models::assistant_agent::AssistantAgent>(AGENTS)
            .find_one(live.clone())
            .session(&mut *tx)
            .await?
            .ok_or_else(absent)?;
        ticket.check_agent(&current)?;
    }
    if db
        .collection::<Agent>(AGENTS)
        .update_one(live, doc! {"$inc":{"channel_link_revision":1_i64}})
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(absent());
    }
    let shares = db.collection::<Share>(COLLECTION_NAME);
    let old = shares
        .find_one(doc! {"agent_id":id})
        .session(&mut *tx)
        .await?;
    if old.as_ref().is_some_and(|r| &r.user_id != owner) {
        return Err(absent());
    }
    let (workspace, tools, generation) = if let Some(target) = &change.target {
        if old.as_ref().map(|r| r.generation) != change.previous {
            return Err(changed());
        }
        let now = Utc::now();
        let mut row = old.unwrap_or_else(|| Share {
            id: Uuid::new_v4().to_string(),
            user_id: owner.clone(),
            agent_id: id.into(),
            runtime_id: target.runtime_id.clone(),
            workspace_id: target.workspace_id.clone(),
            member_id: target.member_id.clone(),
            remote_id: None,
            desired: false,
            tools: Tools::Off,
            generation: 0,
            sync_revision: 0,
            observed_generation: None,
            handle_hash: None,
            status: Status::Archived,
            may_be_live: false,
            lease_id: None,
            lease_until: None,
            due_at: None,
            created_at: now,
            updated_at: now,
        });
        if row.runtime_id != target.runtime_id
            || row.workspace_id != target.workspace_id
            || row.member_id != target.member_id
        {
            if row.desired || row.may_be_live || row.lease_id.is_some() {
                return Err(changed());
            }
            row.remote_id = None;
            row.runtime_id.clone_from(&target.runtime_id);
            row.workspace_id.clone_from(&target.workspace_id);
            row.member_id.clone_from(&target.member_id);
        }
        row.generation += 1;
        row.desired = true;
        row.tools = target.tools;
        row.status = Status::Pending;
        row.due_at = Some(now);
        row.updated_at = now;
        shares
            .replace_one(doc! {"_id":&row.id}, &row)
            .upsert(true)
            .session(&mut *tx)
            .await?;
        (row.workspace_id, row.tools, row.generation)
    } else {
        let Some(row) = old.filter(|row| row.desired) else {
            return Ok(());
        };
        revoke_in_session(db, tx, owner, Some(id)).await?;
        (row.workspace_id, Tools::Off, row.generation + 1)
    };
    let intent = audit_service::required::intent(
        Some(&change.actor),
        "assistant.guild.consent",
        Some(json!({
            "owner_id":owner, "agent_id":id, "workspace_id":workspace, "generation":generation,
            "shared":change.target.is_some(), "tools":tools, "policy_version":1,
            "child_without_card":tools == Tools::ReadAndCreate, "same_owner_only":true,
            "held_parent_only":true, "creation_class":"change", "ask_every_time_wins":true,
            "card_required_fails_run":true, "other_changes_floor":"changes",
            "max_depth":limits::MAX_DEPTH, "max_children":limits::CHILDREN_PER_PARENT,
            "max_descendants":limits::DESCENDANTS_PER_ROOT, "starts_per_root":limits::STARTS_PER_ROOT,
            "starts_per_hour":limits::STARTS_PER_HOUR, "starts_per_day":limits::STARTS_PER_DAY,
            "active_per_owner":limits::ACTIVE_PER_OWNER, "active_per_agent":limits::ACTIVE_PER_AGENT,
            "run_minutes":limits::RUN_MINUTES,
        })),
    )?;
    if let Some(ticket) = change.setup {
        ticket.commit(db, tx, &generation.to_string()).await?;
    }
    security_effect_service::enqueue_in_session(db, tx, &[intent]).await
}

/// Never clear a writer's lease on withdrawal. A late publish must finish
/// before its compensating archive can take the slot.
pub(crate) async fn revoke_in_session(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    agent: Option<&str>,
) -> AppResult<()> {
    let mut filter = doc! {"user_id":owner, "desired":true};
    if let Some(id) = agent {
        filter.insert("agent_id", id);
    }
    db.collection::<Share>(COLLECTION_NAME)
        .update_many(
            filter,
            doc! {
                "$set":{"desired":false,"tools":"off","status":"archiving"},
                "$inc":{"generation":1_i64}, "$currentDate":{"due_at":true,"updated_at":true}
            },
        )
        .session(tx)
        .await?;
    Ok(())
}

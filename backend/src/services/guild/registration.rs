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
    generation: Option<i64>,
    description: Option<String>,
    show_skills: Option<bool>,
    show_model: Option<bool>,
}

#[derive(Serialize)]
pub(crate) struct Selection {
    pub enabled: bool,
    pub workspace_id: Option<String>,
    pub tools: Tools,
    pub status: Status,
    pub generation: i64,
    pub description: Option<String>,
    pub show_skills: bool,
    pub show_model: bool,
    pub can_describe: bool,
    pub can_show_details: bool,
}

#[derive(Deserialize)]
pub(crate) struct Agent {
    pub(super) kind: AgentKind,
    pub name: String,
}

fn absent() -> AppError {
    AppError::NotFound("Agent not found".into())
}

fn live_agent(owner: &str, id: &str) -> bson::Document {
    doc! {"_id":id, "user_id":owner, "destroyed_at":null, "kind":{"$in":["nyxbot","specialist"]}}
}

pub(crate) async fn agent(db: &Database, owner: &str, id: &str) -> AppResult<Option<Agent>> {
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

pub(crate) async fn current(db: &Database, owner: &str, id: &str) -> AppResult<Option<Share>> {
    Ok(db
        .collection(COLLECTION_NAME)
        .find_one(doc! {"agent_id":id, "user_id":owner})
        .await?)
}

pub(crate) async fn get(db: &Database, auth: &AuthUser, id: &str) -> AppResult<Selection> {
    require_first_party_human(auth)?;
    let owner = auth.user_id.to_string();
    agent(db, &owner, id).await?.ok_or_else(absent)?;
    let row = current(db, &owner, id).await?;
    let active = row.as_ref().filter(|s| s.desired);
    let can_describe = capability_ready(db, super::CARD_READINESS).await?;
    Ok(Selection {
        enabled: active.is_some(),
        workspace_id: row
            .as_ref()
            .filter(|s| s.desired || s.may_be_live)
            .map(|s| s.workspace_id.clone()),
        tools: active.map_or(Tools::Off, |s| s.tools),
        status: row.as_ref().map_or(Status::Archived, |s| s.status),
        generation: row.as_ref().map_or(0, |s| s.generation),
        description: active.and_then(|s| s.description.clone()),
        show_skills: active.is_some_and(|s| s.show_skills),
        show_model: active.is_some_and(|s| s.show_model),
        can_describe,
        can_show_details: can_describe,
    })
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
    description: Option<String>,
    show_skills: bool,
    show_model: bool,
}

pub(crate) async fn can_draft(db: &Database, owner: &str) -> AppResult<bool> {
    Ok(enabled(db, owner).await? && capability_ready(db, super::CARD_READINESS).await?)
}

pub(crate) fn valid_description(text: &str) -> bool {
    text.chars().count() <= 2000
        && !team::looks_secret(text)
        && !text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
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
    description: Option<&str>,
) -> AppResult<()> {
    let actor = ticket.actor(state).await?;
    update_as(
        state,
        actor,
        id,
        Some(Choice {
            workspace_id,
            tools: None,
            generation: previous,
            description: description.map(str::to_owned),
            show_skills: None,
            show_model: None,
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
        if choice
            .generation
            .is_some_and(|g| g != previous.as_ref().map_or(0, |s| s.generation))
        {
            return Err(changed());
        }
        if choice
            .description
            .as_deref()
            .is_some_and(|s| !valid_description(s))
        {
            return Err(AppError::BadRequest("Invalid workspace description".into()));
        }
        if (choice.description.is_some()
            || choice.show_skills.is_some()
            || choice.show_model.is_some())
            && !capability_ready(db, super::CARD_READINESS).await?
        {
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
        // Only an edit of this exact consent can inherit omitted fields.
        let same = previous.as_ref().filter(|s| {
            s.desired
                && s.runtime_id == config.runtime_id
                && s.workspace_id == choice.workspace_id.as_str()
                && s.member_id == binding.member.as_str()
        });
        let description = choice
            .description
            .as_deref()
            .map(str::trim)
            .or_else(|| same.and_then(|s| s.description.as_deref()))
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        Some(Target {
            description,
            show_skills: choice
                .show_skills
                .unwrap_or_else(|| same.is_some_and(|s| s.show_skills)),
            show_model: choice
                .show_model
                .unwrap_or_else(|| same.is_some_and(|s| s.show_model)),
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
            description: None,
            show_skills: false,
            show_model: false,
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
        if row.desired {
            super::worker::authorization::invalidate(db, tx, doc! {"user_id":owner,"agent_id":id})
                .await?;
        }
        row.generation += 1;
        row.desired = true;
        row.tools = target.tools;
        row.description.clone_from(&target.description);
        row.show_skills = target.show_skills;
        row.show_model = target.show_model;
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
            "has_description":change.target.as_ref().is_some_and(|t|t.description.is_some()),
            "show_skills":change.target.as_ref().is_some_and(|t|t.show_skills),
            "show_model":change.target.as_ref().is_some_and(|t|t.show_model),
            "shared":change.target.is_some(), "tools":tools, "policy_version":2,
            "child_without_card":tools == Tools::ReadAndCreate, "same_owner_only":true,
            "held_parent_only":true, "creation_class":"change", "ask_every_time_wins":true,
            "confirmation":"agent_mode", "card_required":"authorization_pause",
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
    let mut pending = filter.clone();
    pending.remove("desired");
    super::worker::authorization::invalidate(db, tx, pending).await?;
    db.collection::<Share>(COLLECTION_NAME)
        .update_many(
            filter,
            doc! {
                "$set":{"desired":false,"tools":"off","status":"archiving",
                    "description":null,"show_model":false,"show_skills":false},
                "$inc":{"generation":1_i64}, "$currentDate":{"due_at":true,"updated_at":true}
            },
        )
        .session(tx)
        .await?;
    Ok(())
}

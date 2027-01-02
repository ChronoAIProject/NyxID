//! Workspace consent. Remote verification precedes the transaction. Only a
//! committed choice can cause publication, and only the worker publishes.
mod continuation;
pub(crate) mod governance;
mod personal;
use chrono::Utc;
use futures::TryStreamExt;
pub(in crate::services::guild) use governance::{actor_enabled, manager};
use guild_client::contract::{ids::WorkspaceId, runtime::AgentOwner};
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
        guild_share::{Assignment, COLLECTION_NAME, OwnerKind, Share, Status, Tools},
        user::COLLECTION_NAME as USERS,
    },
    mw::auth::{AuthUser, require_first_party_human},
    services::{
        assistant_team_service as team,
        assistant_workspaces::setup::templates::role,
        audit_service::{self, AuditActor},
        erasure_admission, feature_flag_service as flags, org_membership_authority,
        security_effect_service, security_readiness_service, transaction_service,
    },
};

use super::{
    READINESS,
    directory::{Directory, DirectoryError},
    limits,
};

pub(super) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<Share>(COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id":1, "_id":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"agent_id":1, "workspace_id":1})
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
    // Internal only. A role review may edit only this live publication.
    #[serde(skip)]
    leadership: Option<String>,
    workspace_id: WorkspaceId,
    reconnect_draft: Option<Uuid>,
    #[serde(default)]
    tools: Option<Tools>,
    access: Option<Assignment>,
    generation: Option<i64>,
    description: Option<String>,
    show_skills: Option<bool>,
    show_model: Option<bool>,
    organization: Option<governance::Publication>,
}

#[derive(Serialize)]
pub(crate) struct Selection {
    #[serde(flatten)]
    pub single: Entry,
    pub shares: Vec<Entry>,
    pub can_share_multiple: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organization: Option<governance::Policy>,
}

#[derive(Serialize)]
pub(crate) struct Entry {
    pub enabled: bool,
    pub workspace_id: Option<String>,
    pub tools: Tools,
    pub access: Assignment,
    pub can_choose_access: bool,
    pub can_choose_department: bool,
    pub status: Status,
    pub generation: i64,
    pub description: Option<String>,
    pub show_skills: bool,
    pub show_model: bool,
    pub can_describe: bool,
    pub can_show_details: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<crate::models::assistant_settings::AccessMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requires_confirmation: Option<bool>,
}

#[derive(Deserialize)]
pub(crate) struct Agent {
    pub(super) kind: AgentKind,
    pub name: String,
    #[serde(default)]
    pub(super) coordinator_workspaces: Vec<String>,
}

fn absent() -> AppError {
    AppError::NotFound("Agent not found".into())
}

fn live_agent(owner: &str, id: &str) -> bson::Document {
    doc! {"_id":id, "user_id":owner, "destroyed_at":null, "kind":{"$in":["nyxbot","specialist"]}}
}

// Only a discovery hint. The private reader checks the live registration,
// appointment and membership independently before returning any data.
pub(crate) async fn coordinator_hint(
    db: &Database,
    owner: &str,
    agent: &str,
    workspace: &str,
    appointed: bool,
) -> AppResult<()> {
    let update = if appointed {
        doc! {"$addToSet":{"coordinator_workspaces":workspace}}
    } else {
        doc! {"$pull":{"coordinator_workspaces":workspace}}
    };
    db.collection::<bson::Document>(AGENTS)
        .update_one(
            doc! {"_id":agent,"user_id":owner,"kind":"specialist","destroyed_at":null},
            update,
        )
        .await?;
    Ok(())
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
        .projection(doc! {"name":1, "kind":1, "coordinator_workspaces":1})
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
) -> AppResult<std::collections::HashMap<(String, String), String>> {
    let mut names = std::collections::HashMap::new();
    if !ready(db).await? {
        return Ok(names);
    }
    let owners: Vec<_> = rows
        .iter()
        .filter(|s| s.organization.is_none())
        .map(|s| s.user_id.as_str())
        .collect();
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
                .any(|s| s.organization.is_none() && s.agent_id == a._id && s.user_id == a.user_id)
        {
            names.insert((a.user_id, a._id), a.agent.name);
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

pub(crate) async fn capability_ready(db: &Database, capability: &str) -> AppResult<bool> {
    capabilities_ready(db, &[capability]).await
}

async fn capabilities_ready(db: &Database, capabilities: &[&str]) -> AppResult<bool> {
    #[cfg(test)]
    if TEST_READY.try_with(|_| ()).is_ok() {
        return Ok(true);
    }
    match security_readiness_service::require_serving_all(db, capabilities).await {
        Ok(()) => Ok(true),
        Err(AppError::SecurityReadinessUnavailable) => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) async fn assignment_ready(db: &Database) -> AppResult<bool> {
    capability_ready(db, super::ASSIGNMENT_READINESS).await
}

pub(crate) async fn assignment_ready_for(db: &Database, choice: Assignment) -> AppResult<bool> {
    if choice == Assignment::Department {
        capabilities_ready(db, &[super::LIVE_READINESS, super::ASSIGNMENT_READINESS]).await
    } else {
        assignment_ready(db).await
    }
}

pub(crate) async fn multiple(db: &Database) -> AppResult<bool> {
    capability_ready(db, super::MULTI_SHARE_READINESS).await
}

pub(super) async fn open_goals(db: &Database) -> AppResult<u32> {
    Ok(limits::open_goals(
        capability_ready(db, super::OPEN_GOALS_READINESS).await?,
    ))
}

fn single_only() -> AppError {
    AppError::Conflict(
        "Sharing this agent with another workspace is temporarily unavailable. Try again later."
            .into(),
    )
}

// Startup installs the compound constraint before advertising support.
// Defer retirement until a verified second consent actually needs it.
// The old binary also requires its index at boot, before it serves.
async fn allow_additional(db: &Database) -> AppResult<()> {
    if !multiple(db).await? {
        return Err(single_only());
    }
    let db = transaction_service::durable_database(db);
    let shares = db.collection::<Share>(COLLECTION_NAME);
    let mut indexes = shares.list_indexes().await?;
    let mut compound = false;
    let mut legacy = false;
    while let Some(index) = indexes.try_next().await? {
        let options = index.options.unwrap_or_default();
        if options.unique == Some(true) && options.partial_filter_expression.is_none() {
            compound |= index
                .keys
                .iter()
                .eq(doc! {"agent_id":1,"workspace_id":1}.iter());
            legacy |=
                options.name.as_deref() == Some("agent_id_1") && index.keys == doc! {"agent_id":1};
        }
    }
    if !compound {
        return Err(single_only());
    }
    if legacy {
        if !multiple(&db).await? {
            return Err(single_only());
        }
        // A concurrent consent can already have retired the same index.
        if let Err(error) = shares.drop_index("agent_id_1").await
            && !matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(e) if e.code == 27)
        {
            return Err(error.into());
        }
    }
    Ok(())
}

pub(crate) async fn all(db: &Database, owner: &str, id: &str) -> AppResult<Vec<Share>> {
    Ok(db
        .collection(COLLECTION_NAME)
        .find(doc! {"agent_id":id,"user_id":owner})
        .sort(doc! {"workspace_id":1})
        .await?
        .try_collect()
        .await?)
}

pub(crate) async fn current(
    db: &Database,
    owner: &str,
    id: &str,
    workspace: &str,
) -> AppResult<Option<Share>> {
    Ok(db
        .collection(COLLECTION_NAME)
        .find_one(doc! {"agent_id":id, "user_id":owner,"workspace_id":workspace})
        .await?)
}

pub(crate) async fn get(db: &Database, auth: &AuthUser, id: &str) -> AppResult<Selection> {
    require_first_party_human(auth)?;
    let actor = auth.user_id.to_string();
    let (owner, policy) = if agent(db, &actor, id).await?.is_some() {
        (actor, None)
    } else {
        let (specialist, rights) = manager(db, &actor, id).await?;
        let policy = governance::policy(db, &actor, &specialist, rights).await?;
        (specialist.user_id, Some(policy))
    };
    let rows = all(db, &owner, id).await?;
    let can_describe = capability_ready(db, super::CARD_READINESS).await?;
    let can_choose_access = assignment_ready(db).await?;
    let can_choose_department = can_choose_access && super::requester::live(db).await?;
    let entry = |row: Option<&Share>| {
        let active = row.filter(|s| s.desired);
        Entry {
            enabled: active.is_some(),
            workspace_id: row.map(|s| s.workspace_id.clone()),
            access: active.map_or(
                if policy.is_some() {
                    Assignment::Workspace
                } else {
                    Assignment::Owner
                },
                |s| s.access,
            ),
            mode: policy.as_ref().map(|_| {
                active
                    .and_then(|s| s.organization.as_ref())
                    .map_or_else(Default::default, |c| c.mode)
            }),
            requires_confirmation: policy
                .as_ref()
                .map(|p| active.is_some_and(|s| !p.current(s))),
            can_choose_access,
            can_choose_department,
            tools: active.map_or(Tools::Off, |s| s.tools),
            status: row.map_or(Status::Archived, |s| s.status),
            generation: row.map_or(0, |s| s.generation),
            description: active.and_then(|s| s.description.clone()),
            show_skills: active.is_some_and(|s| s.show_skills),
            show_model: active.is_some_and(|s| s.show_model),
            can_describe,
            can_show_details: can_describe,
        }
    };
    let mut single = entry(match rows.as_slice() {
        [row] => Some(row),
        _ => None,
    });
    if !single.enabled && !rows.iter().any(|s| s.may_be_live) {
        single.workspace_id = None;
    }
    Ok(Selection {
        single,
        shares: rows.iter().map(|s| entry(Some(s))).collect(),
        can_share_multiple: multiple(db).await?,
        organization: policy,
    })
}

use crate::services::assistant_workspaces::setup::{apply::Ticket, reconnect, requests::sharing};

enum Review<'a> {
    Reconnect(Box<reconnect::Save>),
    Request(&'a sharing::ApprovalReview<'a>),
}

struct Change<'a> {
    keys: &'a crate::crypto::aes::EncryptionKeys,
    setup: Option<&'a Ticket>,
    review: Option<Review<'a>>,
    db: &'a Database,
    actor: AuditActor,
    organization: Option<governance::Approval>,
    agent_id: &'a str,
    agent: Agent,
    workspace: String,
    additional: bool,
    open_goals: u32,
    legacy_delete: bool,
    previous: Option<i64>,
    target: Option<Target>,
}

struct Target {
    leadership: Option<String>,
    narrower: Option<personal::Audience>,
    versioned: bool,
    runtime_id: String,
    workspace_id: String,
    member_id: String,
    tools: Tools,
    access: Assignment,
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

fn settings_changed() -> AppError {
    AppError::Conflict(
        "The sharing settings changed. Reopen sharing and review the new settings before you save."
            .into(),
    )
}

fn choose_workspace() -> AppError {
    AppError::Conflict(
        "This agent is shared with several workspaces. Choose a workspace and press Stop sharing."
            .into(),
    )
}

fn permissions_changed() -> AppError {
    AppError::Conflict("The agent’s sharing permissions changed. Reopen sharing and review the permissions before you save.".into())
}

fn connection_changed() -> AppError {
    AppError::Conflict("The workspace connection changed. Reopen Agents in this workspace and check the agent before sharing again.".into())
}

fn access_unverified() -> AppError {
    AppError::Conflict(
        "NyxID couldn’t check workspace access. Reopen sharing and try again.".into(),
    )
}

fn saving() -> AppError {
    AppError::Conflict(
        "Sharing is still updating. Wait for it to finish, then reopen sharing.".into(),
    )
}

fn updating() -> AppError {
    AppError::Conflict(
        "This sharing option is temporarily unavailable. Reopen sharing after the update.".into(),
    )
}

fn review_changed() -> AppError {
    AppError::Conflict(
        "The agent changed since the review. Ask NyxBot for a new sharing review.".into(),
    )
}

// Only reads can be repeated. Never reload a consent version on the
// caller's behalf or replay a publication or transaction here.
async fn verify_read<T, F: Future<Output = Result<T, DirectoryError>> + Send>(
    state: &AppState,
    read: impl Fn(Directory) -> F + Send + Sync,
) -> AppResult<T> {
    // Reacquire the pooled directory so a 401 can refresh its credential.
    let attempt = || async { read(Directory::connect(state).await?).await };
    tokio::time::timeout(limits::DIRECTORY_TIMEOUT, async {
        match attempt().await {
            Ok(data) => return Ok(data),
            Err(DirectoryError::Refused) => return Err(access_unverified()),
            Err(DirectoryError::Retry(after)) if !after.is_zero() => {
                tokio::time::sleep(after).await
            }
            Err(_) => {}
        }
        attempt().await.map_err(|_| access_unverified())
    })
    .await
    .map_err(|_| access_unverified())?
}

fn binding_revision(binding: &super::directory::Binding) -> String {
    crate::services::assistant_continuation::canonical_digest(&json!([
        binding.info.id,
        binding.info.name,
        binding.info.revision,
        binding.info.limits,
        binding.info.owner,
        binding.info.spend_unit,
        binding.owner,
        binding.member_revision,
        binding.connection_revision
    ]))
}

pub(crate) async fn request_target(
    state: &AppState,
    owner: &str,
    workspace: &WorkspaceId,
    listed: Option<&str>,
    picker: bool,
) -> AppResult<Option<sharing::Workspace>> {
    use guild_client::contract::runtime::{AgentQuery, AgentState};
    let runtime = &state.guild.as_ref().ok_or_else(absent)?.runtime_id;
    verify_read(state, |directory| async move {
        let Some(binding) = directory
            .binding(workspace.clone(), owner, OwnerKind::Person)
            .await?
        else {
            return Ok(None);
        };
        if binding.stopped {
            return Err(DirectoryError::Unavailable);
        }
        if !binding.publish {
            return Ok(None);
        }
        let AgentOwner::Member(member) = &binding.owner else {
            return Ok(None);
        };
        let mut target = sharing::Workspace {
            name: binding.info.name.clone(),
            member: member.to_string(),
            runtime: runtime.clone(),
            binding: binding_revision(&binding),
            listed: None,
            roster: Default::default(),
        };
        if listed.is_none() && !picker {
            return Ok(Some(target));
        }
        let mut query = AgentQuery {
            limit: Some(200),
            ..Default::default()
        };
        for _ in 0..16 {
            let page = directory
                .client
                .list_agents(workspace, &query)
                .await
                .map_err(|e| directory.rejected(&e))?;
            for found in page.items.into_iter().filter(|a| {
                a.runtime_id.as_str() == runtime.as_str()
                    && listed.is_none_or(|id| a.external_id == id)
                    && a.owner == binding.owner
                    && a.state != AgentState::Archived
            }) {
                let listing = sharing::Listing {
                    id: found.id.to_string(),
                    revision: found.revision.0,
                    active: found.enabled && found.state == AgentState::Active,
                    access: found.access,
                };
                if listed.is_some() {
                    target.listed = Some(listing);
                    return Ok(Some(target));
                }
                target.roster.insert(found.external_id, listing);
            }
            query.cursor = page.next_cursor;
            if query.cursor.is_none() {
                return Ok(listed.is_none().then_some(target));
            }
        }
        Err(DirectoryError::Unavailable)
    })
    .await
}

pub(crate) async fn resume_request(
    db: &Database,
    tx: &mut ClientSession,
    share: &Share,
    tools: Tools,
) -> AppResult<()> {
    // Only work admitted before the edit survived its restrictions.
    // The unconfirmed generation could not admit a wider audience.
    personal::transfer(db, tx, share, tools, None).await
}

pub(crate) async fn save_request(
    state: &AppState,
    review: &sharing::ApprovalReview<'_>,
) -> AppResult<()> {
    let choice = Choice {
        workspace_id: review.workspace.clone(),
        generation: Some(review.selection.generation),
        tools: Some(review.tools),
        access: review.access,
        leadership: None,
        reconnect_draft: None,
        description: None,
        show_skills: None,
        show_model: None,
        organization: None,
    };
    Box::pin(update_as(
        state,
        review.actor(),
        &review.selection.id,
        Some(choice),
        None,
        None,
        Some(Review::Request(review)),
    ))
    .await
}

pub(crate) async fn update(
    state: &AppState,
    auth: &AuthUser,
    id: &str,
    choice: Option<Choice>,
) -> AppResult<()> {
    require_first_party_human(auth)?;
    let mut reconnect = None;
    if let Some(choice) = &choice
        && let Some(draft) = choice.reconnect_draft
    {
        use crate::services::assistant_workspaces::{Person, setup::reconnect::review};
        let person = Person::authenticated(auth)?;
        let mut principal = auth.user_id.to_string();
        let version = if let Some(p) = &choice.organization {
            let (agent, rights) = manager(&state.db, &principal, id).await?;
            if !rights.can_govern || !p.confirm_publication {
                return Err(absent());
            }
            principal = agent.user_id;
            Some(p.version.as_str())
        } else {
            None
        };
        let old = current(&state.db, &principal, id, choice.workspace_id.as_str())
            .await?
            .ok_or_else(review_changed)?;
        if choice.generation != Some(old.generation) {
            return Err(review_changed());
        }
        reconnect = Some(Box::pin(review(state, person, &draft.to_string(), &old, version)).await?);
    }
    update_as(
        state,
        AuditActor::from_auth_user(auth),
        id,
        choice,
        None,
        None,
        reconnect.map(Box::new).map(Review::Reconnect),
    )
    .await
}

pub(crate) async fn withdraw(
    state: &AppState,
    auth: &AuthUser,
    id: &str,
    workspace: WorkspaceId,
    generation: i64,
) -> AppResult<()> {
    require_first_party_human(auth)?;
    update_as(
        state,
        AuditActor::from_auth_user(auth),
        id,
        None,
        Some((workspace, generation)),
        None,
        None,
    )
    .await
}

/// Use the same directory proof, owner consent, audit and publication worker as Share.
pub(crate) async fn share_for_setup(
    state: &AppState,
    id: &str,
    workspace_id: WorkspaceId,
    ticket: &Ticket,
    revision: &serde_json::Value,
    reviewed: &serde_json::Value,
    access: Option<Assignment>,
) -> AppResult<()> {
    let actor = ticket.actor(state).await?;
    let previous = revision["share"].as_i64();
    let leadership = revision["coordinator_share"].as_str().map(str::to_owned);
    let organization = if let Some(version) = reviewed["organization"]["version"].as_str() {
        Some(governance::Publication {
            version: version.to_owned(),
            mode: serde_json::from_value(reviewed["mode"].clone()).map_err(|_| review_changed())?,
            confirm_publication: true,
            confirm_restricted_chat: reviewed["organization"]["restricted_chat"] == true,
        })
    } else {
        None
    };
    update_as(
        state,
        actor,
        id,
        Some(Choice {
            leadership,
            workspace_id,
            reconnect_draft: None,
            tools: serde_json::from_value(reviewed["sharing"]["tools"].clone())
                .map_err(|_| review_changed())?,
            access: access.or_else(|| organization.as_ref().map(|_| Assignment::Workspace)),
            generation: if organization.is_some() {
                Some(previous.unwrap_or(0))
            } else {
                previous
            },
            description: reviewed["sharing"]["description"]
                .as_str()
                .map(str::to_owned),
            show_skills: reviewed["sharing"]["show_skills"].as_bool(),
            show_model: reviewed["sharing"]["show_model"].as_bool(),
            organization,
        }),
        None,
        Some((ticket, previous)),
        None,
    )
    .await
}

/// Grant the one reviewed capability through the normal sharing transaction.
/// Never infer a new audience, mode, or publication from a role alone.
pub(crate) async fn grant_creation(
    state: &AppState,
    actor: AuditActor,
    share: &Share,
    policy: Option<&governance::Policy>,
) -> AppResult<()> {
    let organization = match (&share.organization, policy) {
        (Some(old), Some(p)) if p.can_publish && p.current(share) && p.id == share.user_id => {
            Some(governance::Publication {
                version: p.version.clone(),
                mode: old.mode,
                confirm_publication: true,
                confirm_restricted_chat: p.restricted_chat,
            })
        }
        (None, None) if share.user_id == actor.user_id => None,
        _ => return Err(absent()),
    };
    let choice = Choice {
        leadership: Some(share.remote_id.clone().ok_or_else(connection_changed)?),
        workspace_id: share
            .workspace_id
            .clone()
            .try_into()
            .map_err(|_| connection_changed())?,
        generation: Some(share.generation),
        tools: Some(Tools::ReadAndCreate),
        access: Some(share.access),
        organization,
        description: None,
        show_skills: None,
        show_model: None,
        reconnect_draft: None,
    };
    Box::pin(update_as(
        state,
        actor,
        &share.agent_id,
        Some(choice),
        None,
        None,
        None,
    ))
    .await
}

async fn update_as(
    state: &AppState,
    actor: AuditActor,
    id: &str,
    choice: Option<Choice>,
    withdrawal: Option<(WorkspaceId, i64)>,
    setup: Option<(&Ticket, Option<i64>)>,
    review: Option<Review<'_>>,
) -> AppResult<()> {
    let db = &state.db;
    let mut choice = choice;
    let publication = choice.as_mut().and_then(|c| c.organization.take());
    let (agent, organization) = match agent(db, &actor.user_id, id).await? {
        Some(agent) if publication.is_none() => (agent, None),
        Some(_) => return Err(absent()),
        None => {
            if choice.is_some() != publication.is_some()
                || (choice.is_none() && withdrawal.is_none())
            {
                return Err(absent());
            }
            let (specialist, rights) = manager(db, &actor.user_id, id).await?;
            let agent = Agent {
                kind: specialist.kind,
                name: specialist.name.clone(),
                coordinator_workspaces: Vec::new(),
            };
            let approval = Box::pin(governance::Approval::new(
                db,
                &specialist,
                rights,
                publication,
            ))
            .await?;
            (agent, Some(approval))
        }
    };
    let owner = organization.as_ref().map_or(&actor.user_id, |a| &a.owner);
    let kind = if organization.is_some() {
        OwnerKind::Organization
    } else {
        OwnerKind::Person
    };
    let legacy_delete = choice.is_none() && withdrawal.is_none();
    let workspace = match (&choice, &withdrawal) {
        (Some(c), _) => c.workspace_id.as_str().to_owned(),
        (_, Some((ws, _))) => ws.as_str().to_owned(),
        _ => match all(db, owner, id).await?.as_slice() {
            [] => return Ok(()),
            [row] => row.workspace_id.clone(),
            _ => return Err(choose_workspace()),
        },
    };
    let previous = current(db, owner, id, &workspace).await?;
    if let Some((_, generation)) = withdrawal
        && previous.as_ref().map(|s| s.generation) != Some(generation)
    {
        return Err(settings_changed());
    }
    let additional = choice.is_some()
        && previous.is_none()
        && db
            .collection::<Share>(COLLECTION_NAME)
            .find_one(doc! {"agent_id":id,"workspace_id":{"$ne":&workspace}})
            .await?
            .is_some();
    if let Some((_, expected)) = setup {
        // Only a reviewed appointment can update an existing registration.
        // The transaction rechecks the remote identity, member and assignment.
        let appointing = choice.as_ref().is_some_and(|c| {
            c.leadership.is_some() && c.tools == Some(Tools::ReadAndCreate) && kind.is_person()
        });
        if previous.as_ref().map(|s| s.generation) != expected
            || (!appointing
                && previous
                    .as_ref()
                    .is_some_and(|s| s.desired || s.may_be_live))
        {
            return Err(review_changed());
        }
    }
    if let Some(approval) = &organization {
        if choice.as_ref().is_some_and(|c| c.generation.is_none()) {
            return Err(permissions_changed());
        }
        if choice.is_some() || !approval.admin {
            governance::verify(state, &actor.user_id, owner, &workspace).await?;
        }
    }
    let unavailable = |error| match &review {
        Some(Review::Request(_)) => AppError::SecurityReadinessUnavailable,
        _ => error,
    };
    let target = if let Some(choice) = choice {
        let config = state.guild.as_ref().ok_or_else(absent)?;
        if kind.is_person() && !enabled(db, owner).await? {
            return Err(unavailable(absent()));
        }
        if previous.as_ref().is_some_and(|row| {
            (row.desired || row.may_be_live || row.lease_id.is_some())
                && (row.runtime_id != config.runtime_id
                    || row.workspace_id != choice.workspace_id.as_str())
        }) {
            return Err(connection_changed());
        }
        if choice
            .generation
            .is_some_and(|g| g != previous.as_ref().map_or(0, |s| s.generation))
        {
            return Err(settings_changed());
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
            return Err(updating());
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
        if additional && !multiple(db).await? {
            return Err(unavailable(single_only()));
        }
        let workspace = &choice.workspace_id;
        let binding = verify_read(state, |directory| async move {
            directory.binding(workspace.clone(), owner, kind).await
        })
        .await
        .map_err(unavailable)?
        .filter(|b| b.publish && !b.stopped)
        .ok_or_else(|| {
            unavailable(AppError::BadRequest(
                "Sharing is unavailable in this workspace.".into(),
            ))
        })?;
        if kind.is_person() && !enabled(db, owner).await? {
            return Err(unavailable(absent()));
        }
        if let Some(Review::Request(review)) = &review
            && review.binding != binding_revision(&binding)
        {
            return Err(review_changed());
        }
        let member: String = match binding.owner {
            AgentOwner::Member(id) if kind.is_person() => id.into(),
            AgentOwner::Workspace if !kind.is_person() => String::new(),
            _ => return Err(connection_changed()),
        };
        // Only an edit of this exact consent can inherit omitted fields.
        let same = previous.as_ref().filter(|s| {
            s.desired
                && s.runtime_id == config.runtime_id
                && s.workspace_id == choice.workspace_id.as_str()
                && s.owner_kind() == kind
                && s.member_id == member
        });
        let description = choice
            .description
            .as_deref()
            .map(str::trim)
            .or_else(|| same.and_then(|s| s.description.as_deref()))
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let access = choice.access.unwrap_or_else(|| {
            same.map_or(
                if kind.is_person() {
                    Assignment::Owner
                } else {
                    Assignment::Workspace
                },
                |s| s.access,
            )
        });
        if access == Assignment::Department && !super::requester::live(db).await?
            || access != Assignment::Owner && !assignment_ready(db).await?
        {
            return Err(unavailable(updating()));
        }
        if access != Assignment::Owner && choice.generation.is_none() && setup.is_none() {
            return Err(permissions_changed());
        }
        let narrower = if let Some(old) = same.filter(|_| kind.is_person()) {
            tokio::time::timeout(
                limits::DIRECTORY_TIMEOUT,
                Box::pin(personal::narrower(state, old, access)),
            )
            .await
            .unwrap_or_else(|_| Err(access_unverified()))
            .map_err(unavailable)?
        } else {
            None
        };
        Some(Target {
            leadership: choice.leadership,
            narrower,
            tools: if kind.is_person()
                && agent.kind == AgentKind::Specialist
                && choice.tools.is_none()
            {
                same.map_or(tools, |s| s.tools)
            } else {
                tools
            },
            versioned: choice.generation.is_some(),
            access,
            description,
            show_skills: choice
                .show_skills
                .unwrap_or_else(|| same.is_some_and(|s| s.show_skills)),
            show_model: choice
                .show_model
                .unwrap_or_else(|| same.is_some_and(|s| s.show_model)),
            runtime_id: config.runtime_id.clone(),
            workspace_id: choice.workspace_id.into(),
            member_id: member,
        })
    } else {
        None
    };
    if additional {
        allow_additional(db).await.map_err(unavailable)?;
    }
    let change = Change {
        keys: &state.encryption_keys,
        review,
        workspace,
        additional,
        open_goals: open_goals(db).await?,
        legacy_delete,
        setup: setup.map(|p| p.0),
        db,
        actor,
        organization,
        agent_id: id,
        agent,
        previous: previous.map(|row| row.generation),
        target,
    };
    transaction_service::run_db_only(db, &change, |tx, change| Box::pin(apply(tx, change))).await?;
    if let Some(config) = &state.guild {
        let _ = config.wake.send(());
    }
    Ok(())
}

async fn apply(tx: &mut ClientSession, change: &Change<'_>) -> AppResult<()> {
    let db = change.db;
    let actor = &change.actor.user_id;
    let owner = change.organization.as_ref().map_or(actor, |a| &a.owner);
    let id = change.agent_id;
    erasure_admission::fence_in_session(db, actor, tx).await?;
    org_membership_authority::fence_live_member(db, actor, tx).await?;
    let mut live = live_agent(owner, id);
    live.insert("name", &change.agent.name);
    if change.setup.is_some() || matches!(change.review, Some(Review::Request(_))) {
        let current = db
            .collection::<crate::models::assistant_agent::AssistantAgent>(AGENTS)
            .find_one(live.clone())
            .session(&mut *tx)
            .await?
            .ok_or_else(absent)?;
        if let Some(ticket) = change.setup {
            ticket.check_agent(&current)?;
        }
        if let Some(Review::Request(review)) = &change.review {
            review.check_agent(&current)?;
        }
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
    // The agent write above serializes concurrent first choices, even when
    // the old index is absent. Never upgrade a first choice on transaction retry.
    if (change.previous.is_none() || change.additional || change.legacy_delete)
        && shares
            .find_one(doc! {"agent_id":id,"workspace_id":{"$ne":&change.workspace}})
            .session(&mut *tx)
            .await?
            .is_some()
    {
        if change.legacy_delete {
            return Err(choose_workspace());
        }
        if !change.additional || !multiple(db).await? {
            return Err(if matches!(change.review, Some(Review::Request(_))) {
                AppError::SecurityReadinessUnavailable
            } else {
                single_only()
            });
        }
    }
    let old = shares
        .find_one(doc! {"agent_id":id,"workspace_id":&change.workspace})
        .session(&mut *tx)
        .await?;
    if old.as_ref().is_some_and(|r| {
        &r.user_id != owner || r.organization.is_some() != change.organization.is_some()
    }) {
        return Err(absent());
    }
    if old.as_ref().map(|r| r.generation) != change.previous {
        return Err(settings_changed());
    }
    if let Some(Review::Request(review)) = &change.review {
        review.check_current(old.as_ref())?;
    }
    if let Some(t) = &change.target
        && let Some(remote) = &t.leadership
        && !old.as_ref().is_some_and(|s| {
            s.desired
                && s.status == Status::Active
                && s.remote_id.as_ref() == Some(remote)
                && s.ended_generation != Some(s.generation)
                && s.observed_generation == Some(s.generation)
                && s.member_id == t.member_id
                && s.runtime_id == t.runtime_id
                && s.access == t.access
                && (change.setup.is_some() || s.tools != Tools::ReadAndCreate)
        })
    {
        return Err(permissions_changed());
    }
    let consent = match &change.organization {
        Some(approval) => approval.confirm(db, tx, change, old.as_ref()).await?,
        None => None,
    };
    let allowance = limits::allowance(if change.organization.is_some() {
        OwnerKind::Organization
    } else {
        OwnerKind::Person
    });
    let (workspace, tools, generation) = if let Some(target) = &change.target {
        let now = Utc::now();
        let mut row = old.unwrap_or_else(|| Share {
            id: Uuid::new_v4().to_string(),
            user_id: owner.clone(),
            agent_id: id.into(),
            runtime_id: target.runtime_id.clone(),
            workspace_id: target.workspace_id.clone(),
            member_id: target.member_id.clone(),
            organization: None,
            remote_id: None,
            desired: false,
            pending_request: None,
            tools: Tools::Off,
            access: Assignment::Owner,
            description: None,
            show_skills: false,
            show_model: false,
            generation: 0,
            sync_revision: 0,
            observed_generation: None,
            observed_publication: None,
            ended_generation: None,
            handle_hash: None,
            status: Status::Archived,
            may_be_live: false,
            lease_id: None,
            lease_until: None,
            due_at: None,
            created_at: now,
            updated_at: now,
        });
        let same_identity = row.runtime_id == target.runtime_id
            && row.workspace_id == target.workspace_id
            && row.member_id == target.member_id;
        if !same_identity {
            // putAgent addresses this exact (workspace, runtime, external
            // agent) and authenticates the owner by subject. A fresh choice
            // for that tuple can replace the inactive member reference. Keep
            // the remote identity and any cleanup obligation until confirmed.
            let rebind = row.desired
                && target.versioned
                && change.setup.is_none()
                && row.runtime_id == target.runtime_id
                && row.workspace_id == target.workspace_id;
            if row.lease_id.is_some() {
                return Err(saving());
            }
            if !rebind && (row.desired || row.may_be_live) {
                return Err(connection_changed());
            }
            if !rebind {
                row.remote_id = None;
            }
            row.observed_generation = None;
            row.observed_publication = None;
            row.runtime_id.clone_from(&target.runtime_id);
            role::remove(db, tx, &row).await?;
            row.workspace_id.clone_from(&target.workspace_id);
            row.member_id.clone_from(&target.member_id);
        }
        if row.desired
            && same_identity
            && row.organization.is_some()
            && consent.is_some()
            && row.member_id.is_empty()
        {
            continuation::transfer(db, tx, &row, Some((target.tools, change.keys))).await?;
        } else if row.desired
            && same_identity
            && row.organization.is_none()
            && row.ended_generation != Some(row.generation)
            && row.continues_registration()
            && matches!(
                row.status,
                Status::Active | Status::Pending | Status::Retrying | Status::Disabled
            )
        {
            Box::pin(personal::transfer(
                db,
                tx,
                &row,
                target.tools,
                target.narrower.as_ref(),
            ))
            .await?;
            if !matches!(change.review, Some(Review::Request(_))) {
                row.observed_generation = Some(row.generation + 1);
            }
            row.sync_revision += 1;
        } else if row.desired {
            super::worker::authorization::invalidate(
                db,
                tx,
                doc! {"user_id":owner,"agent_id":id,"workspace_id":&change.workspace},
            )
            .await?;
        }
        if row.generation > 0 && (!row.desired || !same_identity) {
            row.ended_generation = Some(row.generation);
        }
        row.organization = consent;
        row.generation += 1;
        if let Some(Review::Reconnect(review)) = &change.review {
            review.schedule(db, tx, &row).await?;
        }
        row.desired = true;
        row.tools = target.tools;
        row.access = target.access;
        row.description.clone_from(&target.description);
        row.show_skills = target.show_skills;
        row.show_model = target.show_model;
        row.pending_request = match &change.review {
            Some(Review::Request(review)) => Some(review.commit(db, tx, &row).await?),
            _ => None,
        };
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
        revoke_matching(
            db,
            tx,
            doc! {"user_id":owner,"agent_id":id,"workspace_id":&row.workspace_id,"desired":true},
        )
        .await?;
        (row.workspace_id, Tools::Off, row.generation + 1)
    };
    let slots = super::capacity::slots(db, owner, Some(&mut *tx)).await?;
    let turns = if super::worker::leads(db, &mut *tx, owner, id).await? {
        slots
    } else {
        limits::TURNS_PER_AGENT
    };
    let intent = audit_service::required::intent(
        Some(&change.actor),
        "assistant.guild.consent",
        Some(json!({
            "owner_id":owner, "agent_id":id, "workspace_id":workspace, "generation":generation,
            "has_description":change.target.as_ref().is_some_and(|t|t.description.is_some()),
            "show_skills":change.target.as_ref().is_some_and(|t|t.show_skills),
            "show_model":change.target.as_ref().is_some_and(|t|t.show_model),
            "shared":change.target.is_some(), "tools":tools, "policy_version":3,
            "access":change.target.as_ref().map(|t|t.access),
            "child_without_card":tools == Tools::ReadAndCreate, "requires_assignment_access":true,
            "held_parent_only":true, "creation_class":"change", "ask_every_time_wins":true,
            "organization":change.organization.is_some(),
            "permission_mode":change.organization.as_ref().and_then(|a| a.publication.as_ref()).map(|p|p.mode),
            "confirmation":"agent_mode", "card_required":"authorization_pause",
            "max_depth":limits::MAX_DEPTH, "max_children":limits::CHILDREN_PER_PARENT,
            "max_descendants":limits::DESCENDANTS_PER_ROOT, "starts_per_root":limits::STARTS_PER_ROOT,
            "starts_per_hour":allowance.work_hour, "starts_per_day":allowance.work_day,
            "active_per_owner":slots, "active_per_agent":turns,
            "open_goals_per_agent":change.open_goals,
            "run_minutes":limits::RUN_MINUTES,
        })),
    )?;
    if let Some(ticket) = change.setup {
        ticket.commit(db, tx, &generation.to_string()).await?;
    }
    security_effect_service::enqueue_in_session(db, tx, &[intent]).await
}

pub(crate) async fn settle_in_session(
    db: &Database,
    tx: &mut ClientSession,
    row: &Share,
    fence: &bson::Document,
    update: &bson::Document,
) -> AppResult<bool> {
    let result = db
        .collection::<Share>(COLLECTION_NAME)
        .update_one(fence.clone(), update.clone())
        .session(&mut *tx)
        .await?;
    if result.matched_count == 0 {
        return Ok(false);
    }
    let fields = update
        .get_document("$set")
        .map_err(|_| settings_changed())?;
    if fields.contains_key("ended_generation") || matches!(fields.get_bool("desired"), Ok(false)) {
        role::remove(db, tx, row).await?;
    }
    Ok(true)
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
    revoke_matching(db, tx, filter).await
}

/// End personal consent in just the workspace that confirmed departure.
/// Also retire unpublished choices, which have no remote archive to observe.
pub(crate) async fn departed(db: &Database, owner: &str, workspace: &WorkspaceId) -> AppResult<()> {
    let scope = (db, owner, workspace.as_str());
    transaction_service::run_db_only(db, &scope, |tx, &(db, owner, workspace)| {
        Box::pin(async move {
            revoke_matching(
                db,
                tx,
                doc! {
                    "user_id":owner,"workspace_id":workspace,"organization":null,
                    "owner_kind":{"$in":[null,"person"]},"desired":true
                },
            )
            .await
        })
    })
    .await
}

async fn revoke_matching(
    db: &Database,
    tx: &mut ClientSession,
    filter: bson::Document,
) -> AppResult<()> {
    role::revoke(db, tx, &filter).await?;
    let mut pending = filter.clone();
    pending.remove("desired");
    super::worker::authorization::invalidate(db, tx, pending).await?;
    db.collection::<Share>(COLLECTION_NAME)
        .update_many(
            filter,
            doc! {
                "$unset":{"pending_request":""},
                "$set":{"desired":false,"tools":"off","access":"owner","status":"archiving",
                    "description":null,"show_model":false,"show_skills":false},
                "$inc":{"generation":1_i64}, "$currentDate":{"due_at":true,"updated_at":true}
            },
        )
        .session(tx)
        .await?;
    Ok(())
}

/// Explicit policy narrowing pauses outstanding work. Automatic
/// departure pruning never invokes this transition.
pub(crate) async fn suspend_in_session(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    agent: &str,
) -> AppResult<()> {
    let shares = db.collection::<Share>(COLLECTION_NAME);
    let mut cursor = shares
        .find(doc! {"user_id":owner,"agent_id":agent,"desired":true,
        "member_id":"","organization.requires_confirmation":false})
        .session(&mut *tx)
        .await?;
    while let Some(share) = cursor.next(&mut *tx).await.transpose()? {
        continuation::transfer(db, tx, &share, None).await?;
        shares
            .update_one(
                doc! {"_id":&share.id,"generation":share.generation},
                doc! {"$set":{"organization.requires_confirmation":true,"status":"paused"},
                "$inc":{"generation":1_i64},"$currentDate":{"updated_at":true,"due_at":true}},
            )
            .session(&mut *tx)
            .await?;
    }
    Ok(())
}

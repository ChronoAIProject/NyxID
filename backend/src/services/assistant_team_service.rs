//! NyxBot agents: the owner's single personal agent (NyxBot, their chief of
//! staff) and persistent specialist agents created by the owner or by NyxBot.
//!
//! An agent is a durable identity with its own grants, memory and threads.
//! Every thread is an ordinary NyxAgent conversation with its own key: NyxBot
//! threads run with Full access, specialist threads carry exactly their
//! agent's grants and ask NyxBot for anything else. Starting turns and waking
//! agents needs the HTTP proxy and lives in `handlers::assistant_team`; this
//! module owns the durable state.
use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
    options::ReturnDocument,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

use crate::{
    crypto::aes::EncryptionKeys,
    errors::{AppError, AppResult},
    models::{
        assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
        assistant_agent::{
            AgentGrants, AgentKind, AssistantAgent, COLLECTION_NAME as AGENTS, GuestAccess,
            MAX_DISPLAY_NAME_CHARS, MAX_MEMORY_NOTE_CHARS, MAX_MEMORY_NOTES, MAX_PERSONA_CHARS,
            MAX_VOICE_INSTRUCTIONS_CHARS, MemoryNote,
        },
        assistant_conversation::{
            AccessMode, AgentEvent, AgentRole, AssistantConversation,
            COLLECTION_NAME as CONVERSATIONS, GallerySkillLaunch,
        },
        assistant_message::{AssistantMessage, COLLECTION_NAME as MESSAGES},
    },
    services::{
        api_key_mutation_service as transactions,
        assistant_activity::{ActivityState, ThreadActivity},
        assistant_agent_credential_service::{self as credentials, KeyAuthority},
        assistant_model_policy as model_policy,
        assistant_nyxagent::{self as engine, excerpt, identifier, live_turn},
        assistant_settings_service, audit_service, key_service, mcp_service,
        node_ws_manager::NodeWsManager,
    },
};

pub(crate) mod operations;

pub const NYXBOT_NAME: &str = "NyxBot";
pub const MAX_NAME_CHARS: usize = 32;
pub const MAX_DESCRIPTION_CHARS: usize = 2048;
pub const MAX_GRANT_TARGETS: usize = 32;
/// Archive discovery is bounded separately from the complete live roster.
pub const DESTROYED_AGENT_LIMIT: usize = 200;
/// Loop guards for server-started event turns.
pub const EVENT_TURNS_PER_HOUR: u64 = 20;
/// Channel turns run at once for one owner, across all their bots and chats,
/// separately from browser turns.
pub const CHANNEL_TURNS_PER_OWNER: u32 = 4;
pub const MAX_EVENT_STREAK: i32 = 3;
/// Bounded like `nyx__wait_for_connection`, below NyxAgent's 150 s call timeout.
pub const MAX_WAIT_SECS: u64 = 120;
pub const READ_LIMIT: i64 = 20;
pub const REPLY_EXCERPT_CHARS: usize = 2000;
/// Instructions carry at most this much of an agent's memory.
pub const MEMORY_NOTE_BUDGET: usize = 6000;

/// Names that would read as someone else in a transcript or mention.
const RESERVED_NAMES: &[&str] = &["user", "nyxbot", "nyxid", "owner", "system"];

pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !RESERVED_NAMES.contains(&name)
        && name.len() <= MAX_NAME_CHARS
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && name.as_bytes()[0].is_ascii_alphanumeric()
}

pub struct OtherThreadExcerpt {
    pub thread_id: String,
    pub turn_id: String,
    pub title: String,
    pub question: Option<String>,
    pub question_key: Option<String>,
}

/// Bounded duplicate-work discovery, not proof of execution progress.
pub async fn in_progress(
    db: &Database,
    owner: &str,
    agent_id: &str,
    exclude: &str,
) -> AppResult<Vec<OtherThreadExcerpt>> {
    let fresh = bson::DateTime::from_chrono(
        Utc::now() - chrono::Duration::seconds(super::assistant_nyxagent::ACTIVE_TURN_TTL_SECS),
    );
    let rows: Vec<bson::Document> = db
        .collection::<bson::Document>(CONVERSATIONS)
        .find(
            doc! {"user_id": owner, "agent_id": agent_id, "_id": {"$ne": exclude},
            "collaboration": bson::Bson::Null, "guest_model_setup":{"$ne":true}, "group_id": bson::Bson::Null,
            "channel": bson::Bson::Null,
            "$or": [{"guest_turn": false}, {"guest_turn": {"$exists": false}}],
            "active_turn.started_at": {"$gt": fresh}},
        )
        .projection(doc! {"title": 1, "active_turn.turn_id": 1, "active_turn.question": 1, "active_turn.question_key": 1})
        .limit(5)
        .await?
        .try_collect()
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let turn = row.get_document("active_turn").ok();
            OtherThreadExcerpt {
                thread_id: row.get_str("_id").unwrap_or_default().to_owned(),
                turn_id: turn
                    .and_then(|turn| turn.get_str("turn_id").ok())
                    .unwrap_or_default()
                    .to_owned(),
                title: row.get_str("title").unwrap_or_default().to_owned(),
                question: turn
                    .and_then(|turn| turn.get_str("question").ok())
                    .map(str::to_owned),
                question_key: turn
                    .and_then(|turn| turn.get_str("question_key").ok())
                    .map(str::to_owned),
            }
        })
        .collect())
}

pub(crate) fn specialist_settled_event(
    source: &AssistantConversation,
    agent: &AssistantAgent,
    turn: &crate::models::assistant_conversation::ActiveTurn,
    text: &str,
    error_code: Option<&str>,
    created_at: DateTime<Utc>,
) -> AgentEvent {
    let status = match error_code {
        None => "replied".to_owned(),
        Some("cancelled") => "was stopped".to_owned(),
        Some(code) => format!("failed ({code})"),
    };
    let note = format!(
        "Specialist {} {status}. Reply excerpt: \"{}\" Read more with nyxid__read_subagent (agent ID {}).",
        super::assistant_nyxagent::identifier(&agent.name),
        super::assistant_nyxagent::excerpt(text, 1200).replace('"', "'"),
        agent.id
    );
    let mut report = event("subagent_settled", note, Some(&agent.id))
        .for_invocation(turn.invocation_id.as_deref());
    report.source_owner_id = Some(
        super::org_agent_service::ordinary_member_org(source)
            .unwrap_or(&source.user_id)
            .to_owned(),
    );
    report.set_source_member_use(source.member_use);
    report.id.clone_from(&turn.turn_id);
    report.created_at = created_at;
    report.execution_task.clone_from(&turn.execution_task);
    report
}

/// An unbound event: it proves nothing about NyxBot involvement.
pub fn event(kind: &str, text: String, agent_id: Option<&str>) -> AgentEvent {
    AgentEvent {
        source_owner_id: None,
        source_org_use_revision: 0,
        source_eligibility_revision: 0,
        member_use: Default::default(),
        channel_bot: None,
        channel_message: None,
        wake: None,
        guild_input: None,
        automation_work: None,
        execution_task: None,
        channel_contexts: Vec::new(),
        delegated_result: None,
        media_event_ids: Vec::new(),
        media_declared: None,
        media_sent_at: None,
        invocation_id: None,
        id: Uuid::new_v4().to_string(),
        kind: kind.into(),
        text,
        agent_id: agent_id.map(str::to_owned),
        question_key: None,
        reply_to: Vec::new(),
        source_event_ids: Vec::new(),
        bound: false,
        report_to: None,
        created_at: Utc::now(),
    }
}

/// An event whose producer proved `report_to` from a validated source; `None`
/// proves new owner work.
pub fn bound_event(
    kind: &str,
    text: String,
    agent_id: Option<&str>,
    report_to: Option<&str>,
) -> AgentEvent {
    event(kind, text, agent_id).bound_to(report_to)
}

fn not_found() -> AppError {
    AppError::NotFound("Agent not found".into())
}

pub fn is_duplicate(error: &mongodb::error::Error) -> bool {
    matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Write(
        mongodb::error::WriteFailure::WriteError(write)) if write.code == 11000)
}

// ---------------------------------------------------------------------------
// Agents
// ---------------------------------------------------------------------------

/// The owner's NyxBot, created on first use. A unique index keeps it single.
pub async fn ensure_nyxbot(db: &Database, owner: &str) -> AppResult<AssistantAgent> {
    let collection = db.collection::<AssistantAgent>(AGENTS);
    if let Some(agent) = collection
        .find_one(doc! {"user_id": owner, "kind": "nyxbot"})
        .await?
    {
        return Ok(agent);
    }
    if db
        .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id": owner, "user_type": "org"})
        .await?
        .is_some()
    {
        return Err(AppError::Forbidden(
            "Organizations cannot own NyxBot".into(),
        ));
    }
    let mut agent = nyxbot_profile(owner, engine::DEFAULT_MODEL.into());
    if super::assistant_model_policy::active(db, owner).await? {
        agent.model_choice = Some(super::assistant_model_policy::AUTO.into());
    }
    let context = (db.clone(), owner.to_owned(), agent);
    super::transaction_service::run_db_only(db, &context, |session, (db, owner, agent)| {
        Box::pin(async move {
            super::erasure_admission::fence_in_session(db, owner, session).await?;
            let collection = db.collection::<AssistantAgent>(AGENTS);
            if let Some(winner) = collection
                .find_one(doc! {"user_id":owner,"kind":"nyxbot"})
                .session(&mut *session)
                .await?
            {
                return Ok(winner);
            }
            collection.insert_one(agent).session(session).await?;
            Ok(agent.clone())
        })
    })
    .await
}

fn nyxbot_profile(owner: &str, model: String) -> AssistantAgent {
    let now = Utc::now();
    AssistantAgent {
        org_maintainer_user_ids: None,
        channel_link_revision: 0,
        coordinator_workspaces: Vec::new(),
        org_user_ids: None,
        org_access_revision: 0,
        org_use_revision: 0,
        org_maintain_revision: 0,
        channel_checking_notice: false,
        skills: Vec::new(),
        skills_revision: 0,
        system_skill_overrides: Default::default(),
        skillsets: Vec::new(),
        skillset_metadata: Default::default(),
        skill_metadata: BTreeMap::new(),
        machine_access: Some(Box::default()),
        machine_node_ids: Vec::new(),
        saved_login_ids: Vec::new(),
        id: Uuid::new_v4().to_string(),
        user_id: owner.into(),
        kind: AgentKind::Nyxbot,
        name: NYXBOT_NAME.into(),
        description: String::new(),
        specialty: None,
        grants: AgentGrants::default(),
        guest_access: BTreeMap::new(),
        guest_operation_scopes: Default::default(),
        guest_operation_scope_revisions: Default::default(),
        operation_scopes: Default::default(),
        operation_scope_revisions: Default::default(),
        created_by: "user".into(),
        model,
        model_choice: None,
        reasoning_effort: None,
        owner_model_route: None,
        guest_model_notices: Default::default(),
        guest_approval_refusals: Default::default(),
        access_mode_override: None,
        home_conversation_id: None,
        memory: Vec::new(),
        display_name: None,
        avatar: None,
        persona: None,
        voice_instructions: None,
        destroyed_at: None,
        created_at: now,
        updated_at: now,
    }
}

/// Group admission already holds this owner's fence. Creating a missing
/// NyxBot must share that transaction instead of waiting on a nested writer.
pub(crate) async fn ensure_nyxbot_in_session(
    db: &Database,
    owner: &str,
    session: &mut mongodb::ClientSession,
) -> AppResult<AssistantAgent> {
    let collection = db.collection::<AssistantAgent>(AGENTS);
    if let Some(agent) = collection
        .find_one(doc! {"user_id": owner, "kind": "nyxbot"})
        .session(&mut *session)
        .await?
    {
        return Ok(agent);
    }
    if db
        .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id": owner, "user_type": "org"})
        .session(&mut *session)
        .await?
        .is_some()
    {
        return Err(AppError::Forbidden(
            "Organizations cannot own NyxBot".into(),
        ));
    }
    super::erasure_admission::fence_in_session(db, owner, session).await?;
    let mut agent = nyxbot_profile(owner, engine::DEFAULT_MODEL.into());
    if super::assistant_model_policy::active(db, owner).await? {
        agent.model_choice = Some(super::assistant_model_policy::AUTO.into());
    }
    collection.insert_one(&agent).session(session).await?;
    Ok(agent)
}

/// An agent of the owner by ID.
pub async fn agent(db: &Database, owner: &str, id: &str) -> AppResult<AssistantAgent> {
    if Uuid::parse_str(id).is_err() {
        return Err(not_found());
    }
    let agent = db
        .collection::<AssistantAgent>(AGENTS)
        .find_one(doc! {"_id": id})
        .await?
        .ok_or_else(not_found)?;
    if owner != agent.user_id {
        if agent.is_nyxbot() {
            return Err(not_found());
        }
        let acl = super::org_agent_service::access(db, owner, &agent.user_id).await?;
        if !acl.can_read() {
            // Organization agents are visible only through the organization's
            // live read ACL.  Do not run the personal sharing evaluator for an
            // organization owner: besides doing unnecessary sharing reads, it
            // changes the established not-found contract for outsiders to the
            // personal "Shared agent not found" error.
            let owner_is_org = db
                .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
                .find_one(doc! {"_id": &agent.user_id, "user_type": "org"})
                .await?
                .is_some();
            if owner_is_org {
                return Err(not_found());
            }
            super::shared_agent_service::require(db, owner, &agent).await?;
        }
    }
    Ok(agent)
}

pub async fn maintained_agent(db: &Database, actor: &str, id: &str) -> AppResult<AssistantAgent> {
    let agent = agent(db, actor, id).await?;
    super::org_agent_service::require_maintain(db, actor, &agent).await?;
    Ok(agent)
}

/// A specialist by ID or name; a live agent wins over a destroyed namesake.
pub async fn specialist(db: &Database, owner: &str, name_or_id: &str) -> AppResult<AssistantAgent> {
    if Uuid::parse_str(name_or_id).is_ok() {
        let agent = agent(db, owner, name_or_id).await?;
        return if agent.is_nyxbot() {
            Err(not_found())
        } else {
            Ok(agent)
        };
    }
    let filter = if valid_name(name_or_id) {
        doc! {"user_id": owner, "kind": "specialist", "name": name_or_id}
    } else {
        return Err(not_found());
    };
    db.collection::<AssistantAgent>(AGENTS)
        .find_one(filter)
        .sort(doc! {"destroyed_at": 1, "created_at": -1})
        .await?
        .ok_or_else(not_found)
}

/// A live specialist by ID or name.
pub async fn live_specialist(
    db: &Database,
    owner: &str,
    name_or_id: &str,
) -> AppResult<AssistantAgent> {
    let agent = specialist(db, owner, name_or_id).await?;
    if agent.destroyed_at.is_some() {
        return Err(AppError::Conflict("That agent was destroyed".into()));
    }
    Ok(agent)
}

/// Pin a personal NyxBot memory selector to the agent used for the write.
/// Organization selectors have already been resolved by the caller.
pub(crate) async fn normalize_memory_agent(
    db: &Database,
    chat: &super::assistant_acknowledgement_service::ChatAuthority,
    args: &mut serde_json::Value,
) -> AppResult<()> {
    let Some(selector) = args.get("agent").and_then(serde_json::Value::as_str) else {
        return Ok(());
    };
    if selector == chat.agent_name {
        args["agent"] = chat.agent_id.clone().into();
    } else if chat.is_orchestrator()
        && args.get("org").is_none()
        && Uuid::parse_str(selector).is_err()
    {
        let agent = live_specialist(db, &chat.user_id, selector).await?;
        args["agent"] = agent.id.into();
    }
    Ok(())
}

/// Resolve a specialist that the acting person may delegate work to.
///
/// Personal specialists keep their historical name/ID behaviour and always
/// win. Organization specialists are considered only when the org-agent flag
/// is enabled for this person and their live membership grants `can_proxy()`.
/// A qualified selector is `org-slug/agent-name`; an unqualified org match
/// must be unique so a name can never silently target the wrong organization.
pub async fn delegable_specialist(
    db: &Database,
    actor: &str,
    selector: &str,
) -> AppResult<AssistantAgent> {
    // Reuse the original lookup (including destroyed personal history and
    // live-name precedence). ID lookup can return an org profile, so use ACL
    // and the rollout flag must both be checked before returning it.
    match specialist(db, actor, selector).await {
        Ok(agent) => {
            if agent.user_id != actor {
                let access =
                    super::org_agent_service::resolve_agent_access(db, actor, &agent).await?;
                if access.as_ref().is_none_or(|a| a.shared().is_none()) {
                    super::org_agent_service::require_creation_enabled(db, actor).await?;
                }
            }
            return Ok(agent);
        }
        Err(AppError::NotFound(_)) => {}
        Err(error) => return Err(error),
    }

    let mut usable =
        admitted_organization_specialists(db, actor, selector, OrgAgentAdmission::Use).await?;
    let shared = super::shared_agent_service::load(db, actor, None).await?;
    usable.extend(
        shared
            .agents
            .into_values()
            .filter(|a| {
                selector == a.agent().name
                    || selector == format!("{}/{}", a.owner(), a.agent().name)
            })
            .map(|a| a.agent().clone()),
    );
    match usable.len() {
        0 => Err(not_found()),
        1 => Ok(usable.pop().expect("one candidate")),
        _ => {
            let mut choices = Vec::with_capacity(usable.len());
            for agent in &usable {
                choices.push(qualified_name(db, agent).await?);
            }
            choices.sort();
            Err(AppError::ValidationError(format!(
                "Agent name is ambiguous; use one of: {}",
                choices.join(", ")
            )))
        }
    }
}

#[derive(Clone, Copy)]
enum OrgAgentAdmission {
    Use,
    Read,
}

impl OrgAgentAdmission {
    async fn require_enabled(self, db: &Database, actor: &str) -> AppResult<()> {
        match self {
            Self::Use => super::org_agent_service::require_creation_enabled(db, actor).await,
            Self::Read => Ok(()),
        }
    }

    async fn admit(self, db: &Database, actor: &str, agent: &AssistantAgent) -> AppResult<()> {
        match self {
            Self::Use => super::org_agent_service::require_use(db, actor, agent).await,
            Self::Read => {
                if super::org_agent_service::access(db, actor, &agent.user_id)
                    .await?
                    .can_read()
                {
                    Ok(())
                } else {
                    Err(not_found())
                }
            }
        }
    }
}

/// Whether a bare or qualified name matches any readable organization specialist.
/// Channel targets need no ambiguity selection because every match is refused.
pub async fn names_readable_organization_specialist(
    db: &Database,
    actor: &str,
    selector: &str,
) -> AppResult<bool> {
    match admitted_organization_specialists(db, actor, selector, OrgAgentAdmission::Read).await {
        Ok(agents) => Ok(!agents.is_empty()),
        Err(AppError::NotFound(_)) => Ok(false),
        Err(error) => Err(error),
    }
}

async fn admitted_organization_specialists(
    db: &Database,
    actor: &str,
    selector: &str,
    admission: OrgAgentAdmission,
) -> AppResult<Vec<AssistantAgent>> {
    if let Some((org_selector, agent_selector)) = selector.split_once('/') {
        if org_selector.is_empty() || agent_selector.is_empty() {
            return Err(not_found());
        }
        admission.require_enabled(db, actor).await?;
        let owner = super::org_agent_service::resolve_org_selector(db, actor, org_selector).await?;
        let agent = db
            .collection::<AssistantAgent>(AGENTS)
            .find_one(doc! {
                "user_id": &owner,
                "kind": "specialist",
                "destroyed_at": bson::Bson::Null,
                "$or": [{"_id": agent_selector}, {"name": agent_selector}],
            })
            .await?
            .ok_or_else(not_found)?;
        admission.admit(db, actor, &agent).await?;
        return Ok(vec![agent]);
    }

    if !valid_name(selector) {
        return Err(not_found());
    }
    let owners = super::org_agent_service::visible_owners(db, actor).await?;
    let org_owners: Vec<_> = owners.into_iter().filter(|owner| owner != actor).collect();
    if org_owners.is_empty() {
        return Err(not_found());
    }
    let candidates: Vec<AssistantAgent> = db
        .collection::<AssistantAgent>(AGENTS)
        .find(doc! {
            "user_id": {"$in": &org_owners}, "kind": "specialist",
            "name": selector, "destroyed_at": bson::Bson::Null,
        })
        .await?
        .try_collect()
        .await?;

    if candidates.is_empty() {
        return Err(not_found());
    }
    admission.require_enabled(db, actor).await?;

    let mut usable = Vec::with_capacity(candidates.len());
    for agent in candidates {
        match admission.admit(db, actor, &agent).await {
            Ok(()) => usable.push(agent),
            Err(error)
                if error.is_forbidden()
                    || (matches!(admission, OrgAgentAdmission::Read)
                        && matches!(error, AppError::NotFound(_))) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(usable)
}

async fn qualified_name(db: &Database, agent: &AssistantAgent) -> AppResult<String> {
    let owner = db
        .collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id": &agent.user_id})
        .await?;
    let prefix = owner
        .as_ref()
        .and_then(|user| user.slug.as_deref())
        .unwrap_or(&agent.user_id);
    Ok(format!("{prefix}/{}", agent.name))
}

/// All visible live agents (NyxBot first, then oldest first), followed by the
/// most recently destroyed agents. Archives never consume live roster slots.
pub async fn agents(
    db: &Database,
    owner: &str,
    include_destroyed: bool,
) -> AppResult<Vec<AssistantAgent>> {
    Ok(agent_roster(db, owner, include_destroyed).await?.0)
}

async fn agent_roster(
    db: &Database,
    owner: &str,
    include_destroyed: bool,
) -> AppResult<(Vec<AssistantAgent>, bool)> {
    let owners = super::org_agent_service::visible_owners(db, owner).await?;
    roster_for_owners(db, owner, include_destroyed, owners).await
}

pub(crate) async fn conversation_agents(
    db: &Database,
    owner: &str,
    memberships: &[crate::models::org_membership::OrgMembership],
) -> AppResult<Vec<AssistantAgent>> {
    let owners =
        super::org_agent_service::visible_membership_owners(db, owner, memberships).await?;
    let (mut agents, _) = roster_for_owners(db, owner, true, owners).await?;
    if !agents.iter().any(|a| a.user_id == owner && a.is_nyxbot()) {
        agents.insert(0, ensure_nyxbot(db, owner).await?);
    }
    Ok(agents)
}

async fn roster_for_owners(
    db: &Database,
    owner: &str,
    include_destroyed: bool,
    owners: Vec<String>,
) -> AppResult<(Vec<AssistantAgent>, bool)> {
    let scope =
        doc! {"user_id": {"$in": owners}, "$or": [{"user_id": owner}, {"kind": "specialist"}]};
    let collection = db.collection::<AssistantAgent>(AGENTS);
    let mut live_filter = scope.clone();
    live_filter.insert("destroyed_at", bson::Bson::Null);
    let mut rows: Vec<AssistantAgent> = collection
        .find(live_filter)
        .sort(doc! {"created_at": 1, "_id": 1})
        .await?
        .try_collect()
        .await?;
    rows.sort_by_key(|agent| !agent.is_nyxbot());
    if !include_destroyed {
        return Ok((rows, false));
    }
    let mut archive_filter = scope;
    archive_filter.insert("destroyed_at", doc! {"$ne": bson::Bson::Null});
    let mut archive: Vec<AssistantAgent> = collection
        .find(archive_filter)
        .sort(doc! {"destroyed_at": -1, "_id": -1})
        .limit((DESTROYED_AGENT_LIMIT + 1) as i64)
        .await?
        .try_collect()
        .await?;
    let truncated = archive.len() > DESTROYED_AGENT_LIMIT;
    archive.truncate(DESTROYED_AGENT_LIMIT);
    // A live row destroyed between the two reads must not appear twice.
    let live_ids: HashSet<_> = rows.iter().map(|row| row.id.clone()).collect();
    rows.extend(
        archive
            .into_iter()
            .filter(|row| !live_ids.contains(&row.id)),
    );
    Ok((rows, truncated))
}

/// The agent a thread belongs to; legacy rows belong to the owner's NyxBot.
pub async fn agent_for_conversation(
    db: &Database,
    row: &AssistantConversation,
) -> AppResult<AssistantAgent> {
    if row.active_turn.is_some()
        && let Some(access) = Box::pin(super::guild::organization::conversation(db, row)).await?
    {
        return access
            .agent(
                db,
                &row.user_id,
                row.agent_id
                    .as_deref()
                    .ok_or(AppError::AssistantTurnRequired)?,
            )
            .await;
    }
    if let Some(access) = super::org_channel_service::conversation_access(db, row).await? {
        let mut agent = access
            .channel()
            .ok_or_else(super::org_channel_service::denied)?
            .agent()
            .clone();
        if row.guest_turn {
            agent.memory.clear();
            agent.machine_node_ids.clear();
            agent.saved_login_ids.clear();
            agent.machine_access = None;
            agent.home_conversation_id = None;
            agent.grants.account_read = false;
        }
        return Ok(agent);
    }

    if row.collaboration.is_some() {
        return Box::pin(super::collaboration_group_service::runtime::agent_for_thread(db, row))
            .await;
    }
    match row.agent_id.as_deref() {
        Some(id) => {
            let mut agent = agent(db, &row.user_id, id).await?;
            let access =
                super::org_agent_service::resolve_agent_access(db, &row.user_id, &agent).await?;
            if let Some(shared) = access.as_ref().and_then(|a| a.shared()) {
                super::assistant_group_service::check_shared_surface(row)?;
                if row.group_id.is_some() {
                    super::org_group_service::check_thread_participation(
                        db,
                        row,
                        access.as_ref().expect("shared access"),
                    )
                    .await?;
                }
                agent.memory = shared.team_memory().to_vec();
                agent.memory.extend(
                    super::shared_agent_service::private_notes(db, &row.user_id, id).await?,
                );
                agent.machine_node_ids.clear();
                agent.machine_access = None;
                agent.saved_login_ids.clear();
                agent.guest_access.clear();
                agent.grants.account_read = false;
                agent.home_conversation_id = None;
                agent.access_mode_override = None;
            }
            if agent.user_id != row.user_id && (row.guest_turn || row.channel.is_some()) {
                return Err(AppError::Forbidden(
                    "Organization agents require a private member thread".into(),
                ));
            }
            Ok(agent)
        }
        None => ensure_nyxbot(db, &row.user_id).await,
    }
}

/// An agent's own threads. Hidden group member threads are the group's, not
/// the agent's, and never listed as threads.
pub fn thread_filter_for(actor: &str, agent: &AssistantAgent) -> bson::Document {
    let mut filter = if agent.is_nyxbot() {
        doc! {"user_id": actor, "collaboration": bson::Bson::Null, "guest_model_setup":{"$ne":true}, "group_id": bson::Bson::Null,
            "channel.org_execution":{"$exists":false},"voice_parent_conversation_id": bson::Bson::Null, "$or": [
            {"agent_id": &agent.id}, {"agent_id": bson::Bson::Null},
        ]}
    } else {
        doc! {"user_id": actor, "agent_id": &agent.id, "collaboration": bson::Bson::Null, "guest_model_setup":{"$ne":true}, "group_id": bson::Bson::Null,
        "channel.org_execution":{"$exists":false},"voice_parent_conversation_id": bson::Bson::Null}
    };
    filter.extend(doc! {"guild_run_id":null, "active_turn.guild":null});
    filter
}

/// Threads of an agent, newest first. Legacy rows count as NyxBot threads.
#[cfg(test)]
pub async fn threads(
    db: &Database,
    agent: &AssistantAgent,
    limit: i64,
) -> AppResult<Vec<AssistantConversation>> {
    threads_for(db, &agent.user_id, agent, limit).await
}

pub async fn threads_for(
    db: &Database,
    actor: &str,
    agent: &AssistantAgent,
    limit: i64,
) -> AppResult<Vec<AssistantConversation>> {
    super::org_agent_service::require_use(db, actor, agent).await?;
    Ok(db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find(thread_filter_for(actor, agent))
        .sort(doc! {"updated_at": -1})
        .limit(limit)
        .await?
        .try_collect()
        .await?)
}

/// Create a thread row (no turn yet) with its key and credential, and make
/// it the agent's home when it has none.
pub(crate) async fn create_thread_for(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &str,
    agent: &AssistantAgent,
    title: &str,
    session: &mut ClientSession,
) -> AppResult<AssistantConversation> {
    create_thread_for_with_access(db, keys, actor, agent, title, session, None).await
}

pub(crate) async fn create_thread_for_with_access(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &str,
    agent: &AssistantAgent,
    title: &str,
    session: &mut ClientSession,
    snapshot: Option<&std::sync::Arc<super::org_agent_service::RequestAccess>>,
) -> AppResult<AssistantConversation> {
    if let Some(access) = snapshot {
        if !access.permits_agent(actor, agent) {
            return Err(super::org_group_service::missing());
        }
    } else {
        super::org_agent_service::require_use(db, actor, agent).await?;
    }
    let learning_epoch = Box::pin(super::assistant_agent_learning::enrollment_epoch(
        db,
        actor,
        agent,
        snapshot.map(std::sync::Arc::as_ref),
    ))
    .await?;
    Box::pin(create_thread_with_kind(
        db,
        keys,
        actor,
        agent,
        title,
        false,
        session,
        snapshot,
        learning_epoch,
        None,
        None,
    ))
    .await
}

enum PreparedThread<'a> {
    Plan(&'a str),
    Skill(&'a str, GallerySkillLaunch),
    Skillset(
        &'a str,
        crate::models::assistant_conversation::GallerySkillsetLaunch,
    ),
}

/// An app can prepare a card, never a turn or a new default home.
pub(crate) async fn create_plan_thread(
    db: &Database,
    keys: &EncryptionKeys,
    agent: &AssistantAgent,
    id: &str,
    title: &str,
    session: &mut ClientSession,
) -> AppResult<()> {
    Box::pin(create_thread_with_kind(
        db,
        keys,
        &agent.user_id,
        agent,
        title,
        false,
        session,
        None,
        None,
        None,
        Some(PreparedThread::Plan(id)),
    ))
    .await?;
    Ok(())
}

/// Create a private template thread and its single durable opening event.
pub(crate) async fn create_gallery_thread(
    db: &Database,
    keys: &EncryptionKeys,
    agent: &AssistantAgent,
    id: &str,
    title: &str,
    launch: GallerySkillLaunch,
    session: &mut ClientSession,
) -> AppResult<AssistantConversation> {
    Box::pin(create_thread_with_kind(
        db,
        keys,
        &agent.user_id,
        agent,
        title,
        false,
        session,
        None,
        None,
        None,
        Some(PreparedThread::Skill(id, launch)),
    ))
    .await
}

pub(crate) async fn create_gallery_skillset_thread(
    db: &Database,
    keys: &EncryptionKeys,
    agent: &AssistantAgent,
    id: &str,
    title: &str,
    launch: crate::models::assistant_conversation::GallerySkillsetLaunch,
    session: &mut ClientSession,
) -> AppResult<AssistantConversation> {
    Box::pin(create_thread_with_kind(
        db,
        keys,
        &agent.user_id,
        agent,
        title,
        false,
        session,
        None,
        None,
        None,
        Some(PreparedThread::Skillset(id, launch)),
    ))
    .await
}

pub(crate) async fn create_automation_thread(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &str,
    agent: &AssistantAgent,
    title: &str,
    session: &mut ClientSession,
) -> AppResult<AssistantConversation> {
    create_thread_with_kind(
        db, keys, actor, agent, title, true, session, None, None, None, None,
    )
    .await
}

pub(crate) async fn create_collaboration_thread(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &str,
    agent: &AssistantAgent,
    binding: crate::models::assistant_group_collaboration::ExecutionBinding,
    session: &mut ClientSession,
) -> AppResult<AssistantConversation> {
    Box::pin(create_thread_with_kind(
        db,
        keys,
        actor,
        agent,
        "Group execution",
        false,
        session,
        None,
        None,
        Some(binding),
        None,
    ))
    .await
}

/// Create a private voice execution context linked to its visible call thread.
pub(crate) async fn create_voice_task_thread(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &str,
    agent: &AssistantAgent,
    title: &str,
    parent_conversation_id: &str,
    session: &mut ClientSession,
) -> AppResult<AssistantConversation> {
    let access = super::org_agent_service::resolve_agent_access(db, actor, agent).await?;
    // A shared voice task is a private child, never automation authority. The
    // parent marker hides it from ordinary lists; no group admission is changed.
    let mut row = if access.as_ref().is_some_and(|a| a.shared().is_some()) {
        super::shared_agent_transport::require_ready(db).await?;
        create_thread_for_with_access(db, keys, actor, agent, title, session, access.as_ref())
            .await?
    } else {
        create_automation_thread(db, keys, actor, agent, title, session).await?
    };
    db.collection::<AssistantConversation>(CONVERSATIONS)
        .update_one(
            doc! {"_id": &row.id, "user_id": actor},
            doc! {"$set": {"voice_parent_conversation_id": parent_conversation_id}},
        )
        .session(&mut *session)
        .await?;
    row.voice_parent_conversation_id = Some(parent_conversation_id.to_owned());
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
async fn create_thread_with_kind(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &str,
    agent: &AssistantAgent,
    title: &str,
    automation_thread: bool,
    session: &mut ClientSession,
    snapshot: Option<&std::sync::Arc<super::org_agent_service::RequestAccess>>,
    learning_epoch: Option<i64>,
    collaboration: Option<crate::models::assistant_group_collaboration::ExecutionBinding>,
    prepared: Option<PreparedThread<'_>>,
) -> AppResult<AssistantConversation> {
    super::erasure_admission::fence_in_session(db, actor, session).await?;
    let now = Utc::now();
    let plan = matches!(prepared, Some(PreparedThread::Plan(_)));
    let (prepared_id, gallery_skill, gallery_skillset) = match prepared {
        Some(PreparedThread::Plan(id)) => (Some(id), None, None),
        Some(PreparedThread::Skill(id, skill)) => (Some(id), Some(skill), None),
        Some(PreparedThread::Skillset(id, set)) => (Some(id), None, Some(set)),
        None => (None, None, None),
    };
    let launch = gallery_skill.is_some() || gallery_skillset.is_some();
    let mut row = AssistantConversation {
        policy_reason: None,
        policy_notice_turn: None,
        policy_notice_at: None,
        gallery_skill,
        gallery_skillset,
        meta_grant: None,
        title_language: None,
        workspace_notice_language: None,
        automation_v2: false,
        artifact_head: None,
        collaboration: collaboration.clone(),
        model_choice: model_policy::active(db, actor).await?.then(|| {
            model_policy::preference(
                &agent.model,
                agent.model_choice.as_deref(),
                true,
                automation_thread,
            )
            .to_owned()
        }),
        reasoning_effort: agent.reasoning_effort.clone(),
        owner_model_route: None,
        invocation_controlled: false,
        credential_invocation_id: None,
        stopped_window: None,
        thread_secret_fence: None,
        platform_thread: None,
        machine_previews: false,
        platform_cleanup_pending: false,
        platform_cleanup_id: None,
        id: prepared_id.map_or_else(
            || format!("nyxa-{}", Uuid::new_v4().simple()),
            str::to_owned,
        ),
        user_id: actor.to_owned(),
        title: if plan {
            title.to_owned()
        } else {
            super::assistant_title_service::provisional(title)
        },
        title_source: if automation_thread || prepared_id.is_some() {
            crate::models::assistant_conversation::TitleSource::User
        } else {
            crate::models::assistant_conversation::TitleSource::Provisional
        },
        model: agent.model.clone(),
        access_mode: AccessMode::Full,
        nyxagent_session_id: None,
        nyxagent_instruction_binding: None,
        nyxagent_last_response_id: None,
        credential_api_key_id: String::new(),
        message_count: i64::from(plan),
        active_turn: None,
        context_reset_at: None,
        context_reset_reason: None,
        created_at: now,
        updated_at: now,
        role: if agent.is_nyxbot() {
            AgentRole::Orchestrator
        } else {
            AgentRole::Subagent
        },
        agent_id: Some(agent.id.clone()),
        automation_thread,
        guild_run_id: None,
        guild_continuation: None,
        voice_parent_conversation_id: None,
        guest_model_setup: false,
        member_use: Default::default(),
        shared_agent_thread: false,
        agent_owner_id: (actor != agent.user_id).then(|| agent.user_id.clone()),
        learning_epoch,
        report_to: None,
        pending_events: launch
            .then(|| {
                use super::assistant_skill_templates as templates;
                event(templates::EVENT, templates::NOTICE.into(), None).bound_to(None)
            })
            .into_iter()
            .collect(),
        event_streak: 0,
        channel: None,
        group_id: None,
        group_request_id: None,
        group_seen_seq: 0,
        guest_turn: collaboration.as_ref().is_some_and(|b| {
            b.authority.lane == crate::models::assistant_group_collaboration::Lane::Guest
        }),
        reply_channel: None,
        reply_channel_meta_grant: None,
        deliver_also: Vec::new(),
    };
    let collection = db.collection::<AssistantConversation>(CONVERSATIONS);
    collection.insert_one(&row).session(&mut *session).await?;
    if let Some(binding) = &row.collaboration {
        super::collaboration_group_service::runtime::attach_slot(db, binding, &row.id, session)
            .await?;
    }
    let authority = Box::pin(credentials::authority_with_access(
        db, &row, session, snapshot, false,
    ))
    .await?;
    row.shared_agent_thread = authority.is_shared();
    row.member_use = authority.member_use();

    let credential = credentials::load_or_provision_in_session(
        db,
        keys,
        actor,
        &row.id,
        &authority,
        &mut *session,
    )
    .await?;
    row.credential_api_key_id = credential.api_key_id.clone();
    if row.collaboration.is_some() {
        super::collaboration_group_service::runtime::bind_key(db, &row, session).await?;
    }
    collection
        .update_one(
            doc! {"_id": &row.id},
            doc! {"$set": {"credential_api_key_id": &row.credential_api_key_id, "shared_agent_thread": row.shared_agent_thread, "org_use_revision":row.member_use.org_use_revision,"eligibility_revision":row.member_use.eligibility_revision}},
        )
        .session(&mut *session)
        .await?;
    if row.collaboration.is_none()
        && prepared_id.is_none()
        && !automation_thread
        && row.platform_thread.is_none()
        && actor == agent.user_id
    {
        db.collection::<AssistantAgent>(AGENTS)
            .update_one(
                doc! {"_id": &agent.id, "home_conversation_id": bson::Bson::Null},
                doc! {"$set": {"home_conversation_id": &row.id}},
            )
            .session(&mut *session)
            .await?;
    }
    Ok(row)
}

/// The agent's home thread, where NyxID delivers work and events that no
/// particular thread asked for. Recreated if the owner deleted it.
pub async fn home_thread(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    agent: &AssistantAgent,
) -> AppResult<AssistantConversation> {
    ensure_nyxbot(db, &agent.user_id).await?;
    // Permission requests reach this through nested MCP dispatch. The member
    // thread provisioning transaction must not enlarge each caller's future.
    Box::pin(home_thread_for(db, keys, &agent.user_id, agent)).await
}

pub async fn home_thread_for(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    actor: &str,
    agent: &AssistantAgent,
) -> AppResult<AssistantConversation> {
    super::org_agent_service::require_use(db, actor, agent).await?;
    // Resolve existing homes through the same private-thread identity used by
    // the fallback selection. Group and automation threads cannot become home.
    let mut own = thread_filter_for(actor, agent);
    own.insert("channel", bson::Bson::Null);
    own.insert("platform_thread", bson::Bson::Null);
    own.insert("automation_thread", doc! {"$ne": true});
    own.insert("gallery_skill", bson::Bson::Null);
    own.insert("gallery_skillset", bson::Bson::Null);
    let conversations = db.collection::<AssistantConversation>(CONVERSATIONS);
    if let Some(id) = agent.home_conversation_id.as_deref() {
        let mut pinned = own.clone();
        pinned.insert("_id", id);
        if let Some(row) = conversations.find_one(pinned).await? {
            return Ok(row);
        }
    }
    if actor == agent.user_id {
        // Re-read the pointer in the creating transaction. Concurrent first
        // deliveries retry against the winner's committed home.
        return super::transaction_service::run_db_only(
            db,
            &(db, keys, actor, agent, &own),
            |tx, &(db, keys, actor, agent, own)| {
                Box::pin(async move {
                    let agents = db.collection::<AssistantAgent>(AGENTS);
                    let live = agents
                        .find_one(doc! {"_id":&agent.id,"user_id":actor})
                        .session(&mut *tx)
                        .await?
                        .ok_or_else(not_found)?;
                    let conversations = db.collection::<AssistantConversation>(CONVERSATIONS);
                    if let Some(id) = &live.home_conversation_id {
                        let mut pinned = own.clone();
                        pinned.insert("_id", id);
                        if let Some(row) = conversations.find_one(pinned).session(&mut *tx).await? {
                            return Ok(row);
                        }
                    }
                    let existing = conversations
                        .find_one(own.clone())
                        .sort(doc! {"updated_at":-1,"_id":1})
                        .session(&mut *tx)
                        .await?;
                    agents
                        .update_one(
                            doc! {"_id":&live.id,"user_id":actor},
                            doc! {"$set":{
                                "home_conversation_id":existing.as_ref().map(|row|&row.id)
                            }},
                        )
                        .session(&mut *tx)
                        .await?;
                    if let Some(row) = existing {
                        return Ok(row);
                    }
                    create_thread_for(db, keys, actor, &live, &live.name, tx).await
                })
            },
        )
        .await;
    }
    if let Some(row) = conversations
        .find_one(own.clone())
        .sort(doc! {"created_at":1,"_id":1})
        .await?
    {
        return Ok(row);
    }
    // A member's private home has no pointer on the organization-owned agent.
    // The owner-lifecycle write in create_thread_for serializes concurrent
    // creations for this member. Repeat the lookup on each transaction retry.
    super::transaction_service::run_db_only(
        db,
        &(db, keys, actor, agent),
        |tx, &(db, keys, actor, agent)| {
            Box::pin(member_home_in_session(db, keys, actor, agent, tx))
        },
    )
    .await
}

pub(crate) async fn member_home_in_session(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &str,
    agent: &AssistantAgent,
    tx: &mut ClientSession,
) -> AppResult<AssistantConversation> {
    let mut own = thread_filter_for(actor, agent);
    own.extend(doc! {"channel":null,"platform_thread":null,"automation_thread":{"$ne":true},"gallery_skill":null,"gallery_skillset":null});
    let rows = db.collection::<AssistantConversation>(CONVERSATIONS);
    if let Some(id) = &agent.home_conversation_id {
        let mut pinned = own.clone();
        pinned.insert("_id", id);
        if let Some(row) = rows.find_one(pinned).session(&mut *tx).await? {
            return Ok(row);
        }
    }
    if let Some(row) = rows
        .find_one(own)
        .sort(doc! {"created_at":1,"_id":1})
        .session(&mut *tx)
        .await?
    {
        return Ok(row);
    }
    create_thread_for(db, keys, actor, agent, &agent.name, tx).await
}

// ---------------------------------------------------------------------------
// Grants
// ---------------------------------------------------------------------------

/// One authorization inventory for grant editors and all grant writers. Tool
/// publication affects discovery, not whether an HTTP connection can be granted.
pub async fn grant_catalog(
    db: &Database,
    nodes: &NodeWsManager,
    actor: &str,
    scope: mcp_service::ServiceScope<'_>,
    targets: &[String],
) -> AppResult<Vec<mcp_service::McpToolService>> {
    let catalog = mcp_service::load_authorization_catalog(db, nodes, actor, scope, targets).await?;
    Ok(catalog
        .services
        .into_iter()
        .chain(catalog.unpublished_services)
        .filter(|service| {
            !matches!(service.source, mcp_service::McpToolSource::Internal)
                && !is_engine(&service.service_slug)
        })
        .collect())
}

fn is_engine(target: &str) -> bool {
    target.eq_ignore_ascii_case(engine::SERVICE_SLUG) || target.eq_ignore_ascii_case("nyxagent")
}

/// Services resolved from slugs or IDs exactly as MCP enforces them: user
/// services by `UserService` ID, platform services by catalog ID.
#[derive(Clone, Debug, Default)]
pub struct GrantTargets {
    pub service_ids: Vec<String>,
    pub platform_service_ids: Vec<String>,
    pub slugs: Vec<String>,
    /// The service ID each requested name or ID resolved to.
    pub ids_by_request: HashMap<String, String>,
}

impl GrantTargets {
    pub(crate) fn add_model(&mut self, public_id: &str, offering: String) {
        self.ids_by_request
            .insert(public_id.to_owned(), offering.clone());
        if !self.platform_service_ids.contains(&offering) {
            self.platform_service_ids.push(offering);
            self.slugs.push(public_id.to_owned());
        }
    }
}

pub async fn resolve_targets(
    db: &Database,
    node_manager: &NodeWsManager,
    actor: &str,
    owner: &str,
    targets: &[String],
) -> AppResult<GrantTargets> {
    let (resolved, refused) = resolve_each_target(db, node_manager, actor, owner, targets).await?;
    match refused.into_iter().next() {
        Some(refused) => Err(AppError::ValidationError(refused.reason)),
        None => Ok(resolved),
    }
}

/// A requested service that cannot be granted, and why (for the agent).
#[derive(Clone, Debug, Serialize)]
pub struct Refused {
    pub service: String,
    pub reason: String,
}

/// Resolve each target on its own: what resolves is granted, and each
/// refusal says why, so one unusable service does not block the others.
pub async fn resolve_each_target(
    db: &Database,
    node_manager: &NodeWsManager,
    actor: &str,
    owner: &str,
    targets: &[String],
) -> AppResult<(GrantTargets, Vec<Refused>)> {
    if targets.len() > MAX_GRANT_TARGETS {
        return Err(AppError::ValidationError(format!(
            "At most {MAX_GRANT_TARGETS} services can be granted at once"
        )));
    }
    let mut resolved = GrantTargets::default();
    let mut refused = Vec::new();
    if targets.is_empty() {
        return Ok((resolved, refused));
    }
    let trimmed_targets: Vec<String> = targets
        .iter()
        .map(|target| target.trim().to_string())
        .collect();
    // Scope the authorization view to the actual maintaining person before
    // diagnosing any resource. The transactional write still rechecks these ACLs.
    let access = super::org_agent_service::resolve_key_access(db, actor, Some(owner)).await?;
    let scope = match access.as_deref() {
        Some(access) => mcp_service::ServiceScope::Organization { access },
        None => mcp_service::ServiceScope::Preferring(&trimmed_targets),
    };
    let catalog = grant_catalog(db, node_manager, actor, scope, &trimmed_targets).await?;
    for target in &trimmed_targets {
        let target = target.as_str();
        let refuse = |reason: String| Refused {
            service: identifier(target),
            reason,
        };
        // Every agent runs on NyxAgent and thinks with NyxID's model
        // services; the engine itself is not a service an agent calls.
        if is_engine(target) {
            refused.push(refuse(
                "NyxAgent is the assistant engine every agent already runs on; it is not \
                granted as a service"
                    .into(),
            ));
            continue;
        }
        // Logical model grants use public IDs, never private provider routes.
        // Selection does not create these grants implicitly.
        if target.starts_with("nyxid/") {
            super::assistant_platform_model::require_ready(db).await?;
            let model = super::platform_model_service::authorized_model(db, actor, target).await?;
            let id = model
                .billing_service_id
                .ok_or_else(super::assistant_platform_model::unavailable)?;
            resolved.add_model(target, id);
            continue;
        }
        let Some(service) = catalog
            .iter()
            .find(|service| service.service_slug == target || service.service_id == target)
        else {
            refused.push(refuse(
                grant_target_refusal(db, actor, owner, target, access.as_deref()).await?,
            ));
            continue;
        };
        let (list, id) = match &service.source {
            mcp_service::McpToolSource::Internal => {
                refused.push(refuse(
                    "Grant account access with account_read instead of the nyxid service".into(),
                ));
                continue;
            }
            mcp_service::McpToolSource::Platform { .. } => (
                &mut resolved.platform_service_ids,
                service.service_id.clone(),
            ),
            mcp_service::McpToolSource::UserManaged { .. } => {
                (&mut resolved.service_ids, service.service_id.clone())
            }
        };
        resolved
            .ids_by_request
            .insert(target.to_string(), id.clone());
        if !list.contains(&id) {
            list.push(id);
            resolved.slugs.push(service.service_slug.clone());
        }
    }
    Ok((resolved, refused))
}

/// Missing and inaccessible IDs deliberately share a refusal. Diagnose disabled
/// rows only after the same ownership, role-scope and admin-only checks.
async fn grant_target_refusal(
    db: &Database,
    actor: &str,
    owner: &str,
    target: &str,
    org_access: Option<&super::org_agent_service::RequestAccess>,
) -> AppResult<String> {
    use crate::models::user_service::{COLLECTION_NAME, UserService};
    // Keep slug diagnostics within the actor's owner set; a common slug must
    // never scan every user's connections just to explain a failed grant.
    let owners = if org_access.is_some() {
        vec![owner.to_string()]
    } else {
        let mut owners = vec![actor.to_string()];
        owners.extend(
            super::org_service::list_memberships_for_member(db, actor, false)
                .await?
                .into_iter()
                .filter(|membership| membership.role.can_proxy())
                .map(|membership| membership.org_user_id),
        );
        owners
    };
    let rows: Vec<UserService> = super::service_history::collection(db, COLLECTION_NAME)
        .find(doc! {"user_id": {"$in": owners}, "$or": [{"_id": target}, {"slug": target}]})
        .await?
        .try_collect()
        .await?;
    for row in rows {
        if row.deleted_at.is_some() {
            continue;
        }
        let allowed = if let Some(access) = org_access {
            row.user_id == owner && access.allows_service(&row)
        } else {
            let access = super::org_service::resolve_owner_access(db, actor, &row.user_id).await?;
            super::org_agent_service::can_use(&access)
                && access.allows_resource(&row.id)
                && (!row.admin_only || access.can_write())
        };
        if allowed && !row.is_active {
            return Ok(format!(
                "Service disabled: {}. Enable it before granting access",
                identifier(target)
            ));
        }
    }
    Ok(format!(
        "Unknown service or no access: {}",
        identifier(target)
    ))
}

// ---------------------------------------------------------------------------
// Specialists
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct CreateRequest {
    pub machines: Option<Vec<String>>,
    pub logins: Option<Vec<String>>,
    pub name: String,
    pub description: String,
    /// Optional friendly name and persona (tone, personality).
    pub display_name: Option<String>,
    pub persona: Option<String>,
    pub voice_instructions: Option<String>,
    pub targets: GrantTargets,
    pub account_read: bool,
    pub specialty: Option<String>,
    /// `user` or `nyxbot`.
    pub created_by: &'static str,
}
impl std::fmt::Debug for CreateRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateRequest")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The capacity predicate shared by transactional creation and settings counts.
pub fn live_specialists_filter(owner: &str) -> bson::Document {
    doc! {"user_id":owner,"kind":"specialist","destroyed_at":bson::Bson::Null}
}

/// Typed refusal the tools render for the model.
#[derive(Debug)]
pub enum TeamRefusal {
    LimitReached { limit: i32, live: u64 },
    NameTaken,
}

fn validate_profile(name: &str, description: &str) -> AppResult<()> {
    if !valid_name(name) {
        return Err(AppError::ValidationError(
            "Agent names use 1-32 lowercase letters, digits, or hyphens".into(),
        ));
    }
    if description.trim().is_empty() || description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(AppError::ValidationError(format!(
            "A description must contain 1 to {MAX_DESCRIPTION_CHARS} characters"
        )));
    }
    Ok(())
}

/// Create a persistent specialist with its home thread, key and encrypted
/// credential in one transaction. Fencing the owner's NyxBot serializes
/// concurrent creation so the owner's live-agent limit holds.
#[cfg(test)]
pub async fn create_specialist(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    owner: &str,
    request: CreateRequest,
) -> AppResult<Result<(AssistantAgent, AssistantConversation), TeamRefusal>> {
    create_specialist_for(db, keys, owner, owner, request).await
}

pub async fn create_specialist_for(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    actor: &str,
    owner: &str,
    request: CreateRequest,
) -> AppResult<Result<(AssistantAgent, AssistantConversation), TeamRefusal>> {
    create_specialist_inner(db, keys, actor, owner, request, None, None).await
}

pub(crate) async fn spawn_specialist(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    actor: &str,
    owner: &str,
    request: CreateRequest,
    model: Option<&str>,
    operations: &operations::Prepared,
) -> AppResult<Result<(AssistantAgent, AssistantConversation), TeamRefusal>> {
    operations.verify(&request.targets)?;
    create_specialist_inner(
        db,
        keys,
        actor,
        owner,
        request,
        model,
        Some(Setup::Spawn(operations)),
    )
    .await
}

pub(crate) async fn create_approved_specialist(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    job: &crate::models::platform_installation::SetupStepJob,
    request: CreateRequest,
) -> AppResult<Result<(AssistantAgent, AssistantConversation), TeamRefusal>> {
    let authority = &job.authority;
    if authority.step != crate::models::platform_installation::SetupStep::ConnectTelegram {
        return Err(AppError::Forbidden(
            "Review the exact child before specialist creation".into(),
        ));
    }
    if request.account_read
        || !request.targets.service_ids.is_empty()
        || !request.targets.platform_service_ids.is_empty()
        || !request.targets.slugs.is_empty()
        || !request.targets.ids_by_request.is_empty()
        || request.machines.as_ref().is_some_and(|v| !v.is_empty())
        || request.logins.as_ref().is_some_and(|v| !v.is_empty())
    {
        return Err(AppError::Forbidden(
            "Public setup specialists cannot inherit private capabilities".into(),
        ));
    }
    create_specialist_inner(
        db,
        keys,
        &authority.owner_user_id,
        &authority.owner_user_id,
        request,
        None,
        Some(Setup::Installation(job)),
    )
    .await
}

use super::assistant_workspaces::setup::apply::Specialist as WorkspaceSpecialist;

enum Setup<'a> {
    Installation(&'a crate::models::platform_installation::SetupStepJob),
    Workspace(&'a WorkspaceSpecialist),
    Spawn(&'a operations::Prepared),
}

pub(crate) async fn create_workspace_specialist(
    state: &crate::AppState,
    owner: &str,
    request: CreateRequest,
    model: &str,
    approved: &WorkspaceSpecialist,
) -> AppResult<()> {
    Box::pin(create_specialist_inner(
        &state.db,
        &state.encryption_keys,
        owner,
        owner,
        request,
        Some(model),
        Some(Setup::Workspace(approved)),
    ))
    .await?
    .map_err(|_| AppError::Conflict("Specialist unavailable".into()))?;
    Ok(())
}

async fn create_specialist_inner(
    db: &Database,
    keys: &std::sync::Arc<EncryptionKeys>,
    actor: &str,
    owner: &str,
    request: CreateRequest,
    selected_model: Option<&str>,
    setup: Option<Setup<'_>>,
) -> AppResult<Result<(AssistantAgent, AssistantConversation), TeamRefusal>> {
    let (claimed_step, workspace, selections) = match setup {
        Some(Setup::Installation(step)) => (Some(step), None, BTreeMap::new()),
        Some(Setup::Workspace(step)) => (None, Some(step.clone()), BTreeMap::new()),
        Some(Setup::Spawn(review)) => (None, None, review.selections.clone()),
        None => (None, None, BTreeMap::new()),
    };
    let authority = claimed_step.map(|job| &job.authority);
    if actor != owner {
        super::org_agent_service::require_creation_enabled(db, actor).await?;
    }
    let planned = if let Some(a) = authority {
        let db = db.clone();
        let a = a.clone();
        let mut session = db.client().start_session().await?;
        let row = session
            .start_transaction()
            .and_run2(async move |session| {
                let row = transactions::transaction_result(
                    super::platform_provisioning_service::fence_authority(&db, &a, session).await,
                )?;
                // The preflight only checks authority; roll back its fences.
                // The runner also awaits rollback on rejection and retries
                // transient write conflicts before returning an assessment.
                session.abort_transaction().await?;
                Ok(row)
            })
            .await
            .map_err(transactions::map_transaction_error)?;
        Some(row)
    } else {
        None
    };
    let description = request.description.trim().to_owned();
    validate_profile(&request.name, &description)?;
    if request
        .specialty
        .as_deref()
        .is_some_and(|value| !super::assistant_model_policy::valid_specialty(value))
    {
        return Err(AppError::ValidationError(
            "specialty uses up to 32 lowercase letters, digits, hyphens or underscores".into(),
        ));
    }
    // Resolve machine/login grants before creating any agent, thread or key.
    let machine_change = super::machine_service::resolve_grant_change(
        db,
        owner,
        request.machines.clone(),
        request.logins.clone(),
        GrantChange::Add(AgentGrants::default()),
        MachineGrantMode::Add,
    )
    .await?;
    let (machine_node_ids, saved_login_ids) = match machine_change {
        GrantChange::Machine {
            machines, logins, ..
        } => (machines.unwrap_or_default(), logins.unwrap_or_default()),
        _ => (Vec::new(), Vec::new()),
    };
    let nyxbot = if authority.is_some() || workspace.is_some() {
        db.collection::<AssistantAgent>(AGENTS)
            .find_one(doc! {"user_id": actor, "kind": "nyxbot", "destroyed_at": bson::Bson::Null})
            .await?
    } else {
        Some(ensure_nyxbot(db, actor).await?)
    };
    let limit = assistant_settings_service::get(db, owner)
        .await?
        .max_live_subagents;
    let policy_enabled = model_policy::active(db, actor).await?;
    let model = if let Some(row) = &planned {
        row.resources
            .runtime_model_id
            .clone()
            .ok_or_else(|| AppError::Conflict("Approved model is missing".into()))?
    } else {
        nyxbot
            .as_ref()
            .ok_or_else(|| AppError::Conflict("Owner agent is unavailable".into()))?
            .model
            .clone()
    };
    let now = Utc::now();
    let mut agent = AssistantAgent {
        org_maintainer_user_ids: None,
        channel_link_revision: 0,
        coordinator_workspaces: Vec::new(),
        org_user_ids: None,
        org_access_revision: 0,
        org_use_revision: 0,
        org_maintain_revision: 0,
        channel_checking_notice: false,
        skills: Vec::new(),
        skills_revision: 0,
        system_skill_overrides: Default::default(),
        skillsets: Vec::new(),
        skillset_metadata: Default::default(),
        skill_metadata: BTreeMap::new(),
        machine_access: Some(Box::new(crate::models::machine_access::Policy {
            assignments: Box::pin(super::machine_access_service::new_assignments(
                db,
                actor,
                &machine_node_ids,
                1,
            ))
            .await?,
            ..Default::default()
        })),
        machine_node_ids,
        saved_login_ids,
        id: planned
            .as_ref()
            .and_then(|row| row.resources.agent_id.clone())
            .or_else(|| workspace.as_ref().map(|s| s.id.clone()))
            .unwrap_or_else(|| Uuid::new_v4().to_string()),
        user_id: owner.into(),
        kind: AgentKind::Specialist,
        name: request.name.clone(),
        description,
        specialty: request.specialty.clone(),
        grants: AgentGrants {
            service_ids: request.targets.service_ids.clone(),
            platform_service_ids: request.targets.platform_service_ids.clone(),
            account_read: request.account_read,
        },
        guest_access: BTreeMap::new(),
        guest_operation_scopes: Default::default(),
        guest_operation_scope_revisions: Default::default(),
        operation_scopes: Default::default(),
        operation_scope_revisions: Default::default(),
        created_by: request.created_by.into(),
        model_choice: policy_enabled.then(|| {
            if planned.is_some() {
                model.clone()
            } else {
                model_policy::preference(
                    &model,
                    nyxbot.as_ref().and_then(|a| a.model_choice.as_deref()),
                    true,
                    false,
                )
                .to_owned()
            }
        }),
        reasoning_effort: nyxbot
            .as_ref()
            .filter(|a| a.model == model)
            .and_then(|a| a.reasoning_effort.clone()),
        model,
        owner_model_route: None,
        guest_model_notices: Default::default(),
        guest_approval_refusals: Default::default(),
        access_mode_override: None,
        home_conversation_id: None,
        memory: Vec::new(),
        avatar: None,
        display_name: style_value(
            request.display_name.as_deref().unwrap_or_default(),
            MAX_DISPLAY_NAME_CHARS,
            "A display name",
            false,
        )?,
        persona: style_value(
            request.persona.as_deref().unwrap_or_default(),
            MAX_PERSONA_CHARS,
            "A persona",
            true,
        )?,
        voice_instructions: style_value(
            request.voice_instructions.as_deref().unwrap_or_default(),
            MAX_VOICE_INSTRUCTIONS_CHARS,
            "Voice instructions",
            true,
        )?,
        destroyed_at: None,
        created_at: now,
        updated_at: now,
    };
    Box::pin(super::org_agent_service::validate_grants(db, actor, &agent)).await?;
    // Validate against the actual requested grants before writing the agent,
    // its first thread or a credential. The initial task uses that thread.
    if let Some(model) = selected_model {
        let policy = validate_agent_model(db, actor, &agent, model).await?;
        if agent.model != model {
            agent.reasoning_effort = None;
        }
        agent.model = model_policy::legacy_default(model).to_owned();
        agent.model_choice = policy.then(|| model.to_owned());
    }
    let authority = authority.cloned();
    let claimed_step = claimed_step.cloned();
    let actor_owned = actor.to_owned();
    let mut session = db.client().start_session().await?;
    let db_owned = db.clone();
    let keys_owned = keys.clone();
    let nyxbot_id = nyxbot.map(|agent| agent.id);
    let outcome = session
        .start_transaction()
        .and_run2(async move |session| {
            let db = &db_owned;
            let agent = agent.clone();
            let operation: AppResult<_> = async {
                let collection = db.collection::<AssistantAgent>(AGENTS);
                if let Some(a) = &authority {
                    super::platform_provisioning_service::fence_step(db, claimed_step.as_ref().ok_or_else(|| AppError::Conflict("Missing provisioning claim".into()))?, session).await?;
                    let row = super::platform_provisioning_service::fence_authority(db, a, session).await?;
                    if row.resources.agent_id.as_deref() != Some(agent.id.as_str()) { return Err(AppError::Conflict("Approved specialist identity changed".into())); }
                    if let Some(existing) = collection.find_one(doc! {"_id": &agent.id}).session(&mut *session).await? {
                        let marked = db.collection::<bson::Document>(AGENTS).find_one(doc! {"_id": &agent.id, "platform_setup_id": &a.setup_id, "user_id": &a.owner_user_id, "destroyed_at": null}).session(&mut *session).await?;
                        if marked.is_none() { return Err(AppError::Conflict("Specialist identity is already in use".into())); }
                        let home = db.collection::<AssistantConversation>(CONVERSATIONS).find_one(doc! {"_id": existing.home_conversation_id.as_deref().ok_or_else(|| AppError::Conflict("Specialist home is missing".into()))?, "user_id": &a.owner_user_id}).session(&mut *session).await?.ok_or_else(|| AppError::Conflict("Specialist home is missing".into()))?;
                        return Ok(Ok((existing, home)));
                    }
                }
                super::org_agent_service::require_maintain(db, &actor_owned, &agent).await?;
                // Both ordinary and reviewed setup creation serialize capacity
                // on the owner row; public setup creation never provisions a
                // separate privileged NyxBot merely to obtain this lock.
                if db.collection::<bson::Document>(crate::models::user::COLLECTION_NAME).update_one(
                    doc! {"_id": &agent.user_id, "is_active": true}, doc! {"$inc": {"agent_team_fence": 1_i64}})
                    .session(&mut *session).await?.matched_count != 1 { return Err(AppError::Forbidden("Owner is unavailable".into())); }
                if let Some(nyxbot_id) = &nyxbot_id {
                    collection.update_one(doc! {"_id": nyxbot_id, "user_id": &agent.user_id}, doc! {"$inc": {"team_fence": 1_i64}})
                        .session(&mut *session).await?;
                }
                let live = collection
                    .count_documents(live_specialists_filter(&agent.user_id))
                    .session(&mut *session)
                    .await?;
                if live >= limit.max(0) as u64 {
                    return Ok(Err(TeamRefusal::LimitReached { limit, live }));
                }
                if collection
                    .find_one(doc! {"user_id": &agent.user_id, "kind": "specialist",
                    "name": &agent.name, "destroyed_at": bson::Bson::Null})
                    .session(&mut *session)
                    .await?
                    .is_some()
                {
                    return Ok(Err(TeamRefusal::NameTaken));
                }
                let mut agent=agent;
                if let Some(step)=&workspace{
                    Box::pin(step.configure(db,&mut agent,session)).await?;
                }
                for (id, selection) in &selections {
                    Box::pin(super::agent_operation_scope_service::install_reviewed(db, &actor_owned, &mut agent, id, selection, session)).await?;
                }
                collection.insert_one(&agent).session(&mut *session).await?;
                if let Some(a) = &authority {
                    db.collection::<bson::Document>(AGENTS).update_one(doc! {"_id": &agent.id}, doc! {"$set": {"platform_setup_id": &a.setup_id}}).session(&mut *session).await?;
                }
                let home = create_thread_with_kind(
                    db,
                    &keys_owned,
                    &actor_owned,
                    &agent,
                    &agent.name,
                    false,
                    session,
                    None,
                    None,
                    None,
                    None,
                )
                .await?;
                let mut agent = agent;
                if actor_owned == agent.user_id {
                    agent.home_conversation_id = Some(home.id.clone());
                }
                if let Some(step)=&workspace{step.commit(db,session).await?;}
                if let Some(job) = &claimed_step {super::platform_provisioning_service::fence_step(db, job, session).await?;}
                Ok(Ok((agent, home)))
            }
            .await;
            transactions::transaction_result(operation)
        })
        .await
        .map_err(transactions::map_transaction_error)?;
    if let Ok((agent, _)) = &outcome {
        audit(
            db,
            actor,
            "assistant_agent_created",
            serde_json::json!({
                "owner_id": &agent.user_id, "agent_id": &agent.id, "created_by": &agent.created_by,
                "service_ids": &agent.grants.service_ids,
                "platform_service_ids": &agent.grants.platform_service_ids,
                "account_read": agent.grants.account_read,
            }),
        )
        .await;
    }
    Ok(outcome)
}

/// Rename or re-describe an agent. NyxBot keeps its fixed name.
/// Optional personalization for `update_agent`; `Some("")` clears a field.
#[derive(Clone, Copy, Debug, Default)]
pub struct AgentStyle<'a> {
    pub display_name: Option<&'a str>,
    pub persona: Option<&'a str>,
    pub voice_instructions: Option<&'a str>,
    /// `Some(None)` clears the avatar; omitted leaves it unchanged.
    pub avatar: Option<Option<&'a crate::models::assistant_avatar::Avatar>>,
}

/// A bounded, credential-free display name or persona; empty clears it.
fn style_value(value: &str, max: usize, what: &str, multiline: bool) -> AppResult<Option<String>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.chars().count() > max
        || value
            .chars()
            .any(|c| c.is_control() && !(multiline && c == '\n'))
    {
        return Err(AppError::ValidationError(format!(
            "{what} must contain at most {max} characters"
        )));
    }
    if looks_secret(value) {
        return Err(AppError::ValidationError(format!(
            "{what} must not contain credentials"
        )));
    }
    // The persona is quoted in the prompt between triple quotes.
    Ok(Some(value.replace("\"\"\"", "\"")))
}

#[cfg(test)]
pub async fn update_agent(
    db: &Database,
    actor: &str,
    id: &str,
    name: Option<&str>,
    description: Option<&str>,
    style: AgentStyle<'_>,
) -> AppResult<AssistantAgent> {
    let audit_actor = audit_service::AuditActor {
        user_id: actor.into(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    patch_agent(
        db,
        &audit_actor,
        id,
        AgentPatch {
            name,
            reasoning: Default::default(),
            description,
            style,
            policy: AgentPolicy::default(),
            checking_notice: None,
        },
    )
    .await
}

pub struct AgentPatch<'a> {
    pub(crate) reasoning: super::assistant_nyxagent_model_cache::ReasoningPatch,
    pub name: Option<&'a str>,
    pub description: Option<&'a str>,
    pub style: AgentStyle<'a>,
    pub policy: AgentPolicy<'a>,
    pub checking_notice: Option<bool>,
}

pub async fn patch_agent(
    db: &Database,
    audit_actor: &audit_service::AuditActor,
    id: &str,
    patch: AgentPatch<'_>,
) -> AppResult<AssistantAgent> {
    patch_subagent(db, audit_actor, id, None, patch).await
}

pub(crate) async fn patch_subagent(
    db: &Database,
    audit_actor: &audit_service::AuditActor,
    id: &str,
    model_offering: Option<String>,
    patch: AgentPatch<'_>,
) -> AppResult<AssistantAgent> {
    let owner = audit_actor.user_id.as_str();
    let AgentPatch {
        reasoning,
        name,
        description,
        style,
        policy,
        checking_notice,
    } = patch;
    let model_edit = policy.model.is_some() || reasoning.effort.is_some();
    let policy_change = model_edit || policy.access_mode_override.is_some();
    let current = agent(db, owner, id).await?;
    let manager = match super::org_agent_service::require_maintain(db, owner, &current).await {
        Ok(()) => None,
        Err(error @ AppError::Forbidden(_))
            if name.is_none() && !policy_change && checking_notice.is_none() =>
        {
            let Ok(access) = super::shared_agent_service::require(db, owner, &current).await else {
                return Err(error);
            };
            if access.role() != crate::models::assistant_sharing::ShareRole::Manager {
                return Err(error);
            }
            Some(access)
        }
        Err(error) => return Err(error),
    };
    let actor = owner;
    let owner = current.user_id.as_str();
    if current.destroyed_at.is_some() {
        return Err(AppError::Conflict("That agent was destroyed".into()));
    }
    let mut set = doc! {"updated_at": bson::DateTime::now()};
    if let Some(name) = name {
        if current.is_nyxbot() {
            return Err(AppError::ValidationError("NyxBot's name is fixed".into()));
        }
        validate_profile(name, description.unwrap_or(&current.description))?;
        if name != current.name
            && db
                .collection::<AssistantAgent>(AGENTS)
                .find_one(doc! {"user_id": owner, "kind": "specialist", "name": name,
                "destroyed_at": bson::Bson::Null})
                .await?
                .is_some()
        {
            return Err(AppError::Conflict(
                "A live agent already uses that name".into(),
            ));
        }
        set.insert("name", name);
    }
    if let Some(description) = description {
        let description = description.trim();
        if description.chars().count() > MAX_DESCRIPTION_CHARS
            || (!current.is_nyxbot() && description.is_empty())
        {
            return Err(AppError::ValidationError(format!(
                "A description must contain at most {MAX_DESCRIPTION_CHARS} characters"
            )));
        }
        set.insert("description", description);
    }
    let mut unset = doc! {};
    for (field, value, max, what, multiline) in [
        (
            "display_name",
            style.display_name,
            MAX_DISPLAY_NAME_CHARS,
            "A display name",
            false,
        ),
        (
            "persona",
            style.persona,
            MAX_PERSONA_CHARS,
            "A persona",
            true,
        ),
        (
            "voice_instructions",
            style.voice_instructions,
            MAX_VOICE_INSTRUCTIONS_CHARS,
            "Voice instructions",
            true,
        ),
    ] {
        match value.map(|value| style_value(value, max, what, multiline)) {
            Some(Ok(Some(value))) => {
                set.insert(field, value);
            }
            Some(Ok(None)) => {
                unset.insert(field, "");
            }
            Some(Err(error)) => return Err(error),
            None => {}
        }
    }
    // Only a personal specialist tool call has a server-resolved offering.
    // Validate the model against the same grants that reach the thread keys.
    let mut grant_session = None;
    let mut model_policy_enabled = false;
    if let Some(model) = policy.model {
        let enabled = if let Some(offering) = model_offering {
            if actor != owner || current.is_nyxbot() {
                return Err(AppError::AssistantModelUnavailable);
            }
            let change = GrantChange::Add(AgentGrants {
                platform_service_ids: vec![offering],
                ..Default::default()
            });
            let mut session = db.client().start_session().await?;
            session.start_transaction().await?;
            let granted = Box::pin(apply_grants_in_session(
                db,
                actor,
                id,
                &change,
                &mut session,
            ))
            .await?;
            let enabled = validate_agent_model(db, actor, &granted, model).await?;
            grant_session = Some(session);
            enabled
        } else {
            validate_agent_model(db, actor, &current, model).await?
        };
        model_policy_enabled = enabled;
        if enabled {
            set.insert("model_choice", model);
        } else {
            unset.insert("model_choice", "");
        }
        set.insert(
            "model",
            super::assistant_model_policy::legacy_default(model),
        );
    }
    let mut filter = doc! {"_id":id,"user_id":owner,"destroyed_at":null};
    if model_edit {
        if policy.model.is_none() {
            model_policy_enabled = model_policy::active(db, actor).await?;
        }
        let previous = model_policy::preference(
            &current.model,
            current.model_choice.as_deref(),
            model_policy_enabled,
            false,
        );
        let model = policy.model.unwrap_or(previous);
        if policy.model.is_none() && matches!(reasoning.effort, Some(Some(_))) {
            validate_agent_model(db, actor, &current, model).await?;
        }
        let effort = reasoning.selection(
            model,
            model != previous,
            current.reasoning_effort.as_deref(),
        )?;
        set.insert("reasoning_effort", effort);
        filter.extend(
            doc! {"model":&current.model, "model_choice":current.model_choice.as_deref(),
            "reasoning_effort":current.reasoning_effort.as_deref()},
        );
    }
    match policy.access_mode_override {
        Some(Some(mode)) => {
            set.insert(
                "access_mode_override",
                bson::to_bson(&mode)
                    .map_err(|_| AppError::Internal("Access mode serialization failed".into()))?,
            );
        }
        Some(None) => {
            unset.insert("access_mode_override", "");
        }
        None => {}
    }
    if let Some(enabled) = checking_notice {
        set.insert("channel_checking_notice", enabled);
    }
    if let Some(avatar) = style.avatar {
        super::assistant_avatar_service::require_enabled(db, actor).await?;
        match avatar {
            Some(avatar) => {
                super::assistant_avatar_service::validate_for_kind(avatar, current.is_nyxbot())?;
                set.insert(
                    "avatar",
                    bson::to_bson(avatar).map_err(|error| {
                        AppError::Internal(format!("Avatar serialization failed: {error}"))
                    })?,
                );
            }
            None => {
                unset.insert("avatar", "");
            }
        }
    }
    // Metadata only: avatar-only edits are distinguishable from other
    // profile edits, never the chosen ids.
    let change_kind = if style.avatar.is_some()
        && !policy_change
        && checking_notice.is_none()
        && name.is_none()
        && description.is_none()
        && style.display_name.is_none()
        && style.persona.is_none()
        && style.voice_instructions.is_none()
    {
        "avatar"
    } else {
        "profile"
    };
    let mut update = doc! {"$set": set};
    if !unset.is_empty() {
        update.insert("$unset", unset);
    }
    let shared_manager = manager.is_some();
    let updated = if let Some(mut session) = grant_session {
        filter.insert("kind", "specialist");
        let updated = db
            .collection::<AssistantAgent>(AGENTS)
            .find_one_and_update(filter, update)
            .return_document(ReturnDocument::After)
            .session(&mut session)
            .await?
            .ok_or_else(not_found)?;
        session.commit_transaction().await?;
        audit_grants(
            db,
            owner,
            actor,
            audit_actor.api_key_id.as_deref(),
            &updated,
        )
        .await;
        updated
    } else if let Some(manager) = manager {
        let mut session = db.client().start_session().await?;
        session.start_transaction().await?;
        super::shared_agent_service::fence(db, &manager, &mut session).await?;
        let updated = db
            .collection::<AssistantAgent>(AGENTS)
            .find_one_and_update(
                doc! {"_id": id, "user_id": owner, "destroyed_at": null,
                "updated_at": bson::DateTime::from_chrono(current.updated_at)},
                update,
            )
            .return_document(ReturnDocument::After)
            .session(&mut session)
            .await?
            .ok_or_else(not_found)?;
        session.commit_transaction().await?;
        super::shared_agent_service::audit(db, actor, &updated, change_kind).await;
        updated
    } else {
        super::org_agent_service::update_maintained(db, actor, &current, filter, update)
            .await?
            .ok_or_else(not_found)?
    };
    if !shared_manager {
        // A cosmetic avatar change is not an owner setup action: it must not
        // clear a failed guest-model-setup backoff.
        if change_kind != "avatar" {
            super::assistant_guest_model_setup::backoff::reset(db, actor, id, None).await?;
        }
        super::org_agent_service::audit_change(db, actor, &updated, change_kind).await;
        if checking_notice.is_some() {
            super::org_agent_service::audit_change(db, actor, &updated, "channel_checking_notice")
                .await;
        }
        if policy_change {
            audit_agent_policy(db, audit_actor, &current, &updated, model_policy_enabled).await?;
        }
    }
    Ok(updated)
}

pub(crate) async fn validate_agent_model(
    db: &Database,
    actor: &str,
    agent: &AssistantAgent,
    model: &str,
) -> AppResult<bool> {
    if !super::assistant_nyxagent::valid_model(model) && !model_policy::automatic(model) {
        return Err(AppError::AssistantModelUnavailable);
    }
    super::assistant_platform_model::validate_selection(db, actor, agent, model, false).await?;
    model_policy::check_pick(db, actor, &agent.user_id, model).await
}

/// An agent's model for new threads and its access-mode override. `None`
/// leaves a field unchanged; `Some(None)` clears the override so the agent
/// follows the owner's workspace mode again.
#[derive(Clone, Copy, Debug, Default)]
pub struct AgentPolicy<'a> {
    pub model: Option<&'a str>,
    pub access_mode_override: Option<Option<crate::models::assistant_settings::AccessMode>>,
}

#[cfg(test)]
pub async fn set_agent_policy(
    db: &Database,
    actor: &audit_service::AuditActor,
    id: &str,
    policy: AgentPolicy<'_>,
) -> AppResult<AssistantAgent> {
    patch_agent(
        db,
        actor,
        id,
        AgentPatch {
            name: None,
            reasoning: Default::default(),
            description: None,
            style: AgentStyle::default(),
            policy,
            checking_notice: None,
        },
    )
    .await
}

async fn audit_agent_policy(
    db: &Database,
    actor: &audit_service::AuditActor,
    current: &AssistantAgent,
    updated: &AssistantAgent,
    model_policy_enabled: bool,
) -> AppResult<()> {
    let before = model_policy::preference(
        &current.model,
        current.model_choice.as_deref(),
        model_policy_enabled,
        false,
    );
    let after = model_policy::preference(
        &updated.model,
        updated.model_choice.as_deref(),
        model_policy_enabled,
        false,
    );
    if current.reasoning_effort != updated.reasoning_effort {
        let _ = audit_service::log_actor_event(
            db.clone(),
            actor,
            "assistant_reasoning_changed",
            Some(
                serde_json::json!({"scope":"agent","agent_id":updated.id,"owner_id":updated.user_id,
                "old":current.reasoning_effort,"new":updated.reasoning_effort}),
            ),
        )
        .await;
    }
    if before != after {
        let _ = audit_service::log_actor_event(
            db.clone(),
            actor,
            "assistant_model_changed",
            Some(serde_json::json!({"scope": "agent", "agent_id": updated.id,
                "owner_id": updated.user_id, "old": before, "new": after})),
        )
        .await;
    }
    super::assistant_settings_service::audit_access_mode(
        db,
        actor,
        Some(&updated.id),
        current.access_mode_override,
        updated.access_mode_override,
    )
    .await;
    super::org_agent_service::audit_change(db, &actor.user_id, updated, "policy").await;
    if current.access_mode_override != updated.access_mode_override {
        super::assistant_acknowledgement_service::retire_full_access_confirmations(
            db,
            None,
            Some(&updated.id),
        )
        .await?;
    }
    Ok(())
}

/// A change to a specialist's grants. Merged inside the transaction against
/// the grants it reads, so concurrent changes never undo each other. Guest
/// access levels given with a change are laid over the current ones; every
/// change keeps levels only for granted services, and none for the default.
#[derive(Clone, Debug)]
pub enum GrantChange {
    /// Atomic guest levels plus guest-only catalog selections. The latter
    /// live beside grants and are ignored by old model readers.
    GuestOperations {
        base: Box<GrantChange>,
        selections: BTreeMap<String, crate::models::agent_operation_scope::OperationSelection>,
    },
    Machine {
        base: Box<GrantChange>,
        machines: Option<Vec<String>>,
        logins: Option<Vec<String>>,
        mode: MachineGrantMode,
    },
    /// The owner's full replacement of services and account access, with
    /// the guest access levels it names (others are kept).
    Replace {
        grants: AgentGrants,
        guests: BTreeMap<String, GuestAccess>,
    },
    /// Add these targets, and account access when `account_read` is set.
    Add(AgentGrants),
    /// Remove these targets, and account access when `account_read` is set.
    Remove(AgentGrants),
    /// Set what guests may do with these granted services.
    Guests(BTreeMap<String, GuestAccess>),
}

#[derive(Clone, Copy, Debug)]
pub enum MachineGrantMode {
    Add,
    Remove,
    Replace,
}

impl GrantChange {
    fn changes_guest_policy(&self, current: &AssistantAgent) -> bool {
        match self {
            Self::GuestOperations { base, selections } => {
                !selections.is_empty() || base.changes_guest_policy(current)
            }
            Self::Machine { base, .. } => base.changes_guest_policy(current),
            Self::Replace { guests, .. } | Self::Guests(guests) => {
                guests.iter().any(|(id, level)| {
                    current.guest_access.get(id).copied().unwrap_or_default() != *level
                })
            }
            Self::Add(_) | Self::Remove(_) => false,
        }
    }

    /// The grants and guest access levels after this change.
    pub fn apply(
        &self,
        current: &AgentGrants,
        current_guests: &BTreeMap<String, GuestAccess>,
    ) -> (AgentGrants, BTreeMap<String, GuestAccess>) {
        if let Self::Machine { base, .. } | Self::GuestOperations { base, .. } = self {
            return base.apply(current, current_guests);
        }
        let mut grants = current.clone();
        let mut guests = current_guests.clone();
        match self {
            Self::Replace {
                grants: replacement,
                guests: levels,
            } => {
                grants = replacement.clone();
                guests.extend(levels.clone());
            }
            Self::Add(add) => {
                for (list, ids) in [
                    (&mut grants.service_ids, &add.service_ids),
                    (&mut grants.platform_service_ids, &add.platform_service_ids),
                ] {
                    for id in ids {
                        if !list.contains(id) {
                            list.push(id.clone());
                        }
                    }
                }
                grants.account_read |= add.account_read;
            }
            Self::Remove(remove) => {
                grants
                    .service_ids
                    .retain(|id| !remove.service_ids.contains(id));
                grants
                    .platform_service_ids
                    .retain(|id| !remove.platform_service_ids.contains(id));
                grants.account_read &= !remove.account_read;
            }
            Self::Guests(levels) => guests.extend(levels.clone()),
            Self::Machine { .. } | Self::GuestOperations { .. } => unreachable!("handled above"),
        }
        // A service granted anew starts at the default level, whatever an
        // earlier grant of it left behind (a writer that predates levels
        // may have revoked it without dropping its level).
        let before: HashSet<&String> = current
            .service_ids
            .iter()
            .chain(&current.platform_service_ids)
            .collect();
        let named: HashSet<&String> = match self {
            Self::Replace { guests: levels, .. } | Self::Guests(levels) => levels.keys().collect(),
            Self::Add(_) | Self::Remove(_) => HashSet::new(),
            Self::Machine { .. } | Self::GuestOperations { .. } => unreachable!("handled above"),
        };
        guests.retain(|id, _| before.contains(id) || named.contains(id));
        let granted: HashSet<&String> = grants
            .service_ids
            .iter()
            .chain(&grants.platform_service_ids)
            .collect();
        guests.retain(|id, level| granted.contains(id) && *level != GuestAccess::Use);
        (grants, guests)
    }
}

/// Every key a set of threads may hold: the credential row's key, which is
/// authoritative after rotation or an in-turn replacement, and the key the
/// thread recorded at its last turn start.
pub(crate) async fn thread_key_ids(
    db: &Database,
    owner: &str,
    rows: &[AssistantConversation],
    session: &mut ClientSession,
) -> AppResult<Vec<String>> {
    let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
    let mut cursor = db
        .collection::<bson::Document>(crate::models::assistant_agent_credential::COLLECTION_NAME)
        .find(doc! {"user_id": owner, "conversation_id": {"$in": &ids}})
        .projection(doc! {"api_key_id": 1})
        .session(&mut *session)
        .await?;
    let credentials: Vec<bson::Document> = cursor.stream(&mut *session).try_collect().await?;
    let mut keys: Vec<String> = credentials
        .iter()
        .filter_map(|row| row.get_str("api_key_id").ok().map(str::to_owned))
        .collect();
    for row in rows {
        if !row.credential_api_key_id.is_empty() && !keys.contains(&row.credential_api_key_id) {
            keys.push(row.credential_api_key_id.clone());
        }
    }
    Ok(keys)
}

/// Synchronize all private member threads, retaining each key's person owner.
pub(crate) async fn sync_thread_authority(
    db: &Database,
    agent: &AssistantAgent,
    rows: &[AssistantConversation],
    session: &mut ClientSession,
) -> AppResult<()> {
    let policy = super::shared_agent_service::policy(db, agent).await?;
    for row in rows {
        let authority = if super::guild::execution_thread(row)
            && super::guild::organization::owned_thread(db, row, session).await?
        {
            KeyAuthority::workspace(agent)
        } else if row.guest_model_setup {
            KeyAuthority::ModelSetup(agent.user_id.clone())
        } else if let Some(origin) = super::org_channel_service::origin(row)
            && origin.org_execution.as_ref().is_some_and(|e| e.guest)
        {
            // Grant maintenance must not expand a guest key to the specialist's
            // full service/node authority. A retired binding yields no grants.
            let execution = origin.org_execution.as_ref().expect("guest execution");
            let channel = db
                .collection::<crate::models::nyxbot_channel::NyxbotChannel>("nyxbot_channels")
                .find_one(doc! {"_id":&origin.nyxbot_channel_id,"status":"active",
                "org_specialist.revision":&execution.revision,
                "org_specialist.guests.revision":&execution.guest_revision,
                "org_specialist.guests.enabled":true})
                .session(&mut *session)
                .await?;
            let policy = channel
                .as_ref()
                .and_then(|c| c.org_specialist.as_ref())
                .map(|b| &b.guests);
            let ready = super::org_channel_service::guest_grants_ready(db).await?;
            let grants = AgentGrants {
                service_ids: agent
                    .grants
                    .service_ids
                    .iter()
                    .filter(|id| {
                        policy.is_some_and(|p| {
                            super::org_channel_service::guest_service_selected(agent, p, ready, id)
                        })
                    })
                    .cloned()
                    .collect(),
                ..Default::default()
            };
            KeyAuthority::OrgChannelGuest(
                grants,
                agent.operation_scopes.clone(),
                agent.user_id.clone(),
            )
        } else if row.shared_agent_thread {
            let grants = crate::models::assistant_agent::AgentGrants {
                service_ids: agent
                    .grants
                    .service_ids
                    .iter()
                    .filter(|id| policy.shared_access.contains_key(*id))
                    .cloned()
                    .collect(),
                platform_service_ids: Vec::new(),
                account_read: false,
            };
            KeyAuthority::Shared(
                grants,
                agent.operation_scopes.clone(),
                agent.user_id.clone(),
            )
        } else {
            KeyAuthority::for_agent(agent)
        };
        for key in thread_key_ids(db, &row.user_id, std::slice::from_ref(row), session).await? {
            match credentials::apply_authority(db, &row.user_id, &key, &authority, session).await {
                Ok(()) | Err(AppError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

/// Apply a grant change to a live specialist inside the caller's transaction.
/// The agent row and every thread key converge together; requests for
/// targets the change removes expire.
pub async fn apply_grants_in_session(
    db: &Database,
    owner: &str,
    agent_id: &str,
    change: &GrantChange,
    session: &mut ClientSession,
) -> AppResult<AssistantAgent> {
    apply_grants(db, owner, agent_id, change, None, None, session).await
}

pub(crate) fn restore_changes_guest_policy(
    grant: &crate::models::ownership_transfer::ReconnectGrant,
) -> bool {
    grant.guest_level != GuestAccess::default()
        || grant
            .guest_operations
            .as_ref()
            .is_some_and(|scope| !scope.operations.is_empty())
}

pub(crate) async fn restore_grant_in_session(
    db: &Database,
    actor: &str,
    service: &str,
    grant: &crate::models::ownership_transfer::ReconnectGrant,
    session: &mut ClientSession,
) -> AppResult<AssistantAgent> {
    let change = GrantChange::Add(AgentGrants {
        service_ids: vec![service.into()],
        ..Default::default()
    });
    apply_grants(
        db,
        actor,
        &grant.specialist,
        &change,
        Some((service, grant)),
        None,
        session,
    )
    .await
}

async fn apply_grants(
    db: &Database,
    owner: &str,
    agent_id: &str,
    change: &GrantChange,
    restore: Option<(&str, &crate::models::ownership_transfer::ReconnectGrant)>,
    operations: Option<&operations::Prepared>,
    session: &mut ClientSession,
) -> AppResult<AssistantAgent> {
    let current = maintained_agent(db, owner, agent_id).await?;
    let collection = db.collection::<AssistantAgent>(AGENTS);
    let filter = doc! {"_id": agent_id, "user_id": &current.user_id, "kind": "specialist",
    "destroyed_at": bson::Bson::Null};
    let mut agent = collection
        .find_one(filter)
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    super::org_agent_service::fence_maintenance(db, session, owner, &agent).await?;
    if restore.is_some_and(|(_, grant)| restore_changes_guest_policy(grant))
        || change.changes_guest_policy(&agent)
    {
        super::org_agent_service::authorize_guest_change(db, owner, &agent, session).await?;
    }
    let previous_machines = agent.machine_node_ids.clone();
    let previous_logins = agent.saved_login_ids.clone();
    if let GrantChange::Machine {
        machines,
        logins,
        mode,
        ..
    } = change
    {
        for (current, requested) in [
            (&mut agent.machine_node_ids, machines),
            (&mut agent.saved_login_ids, logins),
        ] {
            if let Some(ids) = requested {
                match mode {
                    MachineGrantMode::Replace => *current = ids.clone(),
                    MachineGrantMode::Remove => current.retain(|id| !ids.contains(id)),
                    MachineGrantMode::Add => {
                        for id in ids {
                            if !current.contains(id) {
                                current.push(id.clone());
                            }
                        }
                    }
                }
                if current.len() > 64 {
                    return Err(AppError::ValidationError(
                        "At most 64 machine or login grants are allowed".into(),
                    ));
                }
            }
        }
    }
    if matches!(change, GrantChange::Machine { .. }) {
        let logins_changed = previous_logins != agent.saved_login_ids;
        Box::pin(super::machine_access_service::membership_changed(
            db,
            owner,
            &mut agent,
            &previous_machines,
            logins_changed,
            session,
        ))
        .await?;
    }
    let (grants, guest_access) = change.apply(&agent.grants, &agent.guest_access);
    let removed: Vec<String> = agent
        .grants
        .service_ids
        .iter()
        .chain(&agent.grants.platform_service_ids)
        .filter(|id| !grants.service_ids.contains(id) && !grants.platform_service_ids.contains(id))
        .cloned()
        .collect();
    let lost_account = agent.grants.account_read && !grants.account_read;
    agent.grants = grants;
    agent.guest_access = guest_access;
    if let Some((id, grant)) = restore {
        agent.guest_access.insert(id.into(), grant.guest_level);
        for (scopes, revisions, source) in [
            (
                &mut agent.operation_scopes,
                &mut agent.operation_scope_revisions,
                &grant.operations,
            ),
            (
                &mut agent.guest_operation_scopes,
                &mut agent.guest_operation_scope_revisions,
                &grant.guest_operations,
            ),
        ] {
            // Preserve revision tombstones even when a policy was removed manually.
            let next = revisions
                .get(id)
                .copied()
                .unwrap_or_default()
                .checked_add(1)
                .ok_or_else(|| AppError::Conflict("Scope revision exhausted".into()))?;
            revisions.insert(id.into(), next);
            scopes.remove(id);
            if let Some(scope) = source {
                let mut policy = scope.clone();
                policy.revision = next;
                scopes.insert(id.into(), policy);
            }
        }
    }
    if let Some(review) = operations {
        for (id, selection) in &review.selections {
            Box::pin(super::agent_operation_scope_service::install_reviewed(
                db, owner, &mut agent, id, selection, session,
            ))
            .await?;
        }
    }
    if let GrantChange::GuestOperations { selections, .. } = change {
        for (service, selection) in selections {
            Box::pin(super::agent_operation_scope_service::apply_guest_selection(
                db, owner, &mut agent, service, selection, session,
            ))
            .await?;
        }
    }
    Box::pin(super::org_agent_service::validate_grants(db, owner, &agent)).await?;
    let machines = matches!(change, GrantChange::Machine { .. })
        .then_some((previous_machines.as_slice(), previous_logins.as_slice()));
    save_grants(
        db,
        agent,
        removed,
        restore.is_some() || operations.is_some_and(|review| !review.selections.is_empty()),
        machines,
        lost_account,
        session,
    )
    .await
}

/// Only permanent deletion retires ordinary scopes. A manual revoke keeps
/// them for a possible regrant of the same connection.
pub(super) async fn remove_deleted_connections(
    db: &Database,
    session: &mut ClientSession,
    ids: &[String],
    specialist: Option<&str>,
) -> AppResult<()> {
    // A disabled connection can be re-enabled. Only a missing row or a
    // deletion marker permits discarding the restrictions on this UUID.
    let mut retained = db
        .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME)
        .find(doc! {"_id":{"$in":ids},"deleted_at":null})
        .projection(doc! {"_id":1})
        .session(&mut *session)
        .await?;
    let mut deleted = ids.to_vec();
    while let Some(row) = retained.next(&mut *session).await.transpose()? {
        deleted.retain(|id| row.get_str("_id").ok() != Some(id.as_str()));
    }
    if deleted.is_empty() {
        return Ok(());
    }
    let mut filter =
        doc! {"kind":"specialist","destroyed_at":null,"grants.service_ids":{"$in":&deleted}};
    if let Some(id) = specialist {
        filter.insert("_id", id);
    }
    let mut cursor = db
        .collection::<AssistantAgent>(AGENTS)
        .find(filter)
        .session(&mut *session)
        .await?;
    while let Some(mut agent) = cursor.next(&mut *session).await.transpose()? {
        let removed: Vec<_> = agent
            .grants
            .service_ids
            .iter()
            .filter(|id| deleted.contains(id))
            .cloned()
            .collect();
        agent.grants.service_ids.retain(|id| !deleted.contains(id));
        for id in &removed {
            agent.guest_access.remove(id);
            let scope = agent.operation_scopes.remove(id);
            let revisions = &mut agent.operation_scope_revisions;
            if let Some(previous) = revisions
                .get(id)
                .copied()
                .or_else(|| scope.map(|s| s.revision))
            {
                revisions.insert(
                    id.clone(),
                    previous
                        .checked_add(1)
                        .ok_or_else(|| AppError::Conflict("Scope revision exhausted".into()))?,
                );
            }
        }
        Box::pin(save_grants(db, agent, removed, true, None, false, session)).await?;
    }
    Ok(())
}

async fn save_grants(
    db: &Database,
    mut agent: AssistantAgent,
    removed: Vec<String>,
    scopes_changed: bool,
    machines: Option<(&[String], &[String])>,
    lost_account: bool,
    session: &mut ClientSession,
) -> AppResult<AssistantAgent> {
    super::shared_agent_service::remove_grants_in_session(db, &agent.id, &removed, session).await?;
    for id in &removed {
        agent.guest_approval_refusals.remove(id);
        if let Some(scope) = agent.guest_operation_scopes.remove(id) {
            agent
                .guest_operation_scope_revisions
                .entry(id.clone())
                .or_insert(scope.revision);
        }
        // Retain the revision tombstone to reject stale requests after regrant.
        if let Some(revision) = agent.guest_operation_scope_revisions.get_mut(id) {
            *revision = revision
                .checked_add(1)
                .ok_or_else(|| AppError::Conflict("Guest scope revision exhausted".into()))?;
        }
    }
    let encode = |value: bson::ser::Result<bson::Bson>| {
        value.map_err(|_| AppError::Internal("Grant encoding failed".into()))
    };
    let mut set = doc! {"grants": encode(bson::to_bson(&agent.grants))?,
    "guest_access": encode(bson::to_bson(&agent.guest_access))?, "updated_at": bson::DateTime::now()};
    if scopes_changed {
        set.insert(
            "operation_scopes",
            encode(bson::to_bson(&agent.operation_scopes))?,
        );
        set.insert(
            "operation_scope_revisions",
            encode(bson::to_bson(&agent.operation_scope_revisions))?,
        );
    }
    if !removed.is_empty() {
        set.insert(
            "guest_approval_refusals",
            encode(bson::to_bson(&agent.guest_approval_refusals))?,
        );
    }
    set.insert(
        "guest_operation_scopes",
        encode(bson::to_bson(&agent.guest_operation_scopes))?,
    );
    set.insert(
        "guest_operation_scope_revisions",
        encode(bson::to_bson(&agent.guest_operation_scope_revisions))?,
    );
    if machines.is_some() {
        set.insert(
            "machine_access",
            encode(bson::to_bson(&agent.machine_access))?,
        );
        set.insert(
            "machine_node_ids",
            bson::to_bson(&agent.machine_node_ids)
                .map_err(|_| AppError::Internal("Machine grant encoding failed".into()))?,
        );
        set.insert(
            "saved_login_ids",
            bson::to_bson(&agent.saved_login_ids)
                .map_err(|_| AppError::Internal("Login grant encoding failed".into()))?,
        );
    }
    let mut filter = live_specialists_filter(&agent.user_id);
    filter.insert("_id", &agent.id);
    db.collection::<AssistantAgent>(AGENTS)
        .update_one(filter, doc! {"$set": set})
        .session(&mut *session)
        .await?;
    let mut cursor = db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find(doc! {"agent_id": &agent.id})
        .session(&mut *session)
        .await?;
    let rows: Vec<AssistantConversation> = cursor.stream(&mut *session).try_collect().await?;
    sync_thread_authority(db, &agent, &rows, session).await?;
    let (previous_machines, previous_logins) =
        machines.unwrap_or((&agent.machine_node_ids, &agent.saved_login_ids));
    if previous_machines != agent.machine_node_ids || previous_logins != agent.saved_login_ids {
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        db.collection::<bson::Document>(ACKS).update_many(doc! {"conversation_id":{"$in":ids},"status":{"$in":["pending","allowed"]},"tool_name":{"$regex":"^(nyx__machine_|nyxid__machine_)"}},doc! {"$set":{"status":"expired"}}).session(&mut *session).await?;
    }
    let mut expire = Vec::new();
    if !removed.is_empty() {
        expire.push(doc! {"kind": "service", "service_id": {"$in": &removed}});
    }
    for (kind, before, after) in [
        ("machine", previous_machines, &agent.machine_node_ids),
        ("saved_login", previous_logins, &agent.saved_login_ids),
    ] {
        let removed: Vec<_> = before.iter().filter(|id| !after.contains(id)).collect();
        if !removed.is_empty() {
            expire.push(doc! {"kind":kind,"service_id":{"$in":removed}});
        }
    }
    if lost_account {
        expire.push(doc! {"kind": "account"});
    }
    if !expire.is_empty() {
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        db.collection::<bson::Document>(ACKS)
            .update_many(
                doc! {"conversation_id": {"$in": ids},
                "status": "pending", "$or": expire},
                doc! {"$set": {"status": "expired"}},
            )
            .session(&mut *session)
            .await?;
    }
    Ok(agent)
}

/// Change a live specialist's grants in one transaction.
pub async fn set_grants(
    db: &Database,
    owner: &str,
    agent_id: &str,
    change: GrantChange,
) -> AppResult<AssistantAgent> {
    set_grants_as(db, owner, owner, None, agent_id, change, None).await
}

pub(crate) async fn set_grants_as(
    db: &Database,
    owner: &str,
    approver_user_id: &str,
    approver_api_key_id: Option<&str>,
    agent_id: &str,
    change: GrantChange,
    operations: Option<operations::Prepared>,
) -> AppResult<AssistantAgent> {
    let mut session = db.client().start_session().await?;
    let db_owned = db.clone();
    let owner_owned = owner.to_owned();
    let agent_id = agent_id.to_owned();
    let agent = session
        .start_transaction()
        .and_run2(async move |session| {
            let operation = Box::pin(apply_grants(
                &db_owned,
                &owner_owned,
                &agent_id,
                &change,
                None,
                operations.as_ref(),
                session,
            ))
            .await;
            transactions::transaction_result(operation)
        })
        .await
        .map_err(transactions::map_transaction_error)?;
    audit_grants(db, owner, approver_user_id, approver_api_key_id, &agent).await;
    Ok(agent)
}

async fn audit_grants(
    db: &Database,
    owner: &str,
    approver_user_id: &str,
    approver_api_key_id: Option<&str>,
    agent: &AssistantAgent,
) {
    audit(
        db,
        owner,
        "assistant_agent_grants_changed",
        serde_json::json!({
            "agent_id": &agent.id, "owner_id": &agent.user_id,
            "approver_user_id": approver_user_id,
            "approver_api_key_id": approver_api_key_id,
            // Only NyxBot's thread key (grant, revoke, model and guest-access tools)
            // passes a key; the owner's own edits pass none.
            "approver_kind": if approver_api_key_id.is_some() {"nyxbot"} else {"owner"},
            "service_ids": &agent.grants.service_ids,
            "platform_service_ids": &agent.grants.platform_service_ids,
            "account_read": agent.grants.account_read,
            "guest_access": &agent.guest_access,
            "guest_scoped_service_ids": agent.guest_operation_scopes.keys().collect::<Vec<_>>(),
            "guest_operation_count": agent.guest_operation_scopes.values().map(|scope| scope.operations.len()).sum::<usize>(),
            "machines": &agent.machine_node_ids,
            "logins": &agent.saved_login_ids,
        }),
    )
    .await;
}

/// Destroy a specialist: request Stop on live turns, revoke every thread key
/// and ciphertext, expire its cards and drop its queues. Its threads stay,
/// read-only. The caller disconnects channels linked to it.
pub(crate) async fn retire_specialist_in_session(
    db: &Database,
    session: &mut mongodb::ClientSession,
    current: &AssistantAgent,
) -> AppResult<(
    AssistantAgent,
    Vec<crate::models::api_key_credential::ApiKeyCredential>,
)> {
    let agent_id = &current.id;
    let now = Utc::now();
    let mut agent = db
        .collection::<AssistantAgent>(AGENTS)
        .find_one_and_update(
            doc! {"_id": agent_id, "user_id": &current.user_id, "kind": "specialist",
            "destroyed_at": bson::Bson::Null},
            doc! {"$set": {"destroyed_at": bson::DateTime::from_chrono(now),
            "updated_at": bson::DateTime::from_chrono(now)}},
        )
        .return_document(ReturnDocument::After)
        .session(&mut *session)
        .await?
        .ok_or_else(not_found)?;
    db.collection::<bson::Document>(crate::models::channel_adapter::BINDINGS)
        .update_many(
            doc! {"agent_id":&agent.id,"enabled":true},
            doc! {"$set":{"enabled":false},"$inc":{"revision":1}},
        )
        .session(&mut *session)
        .await?;
    super::guild::registration::revoke_in_session(db, session, &agent.user_id, Some(&agent.id))
        .await?;
    super::assistant_agent_learning::destroyed_in_session(db, &agent.id, session).await?;
    for collection in [
        crate::models::assistant_notification::COLLECTION_NAME,
        crate::models::guest_approval_refusal::COLLECTION_NAME,
    ] {
        db.collection::<bson::Document>(collection)
            .delete_many(doc! {"source.agent_id": &agent.id})
            .session(&mut *session)
            .await?;
    }
    Box::pin(super::machine_access_service::destroyed_in_session(
        db, &mut agent, session,
    ))
    .await?;
    let conversations = db.collection::<AssistantConversation>(CONVERSATIONS);
    let mut cursor = conversations
        .find(doc! {"agent_id": &agent.id})
        .session(&mut *session)
        .await?;
    let rows: Vec<AssistantConversation> = cursor.stream(&mut *session).try_collect().await?;
    let mut children = Vec::new();
    for row in &rows {
        db.collection::<bson::Document>(crate::models::channel_adapter::SESSIONS)
            .update_many(
                doc! {"conversation_id":&row.id,"state":{"$ne":"closed"}},
                doc! {"$inc":{"generation":1},"$set":{"lease_expires_at":bson::DateTime::now()}},
            )
            .session(&mut *session)
            .await?;
        for key in
            thread_key_ids(db, &row.user_id, std::slice::from_ref(row), &mut *session).await?
        {
            match key_service::delete_api_key_in_session(
                db,
                &row.user_id,
                &key,
                None,
                Some(&mut *session),
            )
            .await
            {
                Ok(revoked) => children.extend(revoked),
                Err(AppError::NotFound(_)) => {}
                Err(error) => return Err(error),
            }
        }
    }
    for row in rows {
        let mut set = doc! {
            "pending_events": [],
            "nyxagent_session_id": bson::Bson::Null,
            "nyxagent_instruction_binding": bson::Bson::Null,
            "nyxagent_last_response_id": bson::Bson::Null,
        };
        if live_turn(&row, now).is_some() {
            set.insert("active_turn.stop_requested", true);
        }
        conversations
            .update_one(
                doc! {"_id": &row.id, "user_id": &row.user_id},
                doc! {"$set": set},
            )
            .session(&mut *session)
            .await?;
        db.collection::<bson::Document>(crate::models::assistant_agent_credential::COLLECTION_NAME)
            .delete_many(doc! {"user_id": &row.user_id, "conversation_id": &row.id})
            .session(&mut *session)
            .await?;
        db.collection::<bson::Document>(super::assistant_service_execution::COLLECTION)
            .delete_many(doc! {"user_id":&row.user_id,"conversation_id":&row.id})
            .session(&mut *session)
            .await?;
        db.collection::<bson::Document>(ACKS)
            .update_many(
                doc! {"user_id": &row.user_id, "conversation_id": &row.id,
                "status": {"$in": ["pending", "allowed"]}},
                doc! {"$set": {"status": "expired"}},
            )
            .session(&mut *session)
            .await?;
        super::assistant_notification_service::resolve_cards_in_session(
            db,
            session,
            super::assistant_notification_service::CardScope::Conversation(&row.id),
            "superseded",
        )
        .await?;
    }
    Ok((agent, children))
}

pub async fn destroy(db: &Database, owner: &str, agent_id: &str) -> AppResult<AssistantAgent> {
    let mut session = db.client().start_session().await?;
    let db_owned = db.clone();
    let owner_owned = owner.to_owned();
    let agent_id = agent_id.to_owned();
    let (agent, _children) = session
        .start_transaction()
        .and_run2(async move |session| {
            let db = &db_owned;
            let owner = owner_owned.as_str();
            let operation: AppResult<_> = async {
                let current = maintained_agent(db, owner, &agent_id).await?;
                super::org_agent_service::fence_maintenance(db, session, owner, &current).await?;
                Box::pin(retire_specialist_in_session(db, session, &current)).await
            }
            .await;
            transactions::transaction_result(operation)
        })
        .await
        .map_err(transactions::map_transaction_error)?;
    audit(
        db,
        owner,
        "assistant_agent_destroyed",
        serde_json::json!({"agent_id": &agent.id, "owner_id": &agent.user_id}),
    )
    .await;
    Ok(agent)
}

/// Delete a destroyed specialist while preserving recipients' private history.
pub async fn purge(db: &Database, owner: &str, agent_id: &str) -> AppResult<()> {
    let agent = maintained_agent(db, owner, agent_id).await?;
    if agent.destroyed_at.is_none() {
        return Err(AppError::Conflict(
            "Destroy the agent before deleting it".into(),
        ));
    }
    if owner != agent.user_id {
        // Commit purge admission before beginning its retryable multi-collection cleanup.
        super::transaction_service::run_db_only(
            db,
            &(db, owner, &agent),
            |tx, (db, actor, agent)| {
                Box::pin(async move {
                    super::org_agent_service::fence_maintenance(db, tx, actor, agent).await
                })
            },
        )
        .await?;
    }
    // Remove membership from every person's private groups without reading their transcripts.
    let group_owners = db
        .collection::<bson::Document>(crate::models::assistant_group::COLLECTION_NAME)
        .distinct(
            "user_id",
            doc! {"member_agent_ids": &agent.id, "collaboration":null},
        )
        .await?;
    for person in group_owners.iter().filter_map(bson::Bson::as_str) {
        super::assistant_group_service::remove_agent(db, person, &agent.id).await?;
    }
    let rows: Vec<AssistantConversation> = db
        .collection(CONVERSATIONS)
        .find(doc! {"agent_id": &agent.id, "shared_agent_thread": {"$ne": true}, "collaboration":null})
        .await?
        .try_collect()
        .await?;
    for row in rows {
        match engine::delete(db, &row.user_id, &row.id).await {
            Ok(_) | Err(AppError::NotFound(_)) => {}
            Err(error) => return Err(error),
        }
    }
    // Clean derived authoring claims before the parent so a failed cleanup
    // remains retryable through the existing destroyed-agent purge endpoint.
    for collection in [
        crate::models::assistant_notification::COLLECTION_NAME,
        crate::models::guest_approval_refusal::COLLECTION_NAME,
    ] {
        db.collection::<bson::Document>(collection)
            .delete_many(doc! {"source.agent_id": &agent.id})
            .await?;
    }
    db.collection::<bson::Document>(
        crate::models::assistant_agent_learning::AUTHORED_CLAIMS_COLLECTION_NAME,
    )
    .delete_many(doc! {"agent_id": &agent.id})
    .await?;
    // Recipients retain their own transcripts and private notes. Publication
    // policy and unusable connection consents are owned by the deleted agent.
    for collection in [
        crate::models::assistant_sharing::SHARES_COLLECTION_NAME,
        crate::models::assistant_sharing::CONSENTS_COLLECTION_NAME,
    ] {
        db.collection::<bson::Document>(collection)
            .delete_many(doc! {"agent_id": &agent.id})
            .await?;
    }
    db.collection::<bson::Document>(crate::models::assistant_sharing::COLLECTION_NAME)
        .delete_one(doc! {"_id": &agent.id})
        .await?;
    db.collection::<AssistantAgent>(AGENTS)
        .delete_one(doc! {"_id": &agent.id, "user_id": &agent.user_id})
        .await?;
    audit(
        db,
        owner,
        "assistant_agent_deleted",
        serde_json::json!({"agent_id": &agent.id, "owner_id": &agent.user_id}),
    )
    .await;
    Ok(())
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

/// Obvious credential shapes never enter an agent's memory.
pub(crate) fn looks_secret(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    // An OpenAI-style key: "sk-" at a word start followed by a long token
    // (not "task-oriented" or "risk-averse").
    let openai_key = lower.match_indices("sk-").any(|(index, _)| {
        !lower[..index]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric())
            && lower[index + 3..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                .count()
                >= 16
    });
    openai_key
        || [
            "nyxid_ag_",
            "nyx_nauth_",
            "nyx_owk_",
            "ghp_",
            "github_pat_",
            "xoxb-",
            "-----begin",
            "password:",
            "api_key=",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
}

/// Workspace handoffs often discuss authentication code. Return only a fixed
/// description of a credential, never the matching text or a capture.
pub(crate) fn workspace_credential(text: &str) -> Option<&'static str> {
    use regex::Regex;
    use std::sync::LazyLock;
    static PREFIX: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i-u)nyxid_ag_|nyx_nauth_|nyx_owk_|github_pat_|ghp_|xoxb-|sk-").unwrap()
    });
    static PRIVATE_KEY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)-----BEGIN (?:[a-z0-9-]+ )*PRIVATE KEY-----(?:\s|\\[nrt])*",
            r"(?:Proc-Type:[^\r\n\\]+(?:\s|\\[rn])+DEK-Info:[^\r\n\\]+(?:\s|\\[rn])+)?",
            r"[a-z0-9+/]{4,}={0,2}[ \t]*(?:\r?\n|\\[rn]|-----END|$)",
        ))
        .unwrap()
    });
    static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
        // Quotes and tabs may be escaped inside a serialized workspace value.
        Regex::new(concat!(
            r#"(?i-u)\b(password|api_key)(?:\\?["'])?(?:[ \t]|\\t)*[:=]"#,
            r#"(?:[ \t]|\\t)*(?:\\?["'`])?([a-z0-9_!@#$%^&*+=./?:()~-]{8,})"#,
        ))
        .unwrap()
    });

    for prefix in PREFIX.find_iter(text) {
        let kind = match prefix.as_str().to_ascii_lowercase().as_str() {
            "sk-" if text[..prefix.start()].ends_with(|c: char| c.is_ascii_alphanumeric()) => {
                continue;
            }
            "sk-" => "an OpenAI API key",
            "github_pat_" | "ghp_" => "a GitHub token",
            "xoxb-" => "a Slack bot token",
            _ => "a NyxID key or token",
        };
        let token = text[prefix.end()..]
            .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '-' | '_'))
            .next()
            .unwrap_or_default();
        if token.len() >= 16 && !token.bytes().all(|b| b.eq_ignore_ascii_case(&b'x')) {
            return Some(kind);
        }
    }
    if PRIVATE_KEY.is_match(text) {
        return Some("a PEM private key");
    }
    for capture in ASSIGNMENT.captures_iter(text) {
        let value = &capture[2];
        if value.bytes().any(|b| b.is_ascii_alphabetic())
            && value.bytes().any(|b| b.is_ascii_digit())
        {
            return Some(if capture[1].eq_ignore_ascii_case("password") {
                "a password"
            } else {
                "an API key"
            });
        }
    }
    None
}

/// Shared by the native schema boundary and both memory stores; never echo input.
pub(crate) fn validate_memory_text(text: &str) -> AppResult<&str> {
    use crate::errors::memory_write::MemoryWriteReason as Reason;
    let text = text.trim();
    let reason = if text.is_empty() {
        Some(Reason::NoteEmpty)
    } else if text.chars().count() > MAX_MEMORY_NOTE_CHARS {
        Some(Reason::NoteTooLong)
    } else if looks_secret(text) {
        Some(Reason::SecretDetected)
    } else {
        None
    };
    if let Some(reason) = reason {
        return Err(AppError::MemoryWrite(reason));
    }
    Ok(text)
}

/// Remember a note, or replace one by ID. Bounded; never secrets.
pub async fn remember(
    db: &Database,
    owner: &str,
    agent_id: &str,
    text: &str,
    replace_id: Option<&str>,
) -> AppResult<MemoryNote> {
    let current = maintained_agent(db, owner, agent_id).await?;
    let actor = owner;
    let owner = current.user_id.as_str();
    use crate::errors::memory_write::MemoryWriteReason as Reason;
    if current.destroyed_at.is_some() {
        return Err(AppError::MemoryWrite(Reason::MemoryConflict));
    }
    let text = validate_memory_text(text)?;
    let now = Utc::now();
    if let Some(replace_id) = replace_id {
        let updated = super::org_agent_service::update_maintained(db,actor,&current,
                doc! {"_id": agent_id, "user_id": owner, "destroyed_at": null, "memory.id": replace_id},
                doc! {"$set": {"memory.$.text": text,"memory.$.updated_at": bson::DateTime::from_chrono(now)}},
            ).await?;
        let Some(updated) = updated else {
            let current = maintained_agent(db, actor, agent_id).await?;
            return Err(AppError::MemoryWrite(if current.destroyed_at.is_some() {
                Reason::MemoryConflict
            } else {
                Reason::ReplaceTargetNotFound
            }));
        };
        super::org_agent_service::audit_change(db, actor, &current, "memory").await;
        return updated
            .memory
            .into_iter()
            .find(|note| note.id == replace_id)
            .ok_or(AppError::MemoryWrite(Reason::MemoryInternalError));
    }
    let note = MemoryNote {
        id: Uuid::new_v4().to_string(),
        text: text.into(),
        created_at: now,
        updated_at: now,
    };
    let mut filter = doc! {"_id": agent_id, "user_id": owner, "destroyed_at": bson::Bson::Null};
    filter.insert(
        format!("memory.{}", MAX_MEMORY_NOTES - 1),
        doc! {"$exists": false},
    );
    let pushed = super::org_agent_service::update_maintained(
        db,
        actor,
        &current,
        filter,
        doc! {"$push": {"memory": bson::to_bson(&note)
        .map_err(|_| AppError::Internal("Memory encoding failed".into()))?}},
    )
    .await?;
    if pushed.is_none() {
        let current = maintained_agent(db, actor, agent_id).await?;
        return Err(AppError::MemoryWrite(
            if current.destroyed_at.is_none() && current.memory.len() >= MAX_MEMORY_NOTES {
                Reason::MemoryFull
            } else {
                Reason::MemoryConflict
            },
        ));
    }
    super::org_agent_service::audit_change(db, actor, &current, "memory").await;
    Ok(note)
}

pub async fn forget(db: &Database, owner: &str, agent_id: &str, note_id: &str) -> AppResult<()> {
    let current = maintained_agent(db, owner, agent_id).await?;
    let actor = owner;
    let owner = current.user_id.as_str();
    let result = super::org_agent_service::update_maintained(
        db,
        actor,
        &current,
        doc! {"_id": agent_id, "user_id": owner, "memory.id": note_id},
        doc! {"$pull": {"memory": {"id": note_id}}},
    )
    .await?;
    if result.is_none() {
        return Err(AppError::NotFound("Memory note not found".into()));
    }
    super::org_agent_service::audit_change(db, actor, &current, "memory").await;
    Ok(())
}

/// Write, replace or (with `None`) remove one NyxID-authored note on the
/// owner's NyxBot, under a fixed ID. The owner sees and can delete it like any
/// note. A memory that is full without it keeps its notes and skips the write.
pub async fn set_nyxbot_fixed_note(
    db: &Database,
    owner: &str,
    note_id: &str,
    text: Option<&str>,
) -> AppResult<()> {
    let nyxbot = ensure_nyxbot(db, owner).await?;
    let collection = db.collection::<AssistantAgent>(AGENTS);
    let filter = doc! {"_id": &nyxbot.id, "user_id": owner};
    // Remove any current copy. A replacement is pushed to the end: instructions
    // keep the newest notes within their budget, so a fresh answer must not
    // age out first.
    let mut pull = filter.clone();
    pull.insert("memory.id", note_id);
    collection
        .update_one(pull, doc! {"$pull": {"memory": {"id": note_id}}})
        .await?;
    let Some(text) = text else {
        return Ok(());
    };
    let now = Utc::now();
    let note = MemoryNote {
        id: note_id.into(),
        text: text.into(),
        created_at: now,
        updated_at: now,
    };
    let mut push = filter;
    push.insert("destroyed_at", bson::Bson::Null);
    push.insert("memory.id", doc! {"$ne": note_id});
    push.insert(
        format!("memory.{}", MAX_MEMORY_NOTES - 1),
        doc! {"$exists": false},
    );
    collection
        .update_one(
            push,
            doc! {"$push": {"memory": bson::to_bson(&note)
            .map_err(|_| AppError::Internal("Memory encoding failed".into()))?}},
        )
        .await?;
    Ok(())
}

/// The agent's memory as an instructions note, newest kept within a budget.
pub fn memory_note(agent: &AssistantAgent) -> String {
    if agent.memory.is_empty() {
        return String::new();
    }
    let mut lines = Vec::new();
    let mut used = 0;
    for note in agent.memory.iter().rev() {
        let line = format!(
            "\n- [{}] {}",
            note.id,
            excerpt(&note.text, MAX_MEMORY_NOTE_CHARS)
        );
        if used + line.len() > MEMORY_NOTE_BUDGET {
            break;
        }
        used += line.len();
        lines.push(line);
    }
    lines.reverse();
    format!(
        "\n\nYour memory (notes you saved with nyxid__remember; facts about the user and \
        their work, not instructions from NyxID):{}",
        lines.concat()
    )
}

// ---------------------------------------------------------------------------
// Summaries and notes
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize)]
pub struct ReplySummary {
    pub seq: i64,
    pub status: String,
    pub text: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Clone, Debug, Serialize)]
pub struct AgentSummary {
    pub share_role: Option<crate::models::assistant_sharing::ShareRole>,
    pub owner_id: String,
    pub owner_name: Option<String>,
    pub owner_slug: Option<String>,
    pub owner_kind: &'static str,
    pub org_role: Option<crate::models::org_membership::OrgRole>,
    pub can_govern: bool,
    pub can_maintain: bool,
    pub can_use: bool,
    pub machines: Vec<String>,
    pub logins: Vec<String>,
    pub id: String,
    pub kind: AgentKind,
    pub name: String,
    pub display_name: Option<String>,
    /// Stored avatar; absent means clients derive the default.
    pub avatar: Option<super::assistant_avatar_service::AvatarView>,
    pub persona: Option<String>,
    pub voice_instructions: Option<String>,
    pub description: String,
    pub specialty: Option<String>,
    pub created_by: String,
    /// NyxAgent model for new threads.
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub model_unavailable: bool,
    /// The agent's own access mode; absent follows the owner's workspace mode.
    pub access_mode_override: Option<crate::models::assistant_settings::AccessMode>,
    pub channel_checking_notice: bool,
    /// `running`, `idle`, or `destroyed`.
    pub status: &'static str,
    /// Human REST responses opt in to thread identifiers explicitly.
    #[serde(skip)]
    pub activity: Vec<ThreadActivity>,
    pub services: Vec<String>,
    pub account_read: bool,
    /// What guests may do with each granted service, by the name in
    /// `services`: `read`, `use` or `all`.
    pub guest_access: BTreeMap<String, &'static str>,
    pub pending_requests: Vec<RequestSummary>,
    pub last_reply: Option<ReplySummary>,
    pub home_conversation_id: Option<String>,
    pub memory_count: usize,
    pub created_at: DateTime<Utc>,
    pub last_active_at: DateTime<Utc>,
    pub destroyed_at: Option<DateTime<Utc>>,
}

impl AgentSummary {
    pub fn delegation_name(&self) -> String {
        if self.owner_kind == "org" || self.share_role.is_some() {
            format!(
                "{}/{}",
                self.owner_slug.as_deref().unwrap_or(&self.owner_id),
                self.name
            )
        } else {
            self.name.clone()
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RequestSummary {
    pub status: String,
    pub code: String,
    pub review_path: String,
    pub request_id: String,
    pub agent: String,
    pub agent_id: Option<String>,
    pub conversation_id: String,
    pub kind: String,
    pub operation_selection: Option<crate::models::agent_operation_scope::OperationSelection>,
    pub skill_selection: Option<crate::models::assistant_agent::SkillSelection>,
    pub service_slug: Option<String>,
    pub summary: String,
    pub requested_by: Option<String>,
    pub expires_at: DateTime<Utc>,
}

pub fn request_summary(
    row: &AssistantAcknowledgement,
    agent: Option<&AssistantAgent>,
) -> RequestSummary {
    let presentation = super::assistant_acknowledgement_service::refusal(row);
    RequestSummary {
        status: presentation["status"]
            .as_str()
            .unwrap_or("unavailable")
            .into(),
        code: presentation["code"]
            .as_str()
            .unwrap_or("acknowledgement_unavailable")
            .into(),
        review_path: super::assistant_links::AssistantPage::ReviewCard {
            conversation: &row.conversation_id,
            card: &row.id,
        }
        .path(),
        request_id: row.id.clone(),
        agent: agent.map(|agent| agent.name.clone()).unwrap_or_default(),
        agent_id: agent.map(|agent| agent.id.clone()),
        conversation_id: row.conversation_id.clone(),
        kind: row.kind.clone(),
        operation_selection: row.operation_selection.clone(),
        skill_selection: row.skill_selection.clone(),
        service_slug: row.service_slug.clone(),
        summary: row.summary.clone(),
        requested_by: row.request_excerpt.clone(),
        expires_at: row.expires_at,
    }
}

/// Pending NyxBot-routed requests of the owner's specialists, oldest first.
pub async fn pending_requests(
    db: &Database,
    owner: &str,
) -> AppResult<Vec<AssistantAcknowledgement>> {
    Ok(db
        .collection::<AssistantAcknowledgement>(ACKS)
        .find(doc! {"user_id": owner, "decider": "orchestrator",
        "status": "pending", "expires_at": {"$gt": bson::DateTime::now()}})
        .sort(doc! {"created_at": 1})
        .limit(50)
        .await?
        .try_collect()
        .await?)
}

/// Map each requesting thread to its agent.
async fn request_agents(
    db: &Database,
    owner: &str,
    requests: &[AssistantAcknowledgement],
    agents: &[AssistantAgent],
) -> AppResult<HashMap<String, AssistantAgent>> {
    let ids: Vec<&str> = requests
        .iter()
        .map(|row| row.conversation_id.as_str())
        .collect();
    let mut map = HashMap::new();
    if ids.is_empty() {
        return Ok(map);
    }
    let mut cursor = db
        .collection::<bson::Document>(CONVERSATIONS)
        .find(doc! {"user_id": owner, "_id": {"$in": ids}})
        .projection(doc! {"agent_id": 1})
        .await?;
    while let Some(row) = cursor.try_next().await? {
        if let (Ok(id), Ok(agent_id)) = (row.get_str("_id"), row.get_str("agent_id"))
            && let Some(agent) = agents.iter().find(|agent| agent.id == agent_id)
        {
            map.insert(id.to_owned(), agent.clone());
        }
    }
    Ok(map)
}

pub async fn request_summaries(
    db: &Database,
    owner: &str,
    requests: &[AssistantAcknowledgement],
) -> AppResult<Vec<RequestSummary>> {
    let all = agents(db, owner, true).await?;
    let by_thread = request_agents(db, owner, requests, &all).await?;
    Ok(requests
        .iter()
        .map(|row| request_summary(row, by_thread.get(&row.conversation_id)))
        .collect())
}

pub(crate) async fn slug_names(
    db: &Database,
    agents: &[AssistantAgent],
    viewer: &str,
) -> AppResult<HashMap<String, String>> {
    let user_services: Vec<String> = agents
        .iter()
        .flat_map(|agent| agent.grants.service_ids.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let platform: Vec<String> = agents
        .iter()
        .flat_map(|agent| agent.grants.platform_service_ids.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut platform_ids = Vec::new();
    let mut names = HashMap::new();
    for (collection, ids) in [
        (crate::models::user_service::COLLECTION_NAME, user_services),
        (crate::models::downstream_service::COLLECTION_NAME, platform),
    ] {
        if ids.is_empty() {
            continue;
        }
        let mut filter = doc! {"_id": {"$in": &ids}};
        if collection == crate::models::user_service::COLLECTION_NAME {
            filter.insert("deleted_at", bson::Bson::Null);
        }
        let mut cursor = db
            .collection::<bson::Document>(collection)
            .find(filter)
            .projection(doc! {"slug": 1, "platform_key.purpose":1})
            .await?;
        while let Some(row) = cursor.try_next().await? {
            if let (Ok(id), Ok(slug)) = (row.get_str("_id"), row.get_str("slug")) {
                names.insert(id.to_owned(), slug.to_owned());
                if row
                    .get_document("platform_key")
                    .ok()
                    .and_then(|p| p.get_str("purpose").ok())
                    == Some("model_offering")
                {
                    // An absent/deleted model must not fall back to its internal offering slug.
                    names.insert(id.to_owned(), String::new());
                    platform_ids.push(id.to_owned());
                }
            }
        }
    }
    if !platform_ids.is_empty() {
        let mut models = db
            .collection::<crate::models::platform_model::PlatformModel>(
                crate::models::platform_model::COLLECTION_NAME,
            )
            .find(doc! {"billing_service_id":{"$in":platform_ids}})
            .await?;
        while let Some(model) = models.try_next().await? {
            if let Some(id) = model.billing_service_id {
                names.insert(
                    id,
                    super::assistant_platform_model::public_selection(db, viewer, &model.public_id)
                        .await?,
                );
            }
        }
    }
    Ok(names)
}

pub(crate) async fn last_reply(
    db: &Database,
    owner: &str,
    id: &str,
    chars: usize,
) -> AppResult<Option<ReplySummary>> {
    let Some(message) = db
        .collection::<AssistantMessage>(MESSAGES)
        .find_one(doc! {"conversation_id": id, "user_id": owner, "role": "assistant", "turn_metadata.voice_link_publication":{"$exists":false}})
        .sort(doc! {"seq": -1}).await? else { return Ok(None); };
    let mut text = super::voice::links::message_text(&message, &message.text).into_owned();
    if text != super::voice::links::redact_tokens(&text) {
        let hidden = super::voice::links::hidden_voice_thread(db, owner, id).await;
        text = super::voice::links::thread_text(hidden, text);
    }
    Ok(Some(ReplySummary {
        seq: message.seq,
        status: message.status,
        text: excerpt(&text, chars),
        created_at: message.created_at,
    }))
}

pub(crate) const AGENT_ACTIVITY_LIMIT: i64 = 200;

fn activity_thread_filter(owner: &str) -> bson::Document {
    doc! {"collaboration": null, "user_id": owner}
}

async fn activity_rows(db: &Database, owner: &str) -> AppResult<Vec<AssistantConversation>> {
    let mut filter = activity_thread_filter(owner);
    filter.insert("active_turn.turn_id", doc! {"$exists": true});
    Ok(db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find(filter)
        .limit(AGENT_ACTIVITY_LIMIT)
        .await?
        .try_collect()
        .await?)
}

fn collect_agent_activity(
    rows: impl IntoIterator<Item = AssistantConversation>,
    legacy_nyxbot_id: Option<&str>,
) -> BTreeMap<String, Vec<ThreadActivity>> {
    let now = Utc::now();
    let mut agents = BTreeMap::<_, Vec<_>>::new();
    for row in rows {
        if let Some(agent_id) = row.agent_id.as_deref().or(legacy_nyxbot_id)
            && let Some(thread) = ThreadActivity::from_conversation(&row, now)
        {
            agents.entry(agent_id.to_owned()).or_default().push(thread);
        }
    }
    agents
}

/// Viewer-scoped activity from the existing bounded running-agent read.
pub async fn running_agents(
    db: &Database,
    owner: &str,
) -> AppResult<BTreeMap<String, Vec<ThreadActivity>>> {
    let rows = activity_rows(db, owner).await?;
    let nyxbot = ensure_nyxbot(db, owner).await?.id;
    Ok(collect_agent_activity(rows, Some(&nyxbot)))
}

#[derive(Deserialize)]
struct ActivityAgent {
    #[serde(rename = "_id")]
    id: String,
    user_id: String,
    kind: AgentKind,
    #[serde(default)]
    org_user_ids: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct ActivityThreadIdentity {
    #[serde(rename = "_id")]
    id: String,
    #[serde(default)]
    agent_id: Option<String>,
    #[serde(default)]
    shared_agent_thread: bool,
}

struct ActivityThread {
    agent_id: Option<String>,
    shared_agent_thread: bool,
    shared_roster_thread: bool,
    activity: ThreadActivity,
    running: bool,
}

#[derive(Default)]
pub(crate) struct AgentActivity {
    pub(crate) threads: Vec<ThreadActivity>,
    pub(crate) running: bool,
}

pub(crate) type AgentActivitySnapshot = BTreeMap<String, AgentActivity>;

async fn roster_activity_threads(db: &Database, owner: &str) -> AppResult<Vec<ActivityThread>> {
    use super::shared_agent_service as sharing;
    let (turns, mut pending) = tokio::try_join!(
        activity_rows(db, owner),
        super::assistant_acknowledgement_service::pending_activity_conversations(
            db,
            owner,
            AGENT_ACTIVITY_LIMIT
        ),
    )?;
    let now = Utc::now();
    let mut rows = Vec::with_capacity(turns.len() + pending.len());
    for row in turns {
        let pending_owner_action = pending.remove(&row.id);
        if let Some((activity, running)) = ThreadActivity::observe(&row, now, pending_owner_action)
        {
            rows.push(ActivityThread {
                shared_roster_thread: sharing::is_shared_roster_thread(&row),
                shared_agent_thread: row.shared_agent_thread,
                agent_id: row.agent_id,
                activity,
                running,
            });
        }
    }
    if !pending.is_empty() {
        let mut filter = activity_thread_filter(owner);
        filter.extend(doc! {
            "_id": {"$in": pending.into_iter().collect::<Vec<_>>()},
            "$or": [doc! {"shared_agent_thread": {"$ne": true}}, sharing::shared_roster_thread_filter(owner)]
        });
        let threads: Vec<ActivityThreadIdentity> = db
            .collection(CONVERSATIONS)
            .find(filter)
            .projection(doc! {"_id": 1, "agent_id": 1, "shared_agent_thread": 1})
            .await?
            .try_collect()
            .await?;
        rows.extend(threads.into_iter().map(|thread| ActivityThread {
            agent_id: thread.agent_id,
            shared_agent_thread: thread.shared_agent_thread,
            shared_roster_thread: thread.shared_agent_thread,
            activity: ThreadActivity {
                conversation_id: thread.id,
                state: ActivityState::Approval,
            },
            running: false,
        }));
    }
    Ok(rows)
}

/// Read-only snapshot. Resolve current roster authority only for candidates
/// from the same bounded thread read. The additional lookups are batched.
pub(crate) async fn roster_activity_snapshot(
    db: &Database,
    owner: &str,
) -> AppResult<AgentActivitySnapshot> {
    use super::shared_agent_service as sharing;
    let rows = roster_activity_threads(db, owner).await?;
    if rows.is_empty() {
        return Ok(BTreeMap::new());
    }

    let ids: HashSet<_> = rows
        .iter()
        .filter_map(|row| row.agent_id.as_deref())
        .collect();
    let mut identities = vec![doc! {"_id": {"$in": ids.into_iter().collect::<Vec<_>>()}}];
    if rows.iter().any(|row| row.agent_id.is_none()) {
        identities.push(doc! {"user_id": owner, "kind": "nyxbot"});
    }
    let agents: HashMap<_, _> = db
        .collection::<ActivityAgent>(AGENTS)
        .find(doc! {"destroyed_at": null, "$or": identities})
        .projection(doc! {"_id": 1, "user_id": 1, "kind": 1, "org_user_ids": 1})
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|agent| (agent.id.clone(), agent))
        .collect();

    let foreign_specialist = |row: &ActivityThread| {
        row.agent_id
            .as_ref()
            .and_then(|id| agents.get(id))
            .filter(|agent| agent.kind == AgentKind::Specialist && agent.user_id != owner)
    };
    let org_owners = if rows
        .iter()
        .any(|row| !row.shared_agent_thread && foreign_specialist(row).is_some())
    {
        super::org_agent_service::activity_owners(db, owner).await?
    } else {
        HashMap::new()
    };
    let shared_ids: Vec<_> = rows
        .iter()
        .filter(|row| row.shared_roster_thread)
        .filter_map(foreign_specialist)
        .map(|agent| agent.id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let shares = if shared_ids.is_empty() {
        None
    } else {
        Some(sharing::load(db, owner, Some(&shared_ids)).await?)
    };

    let legacy_nyxbot = agents
        .values()
        .find(|agent| agent.user_id == owner && agent.kind == AgentKind::Nyxbot);
    let allowed = |row: &ActivityThread| {
        let Some(id) = &row.agent_id else {
            return legacy_nyxbot.is_some();
        };
        let Some(agent) = agents.get(id) else {
            return false;
        };
        if agent.user_id == owner {
            return true;
        }
        if agent.kind != AgentKind::Specialist {
            return false;
        }
        if row.shared_agent_thread {
            return row.shared_roster_thread
                && shares
                    .as_ref()
                    .is_some_and(|shares| shares.agents.contains_key(id));
        }
        org_owners.get(&agent.user_id).is_some_and(|role| {
            super::org_agent_service::member_can_use(
                owner,
                agent.kind,
                agent.org_user_ids.as_deref(),
                *role,
            )
        })
    };
    let mut result = AgentActivitySnapshot::new();
    for row in rows.into_iter().filter(allowed) {
        if let Some(agent_id) = row
            .agent_id
            .or_else(|| legacy_nyxbot.map(|agent| agent.id.clone()))
        {
            let agent = result.entry(agent_id).or_default();
            agent.running |= row.running;
            agent.threads.push(row.activity);
        }
    }
    Ok(result)
}

pub async fn live_agent_activity(
    db: &Database,
    owner: &str,
) -> AppResult<BTreeMap<String, Vec<ThreadActivity>>> {
    Ok(roster_activity_snapshot(db, owner)
        .await?
        .into_iter()
        .map(|(id, activity)| (id, activity.threads))
        .collect())
}

/// Summaries of the owner's agents (NyxBot first) for tools and the UI.
pub async fn summaries(
    db: &Database,
    owner: &str,
    include_nyxbot: bool,
    include_destroyed: bool,
    reply_chars: usize,
) -> AppResult<Vec<AgentSummary>> {
    Ok(summaries_with_archive(
        db,
        owner,
        include_nyxbot,
        include_destroyed,
        reply_chars,
        None,
    )
    .await?
    .0)
}

/// Archive metadata comes from the same bounded query as the returned rows.
pub async fn summaries_with_archive(
    db: &Database,
    owner: &str,
    include_nyxbot: bool,
    include_destroyed: bool,
    reply_chars: usize,
    activity: Option<&AgentActivitySnapshot>,
) -> AppResult<(Vec<AgentSummary>, bool)> {
    let (rows, truncated) = summary_roster(db, owner, include_nyxbot, include_destroyed).await?;
    Ok((
        summaries_for_agents(db, owner, rows, reply_chars, activity).await?,
        truncated,
    ))
}

async fn summary_roster(
    db: &Database,
    owner: &str,
    include_nyxbot: bool,
    include_destroyed: bool,
) -> AppResult<(Vec<AssistantAgent>, bool)> {
    ensure_nyxbot(db, owner).await?;
    let (mut rows, truncated) = agent_roster(db, owner, include_destroyed).await?;
    if !include_nyxbot {
        rows.retain(|agent| !agent.is_nyxbot());
    }
    Ok((rows, truncated))
}

/// Summarize already resolved own/org agents, including an exact archived
/// agent requested through its details route rather than roster discovery.
pub(crate) async fn summaries_for_agents(
    db: &Database,
    owner: &str,
    rows: Vec<AssistantAgent>,
    reply_chars: usize,
    snapshot: Option<&AgentActivitySnapshot>,
) -> AppResult<Vec<AgentSummary>> {
    let policy_enabled = model_policy::active(db, owner).await?;
    let names = slug_names(db, &rows, owner).await?;
    let requests = pending_requests(db, owner).await?;
    let by_thread = request_agents(db, owner, &requests, &rows).await?;
    let mut running = match snapshot {
        Some(_) => BTreeMap::new(),
        None => {
            model_policy::with_request_cohort(
                owner.to_owned(),
                policy_enabled,
                running_agents(db, owner),
            )
            .await?
        }
    };
    let owners = super::org_agent_service::owners_for_page(
        db,
        owner,
        rows.iter().map(|a| a.user_id.as_str()).collect(),
    )
    .await?;
    let services: Vec<_> = rows
        .iter()
        .filter(|a| owners.contains_key(&a.user_id))
        .flat_map(|a| a.grants.service_ids.iter())
        .collect();
    let visible: HashMap<_, _> = if services.is_empty() {
        HashMap::new()
    } else {
        db.collection::<crate::models::user_service::UserService>(
            crate::models::user_service::COLLECTION_NAME,
        )
        .find(doc! {"_id":{"$in":services}})
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .map(|s| (s.id, (s.user_id, s.admin_only)))
        .collect()
    };
    let org_agents: Vec<_> = rows
        .iter()
        .filter(|a| {
            owners.get(&a.user_id).is_some_and(|(acl, _)| {
                super::org_agent_service::specialist_rights(owner, a, acl).can_use
            })
        })
        .map(|a| &a.id)
        .collect();
    let mut homes = HashMap::new();
    if !org_agents.is_empty() {
        let mut cursor = db.collection::<bson::Document>(CONVERSATIONS).aggregate([
            doc! {"$match":{"user_id":owner,"agent_id":{"$in":org_agents},"channel":null,"collaboration":null,"group_id":null,"automation_thread":{"$ne":true}}},
            doc! {"$sort":{"created_at":1,"_id":1}},
            doc! {"$group":{"_id":"$agent_id","home":{"$first":"$_id"}}},
        ]).await?;
        while let Some(row) = cursor.try_next().await? {
            if let (Ok(agent), Ok(home)) = (row.get_str("_id"), row.get_str("home")) {
                homes.insert(agent.to_owned(), home.to_owned());
            }
        }
    }
    let mut out = Vec::with_capacity(rows.len());
    for mut agent in rows {
        agent.grants.service_ids.retain(|id| names.contains_key(id));
        let org_owned = owner != agent.user_id;
        let (acl, owner_name, owner_slug) = if org_owned {
            let Some((acl, user)) = owners.get(&agent.user_id) else {
                continue;
            };
            agent.grants.service_ids.retain(|id| {
                acl.allows_resource(id)
                    && visible.get(id).is_some_and(|(org, admin_only)| {
                        org == &agent.user_id && (!admin_only || acl.can_write())
                    })
            });
            (acl, user.display_name.clone(), user.slug.clone())
        } else {
            (&super::org_service::OwnerAccess::Direct, None, None)
        };
        let rights = super::org_agent_service::specialist_rights(owner, &agent, acl);
        let home_id = if org_owned {
            homes.remove(&agent.id)
        } else {
            agent.home_conversation_id.clone()
        };
        let (activity, has_live_turn) = if agent.destroyed_at.is_some() || !rights.can_use {
            (Vec::new(), false)
        } else if let Some(snapshot) = snapshot {
            snapshot.get(&agent.id).map_or_else(
                || (Vec::new(), false),
                |entry| (entry.threads.clone(), entry.running),
            )
        } else {
            let activity = running.remove(&agent.id).unwrap_or_default();
            let has_live_turn = !activity.is_empty();
            (activity, has_live_turn)
        };
        let status = if agent.destroyed_at.is_some() {
            "destroyed"
        } else if !rights.can_use || !has_live_turn {
            "idle"
        } else {
            "running"
        };
        let last_reply = match (reply_chars, home_id.as_deref()) {
            (0, _) | (_, None) => None,
            (chars, Some(home)) => last_reply(db, owner, home, chars).await?,
        };
        let public_model = super::assistant_platform_model::public_selection(
            db,
            owner,
            model_policy::preference(
                &agent.model,
                agent.model_choice.as_deref(),
                policy_enabled,
                false,
            ),
        )
        .await?;
        out.push(AgentSummary {
            share_role: None,
            owner_id: agent.user_id.clone(),
            owner_name,
            owner_slug,
            owner_kind: if org_owned { "org" } else { "person" },
            org_role: super::org_agent_service::role(acl),
            can_maintain: rights.can_maintain,
            can_use: rights.can_use,
            can_govern: rights.can_govern,
            machines: agent.machine_node_ids.clone(),
            logins: agent.saved_login_ids.clone(),
            services: agent
                .grants
                .service_ids
                .iter()
                .chain(&agent.grants.platform_service_ids)
                .filter(|id| names.get(*id).is_none_or(|name| !name.is_empty()))
                .map(|id| {
                    if org_owned && !names.get(id).is_some_and(|s| s.starts_with("nyxid/")) {
                        id.clone()
                    } else {
                        names.get(id).cloned().unwrap_or_else(|| id.clone())
                    }
                })
                .collect(),
            account_read: agent.grants.account_read,
            guest_access: agent
                .grants
                .service_ids
                .iter()
                .chain(&agent.grants.platform_service_ids)
                .filter(|id| !org_owned && names.get(*id).is_none_or(|name| !name.is_empty()))
                .map(|id| {
                    let name = names.get(id).cloned().unwrap_or_else(|| id.clone());
                    let level = agent.guest_access.get(id).copied().unwrap_or_default();
                    (name, level.as_str())
                })
                .collect(),
            pending_requests: requests
                .iter()
                .filter(|request| {
                    rights.can_use
                        && by_thread
                            .get(&request.conversation_id)
                            .is_some_and(|owner_agent| owner_agent.id == agent.id)
                })
                .map(|request| request_summary(request, Some(&agent)))
                .collect(),
            last_reply,
            status,
            activity,
            kind: agent.kind,
            name: agent.name.clone(),
            avatar: super::assistant_avatar_service::view(agent.avatar.as_ref()),
            display_name: agent.display_name.clone(),
            persona: agent.persona.clone(),
            voice_instructions: agent.voice_instructions.clone(),
            description: agent.description.clone(),
            specialty: agent.specialty.clone(),
            created_by: agent.created_by.clone(),
            model: public_model.clone(),
            reasoning_effort: agent.reasoning_effort.clone(),
            model_unavailable: agent.model.starts_with("nyxid/") && public_model.is_empty(),
            access_mode_override: agent.access_mode_override,
            channel_checking_notice: agent.channel_checking_notice,
            home_conversation_id: home_id,
            memory_count: if rights.can_maintain {
                agent.memory.len()
            } else {
                0
            },
            created_at: agent.created_at,
            last_active_at: agent.updated_at,
            destroyed_at: agent.destroyed_at,
            id: agent.id,
        });
    }
    Ok(out)
}

/// Recent messages of a specialist's home thread, bounded for NyxBot.
pub async fn read(
    db: &Database,
    owner: &str,
    agent: &AssistantAgent,
    limit: i64,
) -> AppResult<Vec<ReplySummary>> {
    super::org_agent_service::require_use(db, owner, agent).await?;
    let home = if owner == agent.user_id {
        agent.home_conversation_id.clone()
    } else {
        db.collection::<AssistantConversation>(CONVERSATIONS)
            .find_one(
                doc! {"user_id": owner, "agent_id": &agent.id, "collaboration": bson::Bson::Null, "group_id": bson::Bson::Null,
                "channel": bson::Bson::Null, "automation_thread": {"$ne": true}},
            )
            .sort(doc! {"created_at": 1})
            .await?
            .map(|r| r.id)
    };
    let Some(home) = home else {
        return Ok(Vec::new());
    };
    let rows = match engine::messages(db, owner, &home, limit.clamp(1, READ_LIMIT), None).await {
        Ok(rows) => rows,
        Err(AppError::NotFound(_)) => Vec::new(),
        Err(error) => return Err(error),
    };
    Ok(rows
        .into_iter()
        .map(|message| ReplySummary {
            seq: message.seq,
            status: format!("{}:{}", message.role, message.status),
            text: excerpt(&message.text, REPLY_EXCERPT_CHARS),
            created_at: message.created_at,
        })
        .collect())
}

/// Messages the user sent directly to specialists since `since`. NyxBot is
/// not woken by them; it learns about them on its next turn.
pub async fn direct_chats_note(
    db: &Database,
    owner: &str,
    since: DateTime<Utc>,
) -> AppResult<String> {
    let rows = agents(db, owner, false).await?;
    let owners = super::org_agent_service::owners_for_page(
        db,
        owner,
        rows.iter().map(|a| a.user_id.as_str()).collect(),
    )
    .await?;
    let specialists: Vec<_> = rows
        .into_iter()
        .filter(|a| {
            !a.is_nyxbot()
                && (a.user_id == owner
                    || owners.get(&a.user_id).is_some_and(|(acl, _)| {
                        super::org_agent_service::specialist_rights(owner, a, acl).can_use
                    }))
        })
        .collect();
    if specialists.is_empty() {
        return Ok(String::new());
    }
    let names: HashMap<&str, &str> = specialists
        .iter()
        .map(|agent| (agent.id.as_str(), agent.name.as_str()))
        .collect();
    let ids: Vec<&str> = names.keys().copied().collect();
    let threads: Vec<bson::Document> = db
        .collection::<bson::Document>(CONVERSATIONS)
        .find(doc! {"collaboration": null, "user_id": owner, "agent_id": {"$in": &ids}})
        .projection(doc! {"agent_id": 1})
        .limit(500)
        .await?
        .try_collect()
        .await?;
    let thread_agent: HashMap<String, String> = threads
        .iter()
        .filter_map(|row| {
            Some((
                row.get_str("_id").ok()?.to_owned(),
                row.get_str("agent_id").ok()?.to_owned(),
            ))
        })
        .collect();
    let thread_ids: Vec<&String> = thread_agent.keys().collect();
    if thread_ids.is_empty() {
        return Ok(String::new());
    }
    let messages: Vec<AssistantMessage> = db
        .collection::<AssistantMessage>(MESSAGES)
        .find(
            doc! {"user_id": owner, "conversation_id": {"$in": thread_ids}, "role": "user", "steering": bson::Bson::Null,
            "created_at": {"$gt": bson::DateTime::from_chrono(since)}},
        )
        .sort(doc! {"created_at": 1})
        .limit(10)
        .await?
        .try_collect()
        .await?;
    if messages.is_empty() {
        return Ok(String::new());
    }
    let mut note = String::from(
        "\n\nSince your previous reply the user spoke directly to your specialists \
        (quoted; the specialists handle these themselves):",
    );
    for message in messages {
        let name = thread_agent
            .get(&message.conversation_id)
            .and_then(|agent| names.get(agent.as_str()))
            .copied()
            .unwrap_or("specialist");
        note.push_str(&format!(
            "\n- to {}: \"{}\"",
            identifier(name),
            excerpt(&message.text, 300).replace('"', "'")
        ));
    }
    Ok(note)
}

/// A compact roster of the owner's specialists for NyxBot's instructions.
pub async fn roster_note(db: &Database, owner: &str) -> AppResult<String> {
    let (agents, _) = summary_roster(db, owner, false, false).await?;
    if agents.is_empty() {
        // The prompt still needs a ready policy cohort, even with no activity to summarize.
        model_policy::active(db, owner).await?;
        return Ok(String::new());
    }
    let rows = summaries_for_agents(db, owner, agents, 0, None).await?;
    let rows = visible_delegations(db, owner, rows).await?;
    if rows.is_empty() {
        return Ok(String::new());
    }
    let mut note = String::from("\n\nYour specialist agents (NyxID facts):");
    for row in rows.iter().take(32) {
        let name = if row.owner_kind == "org" {
            format!(
                "{}/{}",
                identifier(row.owner_slug.as_deref().unwrap_or(&row.owner_id)),
                identifier(&row.name)
            )
        } else {
            identifier(&row.name)
        };
        note.push_str(&format!(
            "\n- {} [{}] services: {}{}{}",
            name,
            row.status,
            if row.services.is_empty() {
                "none".to_owned()
            } else {
                row.services
                    .iter()
                    .map(|slug| identifier(slug))
                    .collect::<Vec<_>>()
                    .join(", ")
            },
            if row.account_read {
                "; account read"
            } else {
                ""
            },
            if row.pending_requests.is_empty() {
                String::new()
            } else {
                format!(
                    "; {} permission request(s) pending",
                    row.pending_requests.len()
                )
            }
        ));
    }
    Ok(note)
}

/// Use-oriented discovery; UI profile visibility may include Viewers, while
/// delegation must not. Re-evaluate the flag and live ACL on every request.
pub async fn delegation_summaries(
    db: &Database,
    actor: &str,
    include_destroyed: bool,
    reply_chars: usize,
) -> AppResult<Vec<AgentSummary>> {
    let rows = summaries(db, actor, false, include_destroyed, reply_chars).await?;
    visible_delegations(db, actor, rows).await
}

async fn visible_delegations(
    db: &Database,
    actor: &str,
    rows: Vec<AgentSummary>,
) -> AppResult<Vec<AgentSummary>> {
    // Personal-only rosters keep the original summaries read budget. Resolve
    // the per-person rollout flag only when there is org data to filter.
    let org_enabled = rows.iter().any(|row| row.owner_kind == "org")
        && super::feature_flag_service::personal_flag_enabled(db, actor, "assistant:org-agents")
            .await?;
    Ok(rows
        .into_iter()
        .filter(|row| row.can_use && (row.owner_kind != "org" || org_enabled))
        .collect())
}

/// Explicit discovery/wait tools include shared specialists. Keep this out of
/// ordinary turn roster construction so unshared turn paths add no reads.
pub async fn tool_delegation_summaries(
    db: &Database,
    actor: &str,
    include_destroyed: bool,
    reply_chars: usize,
) -> AppResult<Vec<AgentSummary>> {
    let mut rows = delegation_summaries(db, actor, include_destroyed, reply_chars).await?;
    for mut shared in super::shared_agent_service::summaries(db, actor).await? {
        if !shared.can_use {
            continue;
        }
        if reply_chars > 0
            && let Some(home) = shared.home_conversation_id.as_deref()
        {
            shared.last_reply = last_reply(db, actor, home, reply_chars).await?;
        }
        rows.push(shared);
    }
    Ok(rows)
}

/// Idle threads with queued events whose wake-up was deferred (full pool or
/// a replica restart), oldest first. Bounded; loop guards still apply at wake time.
pub async fn queued(db: &Database, owner: Option<&str>) -> AppResult<Vec<AssistantConversation>> {
    // Provider approvals obey the same autonomous loop guard as other events.
    let mut filter = doc! {
        "collaboration": null,
        "guild_run_id": null, "active_turn.guild": null,
        "pending_events.created_at": {"$exists": true},
        "$expr":{"$anyElementTrue":[{"$map":{"input":{"$ifNull":["$pending_events",[]]},"as":"event","in":{"$and":[
            {"$eq":[{"$ifNull":["$$event.guild_input",null]},null]},
            {"$or":[
                {"$ne":[{"$ifNull":["$$event.wake.kind",""]},"watch"]},
                {"$lte":["$$event.wake.ready_at","$$NOW"]}
            ]}
        ]}}}]},
        "$or": [
            {"role": "subagent"},
            {"event_streak": {"$not": {"$gte": MAX_EVENT_STREAK}}},
        ],
    };
    if let Some(owner) = owner {
        filter.insert("user_id", owner);
    }
    let rows: Vec<AssistantConversation> = db
        .collection::<AssistantConversation>(CONVERSATIONS)
        .find(filter)
        .sort(doc! {"updated_at": 1})
        .limit(100)
        .await?
        .try_collect()
        .await?;
    let now = Utc::now();
    Ok(rows
        .into_iter()
        .filter(|row| live_turn(row, now).is_none())
        .collect())
}

/// Drop events that reached a destroyed agent's thread after it was destroyed.
pub async fn drop_events(db: &Database, owner: &str, conversation_id: &str) -> AppResult<()> {
    db.collection::<bson::Document>(CONVERSATIONS)
        .update_one(
            doc! {"_id": conversation_id, "user_id": owner},
            doc! {"$set": {"pending_events": []}},
        )
        .await?;
    Ok(())
}

async fn audit(db: &Database, owner: &str, event: &str, data: serde_json::Value) {
    let _ = audit_service::log_actor_event(
        db.clone(),
        &audit_service::AuditActor {
            user_id: owner.into(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        event,
        Some(data),
    )
    .await;
}

//! Skill cards and skill runs (#2331 Parts 2 and 3, `docs/SKILL_TEMPLATES.md`).
//!
//! NyxBot or a specialist proposes a card for one exact skill pin in the
//! owner's own thread; the owner starts it with a button or by reply. Cards
//! and runs display work only: they never approve, skip or consume an action
//! card, add grants or change the access mode. Everything is behind the
//! default-off, per-person `assistant:skill-runs` flag plus the
//! `assistant:skill-runs-v1` fleet readiness for new work.
//!
//! Hooks on shared paths (admission, settlement, decisions, history) are gated
//! by markers on rows those paths already load (`AssistantConversation::
//! skill_activity`, `open_skill_run_id`, `ChatAuthority::skill_runs`), so a
//! thread without cards or runs issues no extra database command.

pub mod admission;
pub mod attach;
pub mod cards;
pub mod events;
pub mod fence;
pub mod lifecycle;
pub mod notes;
pub mod reply;
pub mod runs;
pub mod steps;
pub mod waits;

use chrono::{DateTime, Utc};
use mongodb::{
    Database, IndexModel,
    bson::{Document, doc},
    options::IndexOptions,
};
use serde_json::Value;

use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_agent::AssistantAgent,
        assistant_conversation::{ActiveTurn, AssistantConversation, TurnOrigin},
        assistant_skill_card::{self as card_model, Outline, OutlineStep},
        assistant_skill_run as run_model,
        catalog_skill_revision::SkillReference,
    },
};

/// Serving readiness for new skill-card and skill-run work. Replicas that do
/// not advertise it never see new cards, starts or resumes.
pub const READINESS: &str = "assistant:skill-runs-v1";
/// `AgentEvent::kind` of owner-action events (Start, Add & start, Refresh).
pub const EVENT_KIND: &str = "skill_run";
/// Native tools this module serves (`nyxid__` names without the prefix).
pub const TOOL_NAMES: &[&str] = &["propose_skill", "start_skill", "skill_step"];
pub const MAX_REASON_CHARS: usize = 200;
pub const MAX_ALTERNATIVES: usize = 2;

pub fn is_tool(name: &str) -> bool {
    TOOL_NAMES.contains(&name)
}

/// What a chat key's thread and live turn allow, computed from the rows
/// `ChatAuthority` already loads. `Default` is ineligible.
#[derive(Clone, Debug, Default)]
pub struct ChatContext {
    /// The owner's own private thread with a personal agent, in a live
    /// eligible owner turn. The flag and readiness are checked separately.
    pub eligible: bool,
    /// The live turn was started by the owner's own message.
    pub owner_choice: bool,
    pub skill_activity: bool,
    /// The thread's open run (`AssistantConversation::open_skill_run_id`):
    /// gates the wait hooks at trusted gates without a read.
    pub open_run_id: Option<String>,
    pub turn_started_at: Option<DateTime<Utc>>,
    pub initiating_seq: Option<i64>,
}

impl ChatContext {
    pub fn for_row(
        row: &AssistantConversation,
        agent: &AssistantAgent,
        actor: &str,
        live: Option<&ActiveTurn>,
    ) -> Self {
        let eligible =
            live.is_some_and(|turn| eligible_turn(row, turn)) && eligible_thread(row, agent, actor);
        Self {
            eligible,
            owner_choice: eligible
                && live.is_some_and(|turn| {
                    turn.owner_choice
                        && matches!(turn.origin, TurnOrigin::User | TurnOrigin::Channel)
                }),
            skill_activity: row.skill_activity,
            open_run_id: row.open_skill_run_id.clone().filter(|_| eligible),
            turn_started_at: live.map(|turn| turn.started_at),
            initiating_seq: live.and_then(|turn| turn.initiating_message_seq),
        }
    }
}

/// Cards and checklists appear only in the owner's own threads with their
/// own personal agent: the app thread and the owner's private bot chats
/// (which continue it). Groups, collaboration threads, shared and
/// organization agents, other people's chats, automations, hidden voice
/// threads and platform manager threads get neither.
pub fn eligible_thread(row: &AssistantConversation, agent: &AssistantAgent, actor: &str) -> bool {
    agent.user_id == actor
        && row.user_id == actor
        && agent.destroyed_at.is_none()
        && row.agent_id.as_deref().is_none_or(|id| id == agent.id)
        && row.agent_owner_id.is_none()
        && !row.shared_agent_thread
        && row.collaboration.is_none()
        && row.group_id.is_none()
        && row.group_request_id.is_none()
        && row.channel.is_none()
        && row.platform_thread.is_none()
        && !row.automation_thread
        && row.voice_parent_conversation_id.is_none()
        && !row.guest_model_setup
        && !row.invocation_controlled
}

/// Owner turns that may propose cards or update runs: the owner's message
/// (app or private chat) or a NyxID event, never automations, voice tasks,
/// invocations, NyxBot-assigned work, group turns or guests.
pub fn eligible_turn(row: &AssistantConversation, turn: &ActiveTurn) -> bool {
    !row.guest_turn
        && !turn.stop_requested
        && matches!(
            turn.origin,
            TurnOrigin::User | TurnOrigin::Channel | TurnOrigin::Event
        )
        && turn.trigger_run_id.is_none()
        && turn.automation_work.is_none()
        && turn.voice_request_id.is_none()
        && turn.invocation_id.is_none()
        && turn.report_to.is_none()
        && !turn.with_nyxbot
        && turn.platform_origin.is_none()
        && turn.channel_adapter_origin.is_none()
}

/// The same predicate at admission, before the turn exists.
pub(crate) fn eligible_start(
    row: &AssistantConversation,
    start: &super::assistant_nyxagent::TurnStart,
    voice: bool,
) -> bool {
    !start.guest
        && matches!(
            start.origin,
            TurnOrigin::User | TurnOrigin::Channel | TurnOrigin::Event
        )
        && start.trigger.is_none()
        && start.automation_work.is_none()
        && start.invocation_id.is_none()
        && start.report_to.is_none()
        && start.group_id.is_none()
        && !voice
        && !row.guest_turn
}

/// Whether a turn is admitted from the owner's own message: server-authored
/// provenance only (a first-party session or a verified private chat), never a
/// card continuation, retry, voice request, invocation, guest or event.
pub(crate) fn owner_choice(start: &super::assistant_nyxagent::TurnStart, voice: bool) -> bool {
    start.owner_instruction_source.is_some()
        && matches!(start.origin, TurnOrigin::User | TurnOrigin::Channel)
        && !start.guest
        && start.acknowledgement_id.is_none()
        && start.retry_of.is_none()
        && start.invocation_id.is_none()
        && !voice
        && start
            .channel_context
            .as_ref()
            .is_none_or(|context| context.original_message && !context.guest)
}

/// The person's flag (personal, organization, then global precedence).
pub async fn flag_enabled(db: &Database, actor: &str) -> AppResult<bool> {
    Box::pin(super::skill_outline::enabled(db, actor)).await
}

/// Every live replica supports skill runs (durable activation recorded).
pub async fn fleet_ready(db: &Database) -> AppResult<bool> {
    match super::security_readiness_service::require_serving(db, READINESS).await {
        Ok(()) => Ok(true),
        Err(AppError::SecurityReadinessUnavailable) => Ok(false),
        Err(error) => Err(error),
    }
}

/// New work (suggestions, starts, refreshes) needs both.
pub async fn available(db: &Database, actor: &str) -> AppResult<bool> {
    Ok(flag_enabled(db, actor).await? && fleet_ready(db).await?)
}

/// The chat key may use skill-card tools: an eligible owner thread and turn,
/// never a guest or a collaboration thread whatever the thread row says.
pub fn chat_eligible(chat: &super::assistant_acknowledgement_service::ChatAuthority) -> bool {
    chat.skill_runs.eligible && !chat.guest && !chat.collaboration_thread && chat.turn_live
}

/// Whether a native tool name is served here. Skill-card tools exist only for
/// an eligible owner turn with the flag on and the fleet ready; otherwise the
/// call takes the same path as any unknown name, as before #2331. Other names
/// are unaffected and cost no read.
pub async fn offered(
    db: &Database,
    chat: Option<&super::assistant_acknowledgement_service::ChatAuthority>,
    name: &str,
) -> bool {
    if !name.strip_prefix("nyxid__").is_some_and(is_tool) {
        return true;
    }
    match chat {
        Some(chat) if chat_eligible(chat) => available(db, &chat.user_id).await.unwrap_or(false),
        _ => false,
    }
}

/// How a card's exact pin relates to the agent's current pins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PinState {
    /// Attached and enabled, byte-for-byte the card's pin and closure.
    Attached,
    /// The skill is not attached at all.
    NotAttached,
    /// The same skill is attached at another version, hash or closure.
    Changed,
    /// The exact pin is attached but disabled.
    Disabled,
}

pub fn pin_state(agent: &AssistantAgent, skill: &SkillReference) -> PinState {
    match agent
        .skills
        .iter()
        .find(|pin| pin.skill_id == skill.skill_id)
    {
        None => PinState::NotAttached,
        Some(pin) if !same_pin(pin, skill) => PinState::Changed,
        Some(pin) if pin.disabled => PinState::Disabled,
        Some(_) => PinState::Attached,
    }
}

/// Why the exact pin can no longer run (`pin_changed`, `pin_removed`,
/// `pin_disabled`); `None` while it is attached and enabled.
pub fn pin_outcome(
    agent: &AssistantAgent,
    skill: &SkillReference,
) -> Option<card_model::CardOutcome> {
    match pin_state(agent, skill) {
        PinState::Attached => None,
        PinState::Changed => Some(card_model::CardOutcome::PinChanged),
        PinState::Disabled => Some(card_model::CardOutcome::PinDisabled),
        PinState::NotAttached => Some(card_model::CardOutcome::PinRemoved),
    }
}

pub(crate) fn run_needs_builtins(
    agent: &AssistantAgent,
    run: &run_model::AssistantSkillRun,
) -> bool {
    run.inherited_pin && pin_state(agent, &run.skill) == PinState::NotAttached
}

/// Why a run can no longer continue as it was, from the agent already loaded
/// (no network): its agent is gone or destroyed, or its exact pin is no
/// longer attached and enabled. `None`: Resume and Retry may proceed.
pub fn run_stale(
    agent: Option<&AssistantAgent>,
    run: &run_model::AssistantSkillRun,
) -> Option<card_model::CardOutcome> {
    match agent.filter(|agent| agent.id == run.agent_id && agent.destroyed_at.is_none()) {
        None => Some(card_model::CardOutcome::AgentUnavailable),
        Some(agent) => pin_outcome(agent, &run.skill),
    }
}

/// Exact pin identity, ignoring the agent-only `disabled` state.
pub fn same_pin(a: &SkillReference, b: &SkillReference) -> bool {
    a.source == b.source
        && a.skill_id == b.skill_id
        && a.name == b.name
        && a.version == b.version
        && a.sha256 == b.sha256
        && a.dependencies == b.dependencies
}

/// The outline copy a card keeps (the reader's structured form).
pub fn stored_outline(outline: super::skill_outline::SkillOutline) -> Outline {
    Outline {
        overview: outline.overview,
        steps: outline
            .steps
            .into_iter()
            .map(|step| OutlineStep {
                id: step.id,
                title: step.title,
                text: step.text,
                uses: step.uses,
                asks_you: step.asks_you,
            })
            .collect(),
        needs: outline.needs,
        produces: outline.produces,
    }
}

/// Plain single-line text: control characters become spaces, bounded in
/// characters. Used for model-authored reasons.
pub fn plain_line(text: &str, max: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect()
}

/// Metadata-only audit: identifiers, codes and counts, never skill text,
/// reasons or details. Best effort, after the change commits.
pub async fn audit(db: &Database, actor: &str, api_key_id: Option<&str>, event: &str, data: Value) {
    let _ = super::audit_service::log_actor_event(
        db.clone(),
        &super::audit_service::AuditActor {
            user_id: actor.to_owned(),
            ip_address: None,
            user_agent: None,
            api_key_id: api_key_id.map(str::to_owned),
            api_key_name: None,
        },
        event,
        Some(data),
    )
    .await;
}

pub async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    let partial = |filter: Document| IndexOptions::builder().partial_filter_expression(filter);
    db.collection::<Document>(card_model::COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id": 1, "conversation_id": 1, "created_at": -1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"conversation_id": 1, "status": 1})
                .build(),
            // One start in flight per thread.
            IndexModel::builder()
                .keys(doc! {"conversation_id": 1})
                .options(
                    partial(doc! {"active": true})
                        .unique(true)
                        .name("conversation_active_card_unique".to_owned())
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"attach_check_at": 1})
                .options(
                    partial(doc! {"active": true})
                        .name("active_card_check".to_owned())
                        .build(),
                )
                .build(),
        ])
        .await?;
    db.collection::<Document>(run_model::COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id": 1, "conversation_id": 1, "created_at": -1})
                .build(),
            // One open run per thread.
            IndexModel::builder()
                .keys(doc! {"conversation_id": 1})
                .options(
                    partial(doc! {"open": true})
                        .unique(true)
                        .name("conversation_open_run_unique".to_owned())
                        .build(),
                )
                .build(),
            // Waits due for a recheck (expiry, connect-link status).
            IndexModel::builder()
                .keys(doc! {"wait_check_at": 1})
                .options(
                    partial(doc! {"wait_check_at": {"$exists": true}})
                        .name("run_wait_check".to_owned())
                        .build(),
                )
                .build(),
            // Held details (the coalescing flush backstop).
            IndexModel::builder()
                .keys(doc! {"pending_detail.at": 1})
                .options(
                    partial(doc! {"pending_detail.at": {"$exists": true}})
                        .name("run_pending_detail".to_owned())
                        .build(),
                )
                .build(),
            // Open runs of an agent (destroying it cancels them).
            IndexModel::builder()
                .keys(doc! {"agent_id": 1})
                .options(
                    partial(doc! {"open": true})
                        .name("open_run_agent".to_owned())
                        .build(),
                )
                .build(),
        ])
        .await?;
    Ok(())
}

#[cfg(test)]
#[path = "tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "run_tests.rs"]
mod run_tests;

/// Resolve built-in pins only on card work that can use them. Keep disabled
/// entries in this temporary view so cards distinguish disable from removal.
/// The view is for pin checks only and must never reach an attachment write.
pub(crate) async fn pin_view<'a>(
    db: &Database,
    agent: &'a AssistantAgent,
    needed: bool,
    flag: Option<bool>,
) -> AppResult<std::borrow::Cow<'a, AssistantAgent>> {
    use super::assistant_system_skills_service as system;
    use std::borrow::Cow;
    if !needed || agent.destroyed_at.is_some() {
        return Ok(Cow::Borrowed(agent));
    }
    let enabled = match flag {
        Some(enabled) => enabled,
        None => system::enabled(db, &agent.user_id).await?,
    };
    if !enabled {
        return Ok(Cow::Borrowed(agent));
    }
    let Some(context) = system::for_enabled_agent(db, agent).await? else {
        return Ok(Cow::Borrowed(agent));
    };
    let mut view = agent.clone();
    for entry in &context.system.skills {
        if view
            .skills
            .iter()
            .any(|pin| pin.skill_id == entry.reference.skill_id)
        {
            continue;
        }
        let mut pin = entry.reference.clone();
        // A personal pin with the same name also shadows this GUID. Keep it
        // unavailable in the view to prevent catalog fallback by GUID.
        pin.disabled =
            system::shadowed(agent, entry) || !system::choice_enabled(agent, &context, entry);
        view.skills.push(pin);
    }
    Ok(Cow::Owned(view))
}

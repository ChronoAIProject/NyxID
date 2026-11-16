//! Turn admission: carry out queued owner actions and bind the open run, in
//! `begin_owner_turn_in_session`'s transaction. Threads without skill events,
//! an open run or a pending Add & start continuation return before any read.

use chrono::{DateTime, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
};
use serde_json::json;

use super::{PinState, cards, eligible_start, eligible_thread, events, pin_state, runs};
use crate::{
    errors::AppResult,
    models::{
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
        assistant_conversation::{AgentEvent, AssistantConversation, TurnOrigin},
        assistant_skill_card::{
            AssistantSkillCard, COLLECTION_NAME as CARDS, CardOutcome, CardStatus, OwnerAction,
            OwnerActionKind, StartKind,
        },
    },
    services::assistant_nyxagent::TurnStart,
};

#[derive(Default)]
pub(crate) struct Admitted {
    /// The turn's events, with stale owner actions dropped.
    pub events: Vec<AgentEvent>,
    /// A human skill action admitted this turn: it resets the event streak and
    /// is exempt from the hourly event budget, like an owner message.
    pub owner_action: bool,
    /// Markers for the turn's input message (translated by clients).
    pub actions: Vec<OwnerAction>,
    /// `assistant_skill_run_started` payloads, audited after the commit.
    pub audits: Vec<serde_json::Value>,
}

/// Whether an admission carries queued owner actions: an ordinary event wake
/// of the thread that may update skill runs, never a trigger, automation,
/// invocation, voice, group, report-to, card-decision or retry turn.
pub(crate) fn takes_owner_actions(
    row: &AssistantConversation,
    start: &TurnStart,
    voice: bool,
) -> bool {
    start.origin == TurnOrigin::Event
        && eligible_start(row, start, voice)
        && start.acknowledgement_id.is_none()
        && start.retry_of.is_none()
}

/// Take the thread's queued owner actions out of the queue before event
/// selection. Returns `(taken, held)`: an admission that carries them takes
/// the current ones, alone, as its events (owner actions that are no longer
/// current are dropped); any other admission holds all of them, untouched,
/// for the caller to put back after its own selection. No read without a
/// queued owner action.
pub(crate) async fn take_owner_actions_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &mut AssistantConversation,
    start: &TurnStart,
    voice: bool,
) -> AppResult<(Vec<AgentEvent>, Vec<AgentEvent>)> {
    if !row.pending_events.iter().any(events::is_owner_action) {
        return Ok((Vec::new(), Vec::new()));
    }
    let (actions, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut row.pending_events)
        .into_iter()
        .partition(events::is_owner_action);
    row.pending_events = rest;
    if !takes_owner_actions(row, start, voice) {
        return Ok((Vec::new(), actions));
    }
    let mut current = Vec::new();
    for event in actions {
        if events::current_card_in_session(db, session, &row.user_id, &row.id, &event)
            .await?
            .is_some()
        {
            current.push(event);
        }
    }
    Ok((current, Vec::new()))
}

async fn thread_agent_in_session(
    db: &Database,
    session: &mut ClientSession,
    row: &AssistantConversation,
) -> AppResult<Option<AssistantAgent>> {
    let Some(agent_id) = row.agent_id.as_deref() else {
        return Ok(None);
    };
    Ok(db
        .collection::<AssistantAgent>(AGENTS)
        .find_one(doc! {"_id": agent_id})
        .session(session)
        .await?)
}

/// Admit `events` for a new turn. `row` is the conversation the admission will
/// write; markers set here commit with the turn.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn admit_in_session(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    row: &mut AssistantConversation,
    events: Vec<AgentEvent>,
    start: &TurnStart,
    voice: bool,
    turn_id: &str,
    now: DateTime<Utc>,
) -> AppResult<Admitted> {
    let has_actions = events.iter().any(events::is_owner_action);
    let continuation = start.acknowledgement_id.is_some() && row.skill_activity;
    if !has_actions && row.open_skill_run_id.is_none() && !continuation {
        return Ok(Admitted {
            events,
            ..Default::default()
        });
    }
    let agent = thread_agent_in_session(db, session, row).await?;
    let thread = agent
        .as_ref()
        .is_some_and(|agent| eligible_thread(row, agent, owner));
    let turn = eligible_start(row, start, voice);
    let enabled = if (has_actions || row.open_skill_run_id.is_some()) && thread && turn {
        super::available(db, owner).await?
    } else {
        false
    };
    let mut admitted = Admitted::default();
    for event in events {
        if !events::is_owner_action(&event) {
            admitted.events.push(event);
            continue;
        }
        let Some(card) =
            events::current_card_in_session(db, session, owner, &row.id, &event).await?
        else {
            continue;
        };
        if !turn {
            // Only an eligible owner turn carries out a skill action (and
            // only those take them from the queue); an ineligible admission
            // never ends a card: the action stays queued for the next wake.
            row.pending_events.push(event);
            continue;
        }
        let Some((kind, _)) = events::parse(&event.id) else {
            continue;
        };
        let Some(agent) = agent.as_ref().filter(|_| thread) else {
            let outcome = if agent.as_ref().is_none_or(|a| a.destroyed_at.is_some()) {
                CardOutcome::AgentUnavailable
            } else {
                CardOutcome::Unavailable
            };
            exit(db, session, &card, kind, outcome).await?;
            continue;
        };
        if !enabled {
            exit(db, session, &card, kind, CardOutcome::Unavailable).await?;
            continue;
        }
        match kind {
            OwnerActionKind::RefreshRequested => {
                let mut set = doc! {"refresh_pending": false};
                set.insert("action_event_id", bson::Bson::Null);
                cards::transition(db, Some(&mut *session), &card, set).await?;
                admitted.owner_action = true;
                admitted.actions.push(OwnerAction {
                    kind,
                    card_id: card.id.clone(),
                    run_id: None,
                });
                admitted.events.push(event);
            }
            OwnerActionKind::Started | OwnerActionKind::AttachRequested => {
                match pin_state(agent, &card.skill) {
                    PinState::Attached => {
                        let start_kind = if kind == OwnerActionKind::Started {
                            StartKind::Button
                        } else {
                            StartKind::AddAndStart
                        };
                        if let Some(run_id) = start_run(
                            db,
                            session,
                            owner,
                            row,
                            &card,
                            start_kind,
                            turn_id,
                            now,
                            &mut admitted.audits,
                        )
                        .await?
                        {
                            admitted.owner_action = true;
                            admitted.actions.push(OwnerAction {
                                kind: OwnerActionKind::Started,
                                card_id: card.id.clone(),
                                run_id: Some(run_id),
                            });
                            admitted.events.push(event);
                        }
                    }
                    PinState::NotAttached if kind == OwnerActionKind::AttachRequested => {
                        let set = doc! {"attach_turn_id": turn_id};
                        if cards::transition(db, Some(&mut *session), &card, set).await? {
                            admitted.owner_action = true;
                            admitted.actions.push(OwnerAction {
                                kind,
                                card_id: card.id.clone(),
                                run_id: None,
                            });
                            admitted.events.push(event);
                        }
                    }
                    state => {
                        let outcome = match state {
                            PinState::Changed => CardOutcome::PinChanged,
                            PinState::Disabled => CardOutcome::PinDisabled,
                            _ => CardOutcome::PinRemoved,
                        };
                        cards::exit_in_session(db, session, &card, outcome).await?;
                    }
                }
            }
            OwnerActionKind::Resumed | OwnerActionKind::Retried => {}
        }
    }
    // A browser continuation after a linked Add & start card makes this turn
    // responsible for the attachment.
    if continuation
        && turn
        && let Some(ack) = start.acknowledgement_id.as_deref()
    {
        db.collection::<AssistantSkillCard>(CARDS)
            .update_one(
                doc! {"user_id": owner, "conversation_id": &row.id, "status": "attaching",
                "attach_acknowledgement_id": ack},
                doc! {"$set": {"attach_turn_id": turn_id, "updated_at": bson::DateTime::now()}},
            )
            .session(&mut *session)
            .await?;
    }
    // Binding rule: the thread's open run follows the eligible owner turn
    // admitted with the flag on and the fleet ready; nothing else binds it.
    if let Some(run_id) = row.open_skill_run_id.clone()
        && enabled
        && !admitted
            .actions
            .iter()
            .any(|a| a.run_id.as_deref() == Some(run_id.as_str()))
        && !runs::bind_in_session(db, session, owner, &row.id, &run_id, turn_id).await?
        && runs::open_run_in_session(db, session, owner, &row.id)
            .await?
            .is_none()
    {
        row.open_skill_run_id = None;
    }
    Ok(admitted)
}

/// A queued owner action that cannot proceed ends its card with a fixed code.
async fn exit(
    db: &Database,
    session: &mut ClientSession,
    card: &AssistantSkillCard,
    kind: OwnerActionKind,
    outcome: CardOutcome,
) -> AppResult<()> {
    if kind == OwnerActionKind::RefreshRequested {
        let mut set = doc! {"refresh_pending": false};
        set.insert("action_event_id", bson::Bson::Null);
        cards::transition(db, Some(session), card, set).await?;
    } else {
        cards::exit_in_session(db, session, card, outcome).await?;
    }
    Ok(())
}

/// Create the run for a queued Start (or an Add & start whose pin is already
/// attached) in the admission transaction. `None` when another run is open.
#[allow(clippy::too_many_arguments)]
async fn start_run(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    row: &mut AssistantConversation,
    card: &AssistantSkillCard,
    kind: StartKind,
    turn_id: &str,
    now: DateTime<Utc>,
    audits: &mut Vec<serde_json::Value>,
) -> AppResult<Option<String>> {
    if runs::open_run_in_session(db, session, owner, &row.id)
        .await?
        .is_some()
    {
        cards::exit_in_session(db, session, card, CardOutcome::RunOpen).await?;
        return Ok(None);
    }
    let run_id = card
        .run_id
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let run = runs::new_run(card, &run_id, turn_id, kind, now);
    let mut set = cards::status_set(CardStatus::Started, None);
    set.insert("run_id", &run_id);
    set.insert("attach_turn_id", bson::Bson::Null);
    if !cards::transition(db, Some(&mut *session), card, set).await? {
        return Ok(None);
    }
    runs::insert_in_session(db, session, &run).await?;
    row.skill_activity = true;
    row.open_skill_run_id = Some(run_id.clone());
    audits.push(json!({
        "conversation_id": run.conversation_id, "agent_id": run.agent_id,
        "card_id": run.card_id, "run_id": run.id, "skill_id": run.skill.skill_id,
        "version": run.skill.version, "steps": run.steps.len(),
        "start_kind": run.start_kind, "attempt": 1,
    }));
    Ok(Some(run_id))
}

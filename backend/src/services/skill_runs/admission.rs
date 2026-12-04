//! Turn admission: carry out queued owner actions (Start, Add & start,
//! Refresh, Resume, Retry) and bind the open run, in
//! `begin_owner_turn_in_session`'s transaction. Threads without skill events,
//! an open run or a pending Add & start continuation return before any read.
//!
//! Binding rule: an eligible owner turn (User, Channel or Event origin, no
//! trigger, automation, invocation, voice, report-to or group) admitted with
//! the flag on and the fleet ready becomes the only turn allowed to update
//! the thread's open run; binding reconciles the run's waits first. A turn
//! admitted otherwise never binds, so it cannot update the run.

use chrono::{DateTime, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
};
use serde_json::{Value, json};

use super::{
    PinState, cards, eligible_start, eligible_thread, events, fence, pin_state, runs, steps, waits,
};
use crate::{
    errors::AppResult,
    models::{
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
        assistant_conversation::{AgentEvent, AssistantConversation, TurnOrigin},
        assistant_skill_card::{
            AssistantSkillCard, COLLECTION_NAME as CARDS, CardOutcome, CardStatus, OwnerAction,
            OwnerActionKind, StartKind,
        },
        assistant_skill_run::{AssistantSkillRun, COLLECTION_NAME as RUNS, MAX_TURN_IDS},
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
    /// Audit records (run started, resumed, retried, step changes), written
    /// after the commit.
    pub audits: Vec<(&'static str, Value)>,
    /// The Resume/Retry duplicate fence for this turn (`retry_digests`).
    pub retry_digests: Vec<String>,
    pub business_identities: Vec<String>,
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
        && !crate::services::assistant_skill_templates::queued_opening(row)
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
        if events::is_current_in_session(db, session, &row.user_id, &row.id, &event).await? {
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
        if events::parse(&event.id).is_some_and(|(kind, _)| events::on_run(kind)) {
            if !turn {
                row.pending_events.push(event);
                continue;
            }
            let thread_agent = agent.as_ref().filter(|_| thread);
            Box::pin(run_action(
                db,
                session,
                owner,
                row,
                event,
                thread_agent,
                enabled,
                turn_id,
                now,
                &mut admitted,
            ))
            .await?;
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
                let view =
                    super::pin_view(db, agent, cards::needs_builtins(agent, &card), None).await?;
                match pin_state(&view, &card.skill) {
                    PinState::Attached => {
                        let mut card = card;
                        if pin_state(agent, &card.skill) == PinState::NotAttached {
                            card.inherited_pin = true;
                        }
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
        // Invisible binding needs no revision bump: every card writer updates fields in place.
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
    {
        bind(
            db,
            session,
            row,
            agent.as_ref(),
            &run_id,
            turn_id,
            start.acknowledgement_id.as_deref(),
            now,
            &mut admitted,
        )
        .await?;
    }
    Ok(admitted)
}

/// Bind the open run to the admitted turn, applying what the server sees
/// first: a connect link completed meanwhile, or the continuation of the
/// exact allowed card, continues its step in this turn. A run whose exact pin
/// is no longer attached and enabled on the thread's agent (already loaded,
/// no network) is not bound: it ends as cancelled with the pin reason on its
/// step and the thread's marker clears.
#[allow(clippy::too_many_arguments)]
async fn bind(
    db: &Database,
    session: &mut ClientSession,
    row: &mut AssistantConversation,
    agent: Option<&AssistantAgent>,
    run_id: &str,
    turn_id: &str,
    acknowledgement: Option<&str>,
    now: DateTime<Utc>,
    admitted: &mut Admitted,
) -> AppResult<()> {
    let approvals = admitted
        .events
        .iter()
        .filter_map(|event| {
            event
                .id
                .strip_prefix("execution-decision:")
                .map(str::to_owned)
        })
        .collect::<Vec<_>>();
    let audits = &mut admitted.audits;
    let run = db
        .collection::<AssistantSkillRun>(RUNS)
        .find_one(
            doc! {"_id": run_id, "user_id": &row.user_id, "conversation_id": &row.id,
            "open": true},
        )
        .session(&mut *session)
        .await?;
    let Some(run) = run else {
        row.open_skill_run_id = runs::open_run_in_session(db, session, &row.user_id, &row.id)
            .await?
            .map(|run| run.id);
        return Ok(());
    };
    let mut next = run.clone();
    // A turn is admitted only when none is live: a run still bound to another
    // turn lost that turn, which ends first (its running step fails).
    let mut changed = false;
    if run
        .turn_id
        .as_deref()
        .is_some_and(|previous| previous != turn_id)
    {
        changed |= steps::fold_pending(&mut next);
        waits::reconcile(
            db,
            Some(&mut *session),
            &mut next,
            now,
            waits::Mode::TurnEnd,
        )
        .await?;
        steps::turn_ended(&mut next, Some("turn_lost"), now);
        next.turn_id = None;
        changed |= next.steps != run.steps;
        steps::derive(&mut next, now);
        if !next.open {
            steps::bump(&mut next, now);
            steps::store(db, Some(&mut *session), &run, &mut next, doc! {}).await?;
            audits.extend(steps::audits(&run, &next));
            row.open_skill_run_id = None;
            return Ok(());
        }
    }
    let view = match agent {
        Some(agent) => {
            Some(super::pin_view(db, agent, super::run_needs_builtins(agent, &next), None).await?)
        }
        None => None,
    };
    if let Some(outcome) = super::run_stale(view.as_deref(), &next) {
        steps::fold_pending(&mut next);
        steps::cancel_unpinned(&mut next, now, outcome.as_str());
        next.turn_id = None;
        steps::bump(&mut next, now);
        steps::store(db, Some(&mut *session), &run, &mut next, doc! {}).await?;
        audits.extend(steps::audits(&run, &next));
        row.open_skill_run_id = None;
        // The cancelled run's connect-link continuation retires with it,
        // including a wake this very admission was about to carry.
        let retired = runs::retire_link_watches(db, &mut *session, &run).await?;
        row.pending_events.retain(|event| !retired.wakes(event));
        admitted.events.retain(|event| !retired.wakes(event));
        return Ok(());
    }
    changed |= waits::reconcile(
        db,
        Some(&mut *session),
        &mut next,
        now,
        waits::Mode::Admission {
            acknowledgement,
            approvals: &approvals,
        },
    )
    .await?;
    next.turn_id = Some(turn_id.to_owned());
    remember(&mut next, turn_id);
    if changed {
        steps::bump(&mut next, now);
        steps::store(db, Some(&mut *session), &run, &mut next, doc! {}).await?;
        audits.extend(steps::audits(&run, &next));
        if !next.open {
            row.open_skill_run_id = None;
        }
    } else {
        db.collection::<AssistantSkillRun>(RUNS)
            .update_one(
                {
                    let mut filter = doc! {"_id": &run.id, "user_id": &run.user_id, "revision": run.revision, "turn_id": &run.turn_id, "open": true};
                    steps::match_version(&mut filter, run.version);
                    filter
                },
                doc! {"$set": {"turn_id": turn_id, "turn_ids": &next.turn_ids}, "$inc": {"version": 1_i64}},
            )
            .session(&mut *session)
            .await?;
    }
    Ok(())
}

/// Remember a turn the run executes in (newest kept, bounded).
fn remember(run: &mut AssistantSkillRun, turn_id: &str) {
    if !run.turn_ids.iter().any(|id| id == turn_id) {
        run.turn_ids.push(turn_id.to_owned());
    }
    let excess = run.turn_ids.len().saturating_sub(MAX_TURN_IDS);
    run.turn_ids.drain(..excess);
}

/// A queued Resume or Retry, carried out in this turn: the same checks as
/// Start (flag, readiness, eligible thread, the exact pin still attached and
/// enabled), then the first unfinished step runs again with the duplicate
/// fence on the turn. A Resume or Retry that can no longer proceed is
/// cleared, leaving the run as it was.
#[allow(clippy::too_many_arguments)]
async fn run_action(
    db: &Database,
    session: &mut ClientSession,
    owner: &str,
    row: &mut AssistantConversation,
    event: AgentEvent,
    agent: Option<&AssistantAgent>,
    enabled: bool,
    turn_id: &str,
    now: DateTime<Utc>,
    admitted: &mut Admitted,
) -> AppResult<()> {
    let Some(run) = events::current_run_in_session(db, session, owner, &row.id, &event).await?
    else {
        return Ok(());
    };
    let Some((kind, _)) = events::parse(&event.id) else {
        return Ok(());
    };
    let proceed = match agent {
        Some(agent) if enabled && agent.id == run.agent_id => {
            let view =
                super::pin_view(db, agent, super::run_needs_builtins(agent, &run), None).await?;
            pin_state(&view, &run.skill) == PinState::Attached
        }
        _ => false,
    };
    let mut next = run.clone();
    if !proceed {
        next.resume_pending = None;
        steps::bump(&mut next, now);
        steps::store(
            db,
            Some(&mut *session),
            &run,
            &mut next,
            doc! {"resume_pending.event_id": &event.id},
        )
        .await?;
        if !next.open && row.open_skill_run_id.as_deref() == Some(run.id.as_str()) {
            row.open_skill_run_id = None;
        }
        return Ok(());
    }
    let fenced = fence::compute(db, Some(&mut *session), &run).await?;
    steps::restart(&mut next, now);
    next.resume_pending = None;
    next.attempts = run.attempts.max(1) + 1;
    next.turn_id = Some(turn_id.to_owned());
    remember(&mut next, turn_id);
    steps::bump(&mut next, now);
    if !steps::store(
        db,
        Some(&mut *session),
        &run,
        &mut next,
        doc! {"resume_pending.event_id": &event.id},
    )
    .await?
    {
        return Ok(());
    }
    row.skill_activity = true;
    row.open_skill_run_id = Some(run.id.clone());
    admitted.retry_digests.extend(fenced.digests);
    admitted
        .business_identities
        .extend(fenced.business_identities);
    admitted.owner_action = true;
    admitted.actions.push(OwnerAction {
        kind,
        card_id: run.card_id.clone(),
        run_id: Some(run.id.clone()),
    });
    admitted.audits.extend(steps::audits(&run, &next));
    admitted.audits.push((
        "assistant_skill_run_started",
        json!({
            "conversation_id": run.conversation_id, "agent_id": run.agent_id,
            "card_id": run.card_id, "run_id": run.id, "skill_id": run.skill.skill_id,
            "version": run.skill.version, "steps": run.steps.len(),
            "start_kind": if kind == OwnerActionKind::Resumed { "resumed" } else { "retried" },
            "attempt": next.attempts,
        }),
    ));
    admitted.events.push(event);
    Ok(())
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
    audits: &mut Vec<(&'static str, Value)>,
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
    if run.inherited_pin {
        set.insert("inherited_pin", true);
    }
    set.insert("attach_turn_id", bson::Bson::Null);
    if !cards::transition(db, Some(&mut *session), card, set).await? {
        return Ok(None);
    }
    runs::insert_in_session(db, session, &run).await?;
    row.skill_activity = true;
    row.open_skill_run_id = Some(run_id.clone());
    audits.push((
        "assistant_skill_run_started",
        json!({
            "conversation_id": run.conversation_id, "agent_id": run.agent_id,
            "card_id": run.card_id, "run_id": run.id, "skill_id": run.skill.skill_id,
            "version": run.skill.version, "steps": run.steps.len(),
            "start_kind": run.start_kind, "attempt": 1,
        }),
    ));
    Ok(Some(run_id))
}

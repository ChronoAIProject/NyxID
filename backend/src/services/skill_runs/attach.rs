//! Add & start: NyxBot attaches the card's exact pin through the existing
//! `set_agent_skills` flow (an owner card in Auto and Ask every time, an
//! automatic receipt in Full access), and the run starts when that exact pin
//! is attached. Only a selection equal to the agent's current pins plus
//! exactly the card's pin, enabled, is linked to the card.

use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
};
use serde_json::Value;

use super::{cards, same_pin};
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_acknowledgement::{AssistantAcknowledgement, COLLECTION_NAME as ACKS},
        assistant_agent::AssistantAgent,
        assistant_conversation::AssistantConversation,
        assistant_skill_card::{
            AssistantSkillCard, AttachAttempt, COLLECTION_NAME as CARDS, CardOutcome, CardStatus,
            StartKind,
        },
        catalog_skill_revision::SkillReference,
    },
    services::{agent_skill_service::Selection, assistant_acknowledgement_service::ChatAuthority},
};

/// The thread's Add & start a `set_agent_skills` call may complete.
pub struct Chain {
    pub card: AssistantSkillCard,
    /// The selection is exactly the current pins plus the card's pin, enabled.
    pub exact: bool,
}

/// Exactly the agent's current pins (unchanged, including disabled state)
/// plus `pin`, enabled, at the agent's current revision.
pub fn exact_selection(
    agent: &AssistantAgent,
    selection: &Selection,
    pin: &SkillReference,
) -> bool {
    if selection.expected_revision != agent.skills_revision
        || selection.skills.len() != agent.skills.len() + 1
        || agent
            .skills
            .iter()
            .any(|current| current.skill_id == pin.skill_id)
        || !agent
            .skills
            .iter()
            .all(|current| selection.skills.iter().any(|s| s == current))
    {
        return false;
    }
    let mut added = selection
        .skills
        .iter()
        .filter(|s| !agent.skills.iter().any(|current| current == *s));
    matches!((added.next(), added.next()), (Some(extra), None) if same_pin(extra, pin) && !extra.disabled)
}

/// The attaching card this call touches. Reads only in threads with skill
/// activity, and only for a turn that may update skill runs (an eligible
/// owner turn of the thread's own agent), so ordinary skill changes, and
/// automation or voice turns, never complete a chain.
pub async fn candidate(
    db: &Database,
    chat: &ChatAuthority,
    agent: &AssistantAgent,
    selection: &Selection,
) -> AppResult<Option<Chain>> {
    if !chat.skill_runs.skill_activity || !super::chat_eligible(chat) || agent.id != chat.agent_id {
        return Ok(None);
    }
    let Some(card) = db
        .collection::<AssistantSkillCard>(CARDS)
        .find_one(
            doc! {"user_id": &chat.user_id, "conversation_id": &chat.conversation_id,
            "agent_id": &agent.id, "status": "attaching"},
        )
        .await?
    else {
        return Ok(None);
    };
    if !selection
        .skills
        .iter()
        .any(|pin| pin.skill_id == card.skill.skill_id)
    {
        return Ok(None);
    }
    // An administrator can configure this skill after Add & start was
    // queued. Refresh the card before the model can copy the built-in pin
    // into the personal list as part of the obsolete attachment action.
    if cards::needs_builtins(agent, &card) {
        let view = super::pin_view(db, agent, true, None).await?;
        let state = super::pin_state(&view, &card.skill);
        if state != super::PinState::NotAttached {
            let reason = super::pin_outcome(&view, &card.skill).unwrap_or(CardOutcome::PinChanged);
            cards::persist_stale(db, &card, reason).await?;
            return Err(AppError::Conflict(
                "The skill card changed. Refresh it before starting.".into(),
            ));
        }
    }
    let exact = exact_selection(agent, selection, &card.skill);
    Ok(Some(Chain { card, exact }))
}

async fn attempt(
    db: &Database,
    card: &AssistantSkillCard,
    attempt: AttachAttempt,
) -> AppResult<()> {
    cards::transition(
        db,
        None,
        card,
        doc! {"attach_attempt": bson::to_bson(&attempt).unwrap_or(bson::Bson::Null)},
    )
    .await?;
    Ok(())
}

/// The call raised (or presented) an owner card instead of attaching.
pub async fn asked(
    db: &Database,
    chat: &ChatAuthority,
    chain: &Chain,
    refusal: &Value,
) -> AppResult<()> {
    if !chain.exact {
        return attempt(db, &chain.card, AttachAttempt::Mismatch).await;
    }
    let pending = refusal["error"] == "acknowledgement_required";
    let ack = match refusal["acknowledgement_id"].as_str().filter(|_| pending) {
        Some(id) => {
            db.collection::<AssistantAcknowledgement>(ACKS)
                .find_one(doc! {"_id": id, "user_id": &chat.user_id,
                "conversation_id": &chat.conversation_id, "status": "pending"})
                .await?
        }
        None => None,
    };
    let Some(ack) = ack else {
        return attempt(db, &chain.card, AttachAttempt::Failed).await;
    };
    cards::transition(
        db,
        None,
        &chain.card,
        doc! {
            "attach_acknowledgement_id": &ack.id,
            "attach_check_at": bson::DateTime::from_chrono(ack.expires_at),
            "attach_turn_id": chat.turn_id.as_deref(),
            "attach_attempt": "none",
        },
    )
    .await?;
    Ok(())
}

/// The call failed with an error other than the owner card.
pub async fn failed(db: &Database, chain: &Chain) -> AppResult<()> {
    attempt(
        db,
        &chain.card,
        if chain.exact {
            AttachAttempt::Failed
        } else {
            AttachAttempt::Mismatch
        },
    )
    .await
}

/// The call changed the agent's skills. When the selection was exact and the
/// card's exact pin is now attached and enabled, the run starts in this turn
/// (no second choice) and its summary is added to the tool result. In every
/// access mode a selection that was not exact never links the card and never
/// starts a run: the mismatch is recorded and the turn's settlement ends the
/// card with `attach_selection_mismatch`, or, when it attached another
/// version of the card's own skill, the card is stale (`pin_changed`).
pub async fn attached(
    db: &Database,
    chat: &ChatAuthority,
    chain: &Chain,
    skills: &[SkillReference],
) -> AppResult<Option<Value>> {
    let card = &chain.card;
    if !chain.exact {
        // Another version of the card's own skill is now attached: the card
        // can never start as suggested, so it is stale (never swapped).
        // Any other selection records the mismatch for settlement.
        if skills
            .iter()
            .any(|pin| pin.skill_id == card.skill.skill_id && !same_pin(pin, &card.skill))
        {
            cards::persist_stale(db, card, CardOutcome::PinChanged).await?;
        } else {
            attempt(db, card, AttachAttempt::Mismatch).await?;
        }
        return Ok(None);
    }
    let now_attached = skills
        .iter()
        .find(|pin| pin.skill_id == card.skill.skill_id);
    match now_attached {
        // Starting a run is a start: the flag and readiness are checked again.
        Some(pin)
            if same_pin(pin, &card.skill)
                && !pin.disabled
                && !super::available(db, &chat.user_id).await? =>
        {
            let mut session = db.client().start_session().await?;
            cards::exit_in_session(db, &mut session, card, CardOutcome::Unavailable).await?;
            Ok(None)
        }
        Some(pin) if same_pin(pin, &card.skill) && !pin.disabled => {
            let Some(turn_id) = chat.turn_id.as_deref() else {
                return Ok(None);
            };
            let run_id = uuid::Uuid::new_v4().to_string();
            match cards::start_now(db, chat, card, &run_id, turn_id, StartKind::AddAndStart).await?
            {
                Some(run) => Ok(Some(cards::started_result(
                    &run,
                    "The skill is attached and its run has started, as the owner chose with Add & start. Read its outline with skill_read (section outline) and follow it step by step. Every action still needs its normal confirmation.",
                ))),
                None => {
                    if let Some(current) =
                        cards::get(db, &card.user_id, &card.conversation_id, &card.id).await?
                        && current.status == CardStatus::Attaching
                    {
                        let mut session = db.client().start_session().await?;
                        cards::exit_in_session(db, &mut session, &current, CardOutcome::RunOpen)
                            .await?;
                    }
                    Ok(None)
                }
            }
        }
        Some(_) => {
            cards::persist_stale(db, card, CardOutcome::PinChanged).await?;
            Ok(None)
        }
        None => {
            attempt(db, card, AttachAttempt::Mismatch).await?;
            Ok(None)
        }
    }
}

/// The owner decided a card in this thread (decision transaction). A denied
/// Add & start card returns its skill card to `open`.
pub async fn decided_in_session(
    db: &Database,
    session: &mut ClientSession,
    target: &AssistantConversation,
    ack: &AssistantAcknowledgement,
    allow: bool,
) -> AppResult<()> {
    if allow || !target.skill_activity {
        return Ok(());
    }
    let card = db
        .collection::<AssistantSkillCard>(CARDS)
        .find_one(
            doc! {"user_id": &target.user_id, "conversation_id": &target.id,
            "status": "attaching", "attach_acknowledgement_id": &ack.id},
        )
        .session(&mut *session)
        .await?;
    if let Some(card) = card {
        cards::exit_in_session(db, session, &card, CardOutcome::AttachDeclined).await?;
    }
    Ok(())
}

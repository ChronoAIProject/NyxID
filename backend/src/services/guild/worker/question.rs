//! One explicit question on the held goal. Guild owns the wait and reoffer.
use super::super::{HOLDER_QUESTION_READINESS, PERSON_QUESTION_READINESS, routing::digest};
use super::*;
use crate::models::assistant_settings::AccessMode;
use guild_client::contract::{
    ask::{Answer, Ask, AskBody, AskState, CreateAsk},
    common::{Actor, Assignee},
    ids::{AskId, MemberId},
};

pub(super) async fn ready(db: &Database) -> AppResult<()> {
    if !registration::capability_ready(db, PERSON_QUESTION_READINESS).await? {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    Ok(())
}

pub(in crate::services::guild) async fn available(db: &Database, legacy: bool) -> AppResult<bool> {
    Ok(
        registration::capability_ready(db, PERSON_QUESTION_READINESS).await?
            && (legacy || registration::capability_ready(db, HOLDER_QUESTION_READINESS).await?),
    )
}

async fn live_member(
    directory: &Directory,
    workspace: &WorkspaceId,
    id: &MemberId,
) -> AppResult<bool> {
    Ok(directory
        .membership(workspace, |m| m.id == *id, false)
        .await
        .map_err(|_| AppError::Internal("Workspace membership unavailable".into()))?
        .is_some())
}

pub(in crate::services::guild) async fn originator(
    directory: &Directory,
    row: &Run,
) -> AppResult<Option<MemberId>> {
    if row.item != row.root || row.parent_hash.is_some() {
        return Ok(None);
    }
    let held = held(row)?;
    let item = remote::agent(row, directory)?
        .during(&held)
        .get_work_item(&held.workspace_id, &row.item)
        .await
        .map_err(|e| {
            directory.rejected(&e);
            invalid()
        })?;
    if item.workspace_id != held.workspace_id
        || item.id.as_str() != row.item
        || item.root_id != item.id
        || item.parent_id.is_some()
        || item.status != guild_client::contract::lifecycle::Status::Working
        || item.run_id.as_ref() != Some(&held.run_id)
        || item.fence != Some(held.fence)
        || !matches!(&item.assignee, Some(Assignee::Agent(id)) if id.as_str() == row.remote_id)
        || row.originator_hash.as_ref() != Some(&digest(item.originator.as_str()))
        || !live_member(directory, &held.workspace_id, &item.originator).await?
    {
        return Ok(None);
    }
    Ok(Some(item.originator))
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Request {
    appointed: bool,
    reviewed: bool,
    ask: CreateAsk,
}

pub(in crate::services::guild) async fn request(
    state: &AppState,
    row: &Run,
    person: MemberId,
    text: &str,
    appointed: bool,
    legacy: bool,
) -> AppResult<()> {
    let db = transaction_service::durable_database(&state.db);
    if !available(&db, legacy).await? {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    service_jobs::require_support(&db, row).await?;
    if row.originator_hash.as_ref() != Some(&digest(person.as_str())) {
        return Err(invalid());
    }
    let request = Request {
        appointed,
        reviewed: authorization::retrying(),
        ask: CreateAsk {
            to: Party::Member(person),
            text: text.into(),
            choices: vec![],
            escalate_after_seconds: None,
            extensions: Default::default(),
        },
    };
    let sealed = store::seal(state, row, "question", &request).await?;
    // Fence the turn and save the exact request together. A crash before
    // the pause can only repeat this send with the same idempotency key.
    let mut filter = store::live(&row.id, row.epoch, row.generation);
    filter.extend(
        doc! {"phase":"running","agent_id":&row.agent_id,"conversation_id":&row.conversation_id,
        "turn_id":&row.turn_id,"stop_check":null,"sealed":null,"card":null,"approved_call":null},
    );
    if jobs(&db)
        .update_one(
            filter,
            vec![
                doc! {"$set":{"reason":authorization::WAIT,"question_pending":true,
                "sealed":sealed,"card_at":"$$NOW","arguments_until":null,"due_at":"$lease_until"}},
                store::schedule(),
            ],
        )
        .await?
        .matched_count
        != 1
    {
        return Err(invalid());
    }
    if let Some(config) = &state.guild {
        let _ = config.wake.send(());
    }
    Ok(())
}

fn matches_question(row: &Run, ask: &Ask) -> bool {
    ask.work_item_id
        .as_ref()
        .is_some_and(|id| id.as_str() == row.item)
        && matches!(&ask.from, Actor::Agent(id) if id.as_str() == row.remote_id)
        && matches!(&ask.to, Party::Member(id) if row.originator_hash.as_ref() == Some(&digest(id.as_str())))
        && ask.escalated_from.is_none()
        && matches!(ask.body, AskBody::Question { .. })
}

pub(super) enum Dispatch {
    Sent(AskId),
    Refused,
    Deferred,
}

pub(super) async fn send(state: &AppState, db: &Database, row: &Run) -> AppResult<Dispatch> {
    ready(db).await?;
    let request: Request = store::open(state, row, "question").await?;
    let directory = Directory::connect(state).await.map_err(|_| invalid())?;
    let held = held(row)?;
    let holders = registration::capability_ready(db, HOLDER_QUESTION_READINESS).await?;
    let expected = request.appointed.then_some(row.remote_id.as_str());
    match remote::eligible_if(db, row, &directory, |info| {
        holders || info.coordinator.as_ref().map(|id| id.as_str()) == expected
    })
    .await?
    {
        remote::Eligibility::Ready => {}
        remote::Eligibility::Ineligible => return Ok(Dispatch::Refused),
        remote::Eligibility::Stopped => {
            remote::stop(state, db, row).await?;
            return Ok(Dispatch::Deferred);
        }
    }
    if originator(&directory, row)
        .await?
        .map(Party::Member)
        .as_ref()
        != Some(&request.ask.to)
    {
        return Ok(Dispatch::Refused);
    }
    let share = store::share(db, row).await?.ok_or_else(invalid)?;
    if !holders && share.tools != guild_share::Tools::ReadAndCreate {
        return Ok(Dispatch::Refused);
    }
    if !request.reviewed {
        let mode = match &share.organization {
            Some(consent) => consent.mode,
            None => {
                crate::services::assistant_acknowledgement_service::effective_mode_for_agent(
                    db,
                    &row.user_id,
                    &row.agent_id,
                )
                .await?
            }
        };
        if mode == AccessMode::AskEveryTime {
            return Ok(Dispatch::Refused);
        }
    }
    let mut filter = store::live(&row.id, row.epoch, row.generation);
    filter.extend(doc! {"reason":authorization::WAIT,"question_pending":true,"stop_check":null});
    if store::revoked(db, row).await? || jobs(db).find_one(filter).await?.is_none() {
        return Ok(Dispatch::Refused);
    }
    let item = WorkItemId::try_from(row.item.clone()).map_err(|_| invalid())?;
    match remote::agent(row, &directory)?
        .during(&held)
        .create_ask(
            &held.workspace_id,
            &item,
            &request.ask,
            &format!("person-{}", row.id),
        )
        .await
    {
        Ok(ask)
            if matches_question(row, &ask)
                && matches!(ask.state, AskState::Open | AskState::Answered)
                && ask.to == request.ask.to
                && matches!(&ask.body, AskBody::Question {text, ..} if text == &request.ask.text) =>
        {
            Ok(Dispatch::Sent(ask.id))
        }
        Err(e) => {
            if super::super::directory::stopped_conflict(&e) {
                remote::stop(state, db, row).await?;
            } else if remote::ends(&e) {
                turn::lost(db, row).await?;
            } else if let Some(wait) = remote::delay(&directory, &e) {
                defer(db, row, wait).await?;
            } else {
                return Ok(Dispatch::Refused);
            }
            Ok(Dispatch::Deferred)
        }
        Ok(_) => Ok(Dispatch::Refused),
    }
}

// Guild completes the wait inside pauseRun if the answer won the race.
pub(super) fn paused(item: &WorkItem, id: &str) -> bool {
    use guild_client::contract::lifecycle::Status;
    match (&item.status, &item.waiting_for) {
        (Status::Waiting, Some(WaitFor::Asks { ask_ids })) => {
            matches!(ask_ids.as_slice(), [ask] if ask.as_str() == id)
        }
        (Status::Queued, None) => true,
        _ => false,
    }
}

// Even a canceled ask can cause a reoffer. The checkpoint and an
// authenticated, exact answer are both required before thread admission.
pub(super) async fn answer(
    db: &Database,
    row: &Run,
    session: &remote::Session,
    id: &str,
) -> AppResult<Option<serde_json::Value>> {
    ready(db).await?;
    let id = AskId::try_from(id.to_owned()).map_err(|_| invalid())?;
    let workspace = &session.held.workspace_id;
    let ask = match session.client.get_ask(workspace, &id).await {
        Ok(ask) => ask,
        Err(e) if session.directory.retry_after(&e).is_some() => {
            return Err(AppError::Internal("Workspace answer unavailable".into()));
        }
        Err(_) => return Ok(None),
    };
    let Party::Member(person) = &ask.to else {
        return Ok(None);
    };
    if ask.id != id
        || !matches_question(row, &ask)
        || ask.state != AskState::Answered
        || ask.answered_by.as_ref() != Some(&ask.to)
        || !matches!(&ask.answer, Some(Answer::Question { text, .. }) if !text.trim().is_empty()
            && crate::services::assistant_team_service::workspace_credential(text).is_none())
        || !live_member(&session.directory, workspace, person).await?
    {
        return Ok(None);
    }
    Ok(input::answer(&ask))
}

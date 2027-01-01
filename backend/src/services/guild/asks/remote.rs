//! Keep both writes conditional, including when an ask moves away and back.
//! No fallback to an unconditional answer on older servers.
use super::*;
use guild_client::contract::{
    ask::{AnswerAsk, PassAsk, PassReason},
    common::Revision,
    error::ErrorCode,
};

fn code(reason: Reason) -> PassReason {
    match reason {
        Reason::Stopped => PassReason::AgentStopped,
        Reason::Limit => PassReason::LimitReached,
        Reason::Timeout => PassReason::TookTooLong,
        Reason::NoCredit => PassReason::NoCredit,
        Reason::NoModel => PassReason::NoModel,
        Reason::CannotJudge
        | Reason::NoCandidate
        | Reason::ReviewTooLarge
        | Reason::InvalidApproval(_) => PassReason::CannotJudge,
        Reason::NeedsApproval => PassReason::NeedsPerson,
        Reason::Other => PassReason::Other,
    }
}

pub(super) enum Outcome {
    Done,
    Refused,
    Stopped,
    Retry(Duration),
}

pub(super) async fn send(access: &Access, row: &Job, reply: Reply) -> AppResult<Outcome> {
    let revision = Revision(row.revision.try_into().map_err(|_| invalid())?);
    let agent = Party::Agent(access.agent.clone());
    let Reply {
        decision,
        usage,
        note,
    } = reply;
    let with_note = note.is_some();
    let reason = decision.as_ref().err().copied().map(code);
    let result = match decision {
        Ok(answer) => {
            let key = match row.refused_routes.len() {
                0 => row.id.clone(),
                n => format!("route-{n}-{}", row.id),
            };
            access
                .client
                .answer_ask_at(
                    &access.workspace,
                    &access.id,
                    revision,
                    &AnswerAsk { answer, usage },
                    &key,
                )
                .await
        }
        Err(why) => {
            let key = if with_note {
                format!("pass-note-{}", row.id)
            } else {
                format!("pass-{}", row.id)
            };
            access
                .client
                .pass_ask(
                    &access.workspace,
                    &access.id,
                    revision,
                    &PassAsk {
                        note,
                        reason: code(why),
                        usage,
                    },
                    &key,
                )
                .await
        }
    };
    let error = match result {
        Ok(ask) => {
            let accepted = if let Some(reason) = reason {
                ask.pass_reason == Some(reason)
                    && (ask.state == AskState::Canceled
                        || (ask.state == AskState::Open
                            && matches!(ask.to, Party::Member(_))
                            && ask.escalated_from.as_ref() == Some(&agent)))
            } else {
                ask.state == AskState::Answered && ask.answered_by.as_ref() == Some(&agent)
            };
            return if accepted
                && ask.id == access.id
                && ask.revision > revision
                && ask.work_item_id.as_ref().map(|id| id.as_str()) == row.item.as_deref()
            {
                Ok(Outcome::Done)
            } else {
                Err(invalid())
            };
        }
        Err(error) => error,
    };
    let retry = access.directory.retry_after(&error);
    if super::super::directory::stopped_conflict(&error) {
        return Ok(Outcome::Stopped);
    }
    // A server without passAsk replies 404. Its escalation timer still runs.
    if worker::denied(&error) || error.code() == Some(ErrorCode::AlreadyAnswered) {
        return Ok(Outcome::Done);
    }
    if error.code() == Some(ErrorCode::RevisionMismatch) {
        // Usage belongs only to the old revision. A new signed ask.created
        // owns any new turn, even when the addressee has not changed.
        access.open(row).await?;
        return Ok(Outcome::Done);
    }
    if with_note && error.code() == Some(ErrorCode::InvalidRequest) {
        return Ok(Outcome::Refused);
    }
    if reason.is_none()
        && let Some(code) = error.code()
        && matches!(
            code,
            ErrorCode::InvalidRequest | ErrorCode::NotIndependent | ErrorCode::InvalidState
        )
        && error
            .status()
            .is_some_and(|status| status.as_u16() == code.status())
    {
        return Ok(Outcome::Refused);
    }
    Ok(Outcome::Retry(
        retry.unwrap_or_default().max(limits::RETURN_RETRY),
    ))
}

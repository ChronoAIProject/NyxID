//! Only signed notifications and the single read after binding the returned
//! ID schedule reconciliation. No periodic lookup of open questions.
use super::*;
use access::Access;
use guild_client::contract::{
    ask::{Answer, Ask, AskState, PassReason},
    event::AskChanged,
    ids::AskId,
};

pub(in crate::services::guild) async fn signal(
    db: &Database,
    tx: &mut ClientSession,
    id: &Identity,
    ask: &AskChanged,
) -> AppResult<()> {
    let Actor::Agent(from) = &ask.from else {
        return Ok(());
    };
    let filter = doc! {"runtime_id":&id.runtime_id,"workspace_id":&id.workspace_id,"remote_id":from.as_str(),
    "ask_id":ask.id.as_str(),"phase":"linked","terminal":false,"revision":{"$lt":i64::try_from(ask.revision.0).map_err(|_|invalid())?}};
    links(db).update_one(filter,doc!{"$inc":{"signals":1_i64},"$set":{"check_answer":true},"$currentDate":{"due_at":true}}).session(tx).await?;
    Ok(())
}

async fn read(a: &Access, row: &Link) -> AppResult<Ask> {
    let id = AskId::try_from(row.ask_id.clone().ok_or_else(invalid)?).map_err(|_| invalid())?;
    let ask = a
        .client
        .get_ask(&a.workspace, &id)
        .await
        .map_err(|e| a.error(e))?;
    let edge = row.communication.as_ref().ok_or_else(invalid)?;
    if ask.id != id
        || !edge.question()
        || ask.from != Actor::Agent(a.creator.clone())
        || ask.work_item_id.as_ref().map(|v| v.as_str()) != edge.item()
    {
        return Err(invalid());
    }
    Ok(ask)
}

// Only project contract facts. A future reason says that the question
// moved, never why. Its note is separate, untrusted text.
pub(super) fn reason(reason: PassReason) -> Option<&'static str> {
    use PassReason::*;
    Some(match reason {
        NoCredit => "had no credit available",
        AgentStopped => "was unavailable for work",
        NoModel => "had no model available",
        LimitReached => "reached a limit",
        TookTooLong => "ran out of time",
        NeedsPerson => "needed a person to answer",
        CannotJudge => "could not judge the result",
        Other => "could not answer",
        NoAnswerInTime => "did not answer in time",
        Gone => "was no longer available",
        NoAccess => "did not have permission to answer",
        Disconnected => "was offline or had no working workspace connection",
        NotIndependent => "worked on the result and could not review it",
        NotCoordinator => "was no longer the coordinator",
        Unknown => return None,
    })
}

pub(super) fn movement(value: &mut Value, ask: &Ask) {
    if ask.escalated_from.is_none() && ask.pass_reason.is_none() && ask.pass_note.is_none() {
        return;
    }
    value["passed_on"] = json!(true);
    if let Some(code) = ask.pass_reason
        && let Some(why) = reason(code)
    {
        value["pass_reason"] = json!(code);
        value["previous_recipient"] = json!(why);
    }
    if let Some(note) = &ask.pass_note {
        value["pass_note"] = json!(goals::facts::text(note, 500));
    }
}

pub(super) struct Reply {
    pub data: Value,
    // Keep the authenticated party distinct from its untrusted display name.
    pub by: Option<Party>,
    // The model projection strips newlines. Keep the original for the transcript only.
    pub notice_text: Option<String>,
}

pub(super) async fn result(a: &Access, row: &Link) -> AppResult<Reply> {
    let ask = read(a, row).await?;
    if i64::try_from(ask.revision.0).ok() != Some(row.revision) {
        return Err(deferred());
    }
    let mut data = json!({"state":ask.state,"passed_on":false});
    movement(&mut data, &ask);
    let answer = match ask.answer {
        Some(Answer::Question { text, .. }) if ask.state == AskState::Answered => Some(text),
        None if matches!(ask.state, AskState::Canceled | AskState::Open) => None,
        _ => return Err(invalid()),
    };
    let name = match &ask.answered_by {
        Some(Party::Agent(id)) => Some(
            contacts::agent_label(a, id.as_str())
                .await
                .map(|p| p.name)
                .unwrap_or_else(|_| "Workspace agent".into()),
        ),
        Some(Party::Member(_)) => Some("Workspace member".into()),
        _ => None,
    };
    let projected = answer
        .as_deref()
        .map(|text| goals::facts::text(text, limits::MAX_SUMMARY_CHARS));
    data["from"] = json!(name);
    data["answer"] = json!(projected);
    if data["pass_reason"].is_string() {
        data["reason"] = data["pass_reason"].clone();
    }
    Ok(Reply {
        data,
        notice_text: answer.filter(|text| {
            text.chars().count() <= limits::MAX_SUMMARY_CHARS
                && team::workspace_credential(text).is_none()
        }),
        by: if ask.state == AskState::Answered {
            ask.answered_by
        } else {
            ask.escalated_from.or(ask.pass_reason.map(|_| ask.to))
        },
    })
}

pub(super) async fn refresh(
    state: &AppState,
    db: &Database,
    row: &Link,
) -> AppResult<Option<Duration>> {
    let thread = access::thread(db, row).await?;
    access::local_for(db, row, &thread, access::Usage::delivery(row)).await?;
    let a = Access::delivery(state, row, false).await?;
    if a.info.stopped.is_some() {
        return Err(deferred());
    }
    let ask = read(&a, row).await?;
    let revision = i64::try_from(ask.revision.0).map_err(|_| invalid())?;
    let final_answer = ask.state != AskState::Open;
    let edge = row.communication.as_ref().ok_or_else(invalid)?;
    let mut update =
        doc! {"$set":{"check_answer":false,"revision":revision,"terminal":final_answer}};
    let notify = ask.state != AskState::Unknown
        && revision > row.revision
        && (final_answer || ask.escalated_from.is_some())
        && !edge.waiting();
    if notify {
        let key = digest(&format!("{}:{}:{revision}", row.id, ask.id));
        let next = Delivery {
            item: edge.item().unwrap_or_default().to_owned(),
            event: key.clone(),
            receipt: key,
            kind: "answer".into(),
            ask: row.ask_id.clone(),
            guidance: None,
            revision: Some(revision),
            status: None,
            turn: None,
            queued: false,
            steering: false,
            boundary_only: false,
        };
        update.insert(
            "$push",
            doc! {"pending":bson::to_bson(&next).map_err(|_|invalid())?},
        );
    }
    // A newer push during the GET wins and re-arms the read on release.
    let mut filter = owned(row);
    filter.insert("signals", 0_i64);
    links(db).update_one(filter, update).await?;
    if let Some(config) = &state.guild {
        let _ = config.wake.send(());
    }
    Ok((notify || !row.pending.is_empty()).then_some(Duration::ZERO))
}

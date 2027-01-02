//! An owner decision wakes the paused item. Only a fresh claim can consume it.
use super::*;
pub(in crate::services::guild) mod arguments;
pub(crate) mod reviews;
use crate::models::assistant_acknowledgement::{
    AssistantAcknowledgement as Card, COLLECTION_NAME as ACKS,
};
use crate::services::{assistant_acknowledgement_service as acks, assistant_links::AssistantPage};
pub(crate) use arguments::model_note;
use mongodb::ClientSession;

pub(crate) const WAIT: &str = "authorization";

/// A signed reassignment/closure or withdrawal wakes an idle checkpoint
/// for cleanup. Do not replace the lease of a running settlement.
pub(in crate::services::guild) async fn invalidate(
    db: &Database,
    tx: &mut ClientSession,
    mut filter: Document,
) -> AppResult<()> {
    filter.extend(doc! {"reason":WAIT,"revoked":{"$ne":true}});
    jobs(db)
        .update_many(
            filter,
            vec![doc! {"$set":{
                "revoked":true,"pending_arguments":null,
                "phase":{"$cond":[{"$eq":["$phase","ended"]},"waiting","$phase"]},
                "due_at":"$$NOW"
            }}],
        )
        .session(tx)
        .await?;
    Ok(())
}

pub(super) async fn claim_refused(db: &Database, row: &Run) -> AppResult<()> {
    // An old, delayed offer must not invalidate a newer authorization.
    // Guild owns question waits. A refused offer is not an answer or cancellation.
    jobs(db)
        .update_many(
            doc! {
                "workspace_id":&row.workspace_id,"runtime_id":&row.runtime_id,"item":&row.item,
                "remote_id":&row.remote_id,"reason":WAIT,"sequence":{"$lt":row.sequence},
                "phase":{"$in":["waiting","ended"]},"question_id":null
            },
            doc! {"$set":{"revoked":true,"pending_arguments":null,"phase":"waiting"},"$currentDate":{"due_at":true}},
        )
        .await?;
    Ok(())
}

pub(super) async fn retire(db: &Database, row: &Run) -> AppResult<()> {
    turn::cleanup(db, row).await?;
    if !row.owner_kind.is_person() {
        reviews::retire(db, row).await?;
    }
    db.collection::<Card>(ACKS)
        .update_one(
            doc! {
                "_id":&row.card,"user_id":&row.user_id,"continuation_receipt_id":&row.id,
                "status":{"$in":["pending","allowed"]}
            },
            doc! {"$set":{"status":"expired","expiry_reason":"stale"}},
        )
        .await?;
    Ok(())
}

pub(crate) async fn request(
    db: &Database,
    tx: &mut ClientSession,
    chat: &acks::ChatAuthority,
    card: &mut Card,
) -> AppResult<()> {
    let Some(super::super::Authority::Worker(m)) = &chat.guild else {
        return Err(invalid());
    };
    let turn = chat.turn_id.as_deref().ok_or_else(invalid)?;
    if card.decider != "user"
        || card.creation_turn_id.as_deref() != Some(turn)
        || !registration::capability_ready(db, super::super::MODES_READINESS).await?
    {
        return Err(AppError::ApprovalUnsupported);
    }
    let (arguments, too_large) = arguments::save(db, &m.run_id, card).await?;
    // A worker can still be busy when the owner answers. Admission of
    // the continuation starts the short action window.
    card.expires_at = card.created_at + limits::RECEIPT_TTL;
    // The run and card commit together. The reason also fences all further
    // tool calls on this turn and prevents publication of a partial reply.
    let mut filter = turn::execution(m, &chat.user_id, &chat.conversation_id, turn);
    filter.extend(doc! {"agent_id":&chat.agent_id,"card":null});
    let mut run = jobs(db)
        .find_one_and_update(filter, doc! {"$set":{"card":&card.id,"reason":WAIT,
            "card_generation":m.share_generation,"pending_arguments":arguments,"arguments_until":DateTime::from_chrono(card.expires_at),
            "arguments_too_large":too_large,"pending_call":CALL.try_with(|c| c.identity.clone()).ok()},"$currentDate":{"card_at":true}})
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
    if run.owner_kind != m.owner_kind
        || store::share(db, &run).await?.is_none()
        || store::revoked(db, &run).await?
    {
        return Err(invalid());
    }
    service_jobs::require_support(db, &run).await?;
    if !run.owner_kind.is_person() {
        run.pending_call = CALL.try_with(|c| c.identity.clone()).ok();
        Box::pin(reviews::record(db, tx, &run, card)).await?;
    }
    card.continuation_receipt_id = Some(run.id);
    Ok(())
}

async fn reviewable(db: &Database, row: &Run) -> AppResult<bool> {
    let share = if row.owner_kind.is_person() {
        store::observed(db, row).await?
    } else {
        store::share(db, row).await?
    };
    Ok(share.is_some() && !store::revoked(db, row).await?)
}

pub(crate) async fn decide(
    db: &Database,
    tx: &mut ClientSession,
    thread: &AssistantConversation,
    card: &Card,
) -> AppResult<String> {
    let id = thread.guild_run_id.as_ref().ok_or_else(invalid)?;
    if card.continuation_receipt_id.as_ref() != Some(id)
        || card.api_key_id != thread.credential_api_key_id
    {
        return Err(invalid());
    }
    // A decision may win before pauseRun returns. Neither worker may
    // overwrite the other's wake or steal its in-flight lease.
    let row=jobs(db).find_one_and_update(doc!{
        "_id":id,"user_id":&card.user_id,"agent_id":&thread.agent_id,
        "conversation_id":&card.conversation_id,"turn_id":&card.creation_turn_id,
        "reason":WAIT,"card":&card.id,"answered":{"$ne":true},"revoked":{"$ne":true},
        "$or":[{"phase":"waiting"},{"$expr":{"$and":[{"$gt":["$remote_until","$$NOW"]},{"$gt":["$deadline","$$NOW"]}]}}],
        "phase":{"$in":["running","settled","finishing","waiting"]}
    },vec![doc!{"$set":{"answered":true,"pending_arguments":{"$cond":[card.status=="allowed","$pending_arguments",null]},"due_at":{"$cond":[{"$eq":["$phase","waiting"]},"$$NOW","$due_at"]}}}])
        .session(&mut *tx).await?.ok_or_else(invalid)?;
    if !reviewable(db, &row).await? {
        return Err(invalid());
    }
    Ok(id.clone())
}

pub(super) fn pause(state: &AppState, row: &Run, usage: Option<Usage>) -> AppResult<Pause> {
    if row.credit_wait && !row.owner_kind.is_person() && row.card.is_none() {
        return Ok(Pause {
            until: WaitFor::Authorization {
                reason: if row.credit_reason.as_deref() == Some("publication") {
                    "Waiting for the organization agent to be available."
                } else if row.credit_reason.as_deref() == Some("provider_retry") {
                    super::super::credit::Reason::Retry.text()
                } else {
                    super::super::credit::PUBLIC_WAIT
                }
                .into(),
                url: None,
            },
            continuation: Some(row.id.clone()),
            usage,
        });
    }
    row.card.as_ref().ok_or_else(invalid)?;
    Ok(Pause {
        until: WaitFor::Authorization {
            reason: if row.owner_kind.is_person() {
                "Waiting for you"
            } else {
                "Waiting for approval"
            }
            .into(),
            // The workspace may have other readers. The signed-in person's
            // approvals list resolves the private review link locally.
            url: Some(AssistantPage::Approvals.url(&state.config.frontend_url)),
        },
        continuation: Some(row.id.clone()),
        usage,
    })
}

pub(super) async fn parked(db: &Database, row: &Run) -> AppResult<()> {
    let mut filter = store::local(row);
    filter.extend(doc! {"phase":"finishing","reason":WAIT,"card":&row.card});
    let delay = if row.credit_reason.as_deref() == Some("provider_retry") {
        super::super::credit::delay(row.provider_attempt).as_millis() as i64
    } else if row.credit_wait {
        super::super::credit::RETRY.as_millis() as i64
    } else {
        limits::RECEIPT_TTL.num_milliseconds()
    };
    // The old turn is closed, so no further reservation can arrive.
    let watches = service_jobs::checkpoint(db, row).await?;
    let result=jobs(db).update_one(filter,vec![doc!{"$set":{
        "service_jobs":{"$cond":[watches.is_empty(),"$$REMOVE",{"$literal":&watches}]},
        "phase":"waiting","active":false,"lease_until":null,"sealed":null,
        "wait_signal":{"$cond":[!watches.is_empty(),{"$concat":["$workspace_id","/jobs/paused"]},
            {"$cond":[{"$eq":["$owner_kind","organization"]},"$workspace_id","$$REMOVE"]}]},
        "due_at":{"$cond":[{"$or":["$answered","$revoked","$credit_signal"]},"$$NOW",{"$cond":["$credit_wait",{"$add":["$$NOW",delay]},{"$ifNull":["$arguments_until",{"$add":["$$NOW",delay]}]}]}]}
    }}]).await?;
    if result.matched_count != 1 {
        return Err(invalid());
    }
    store::wake_next(db, row).await;
    Ok(())
}

fn card_filter(prior: &Run) -> AppResult<Document> {
    Ok(doc! {
        "_id":prior.card.as_ref().ok_or_else(invalid)?,
        "user_id":&prior.user_id,"conversation_id":&prior.conversation_id,
        "creation_turn_id":&prior.turn_id,"requester_agent_id":&prior.agent_id,
        "continuation_receipt_id":&prior.id,"decider":"user","decided_by":"user"
    })
}

/// This is a release of a remote wait, never a decision or a restart
/// authorization. The runtime still owns the fence after agent archival.
pub(super) async fn resume_lost(state: &AppState, db: &Database, row: &Run) -> AppResult<()> {
    let held = remote::held(row)?;
    let item = WorkItemId::try_from(row.item.clone()).map_err(|_| invalid())?;
    let directory = Directory::connect(state).await.map_err(|_| invalid())?;
    let key = format!("lost-{}", held.run_id);
    let request = Resume {
        run_id: Some(held.run_id),
        note: "The approval is no longer available.".into(),
    };
    let retry = match directory
        .client
        .resume_work_item(&held.workspace_id, &item, &request, &key)
        .await
    {
        Ok(work) if work.id == item && work.workspace_id == held.workspace_id => None,
        Ok(_) => return Err(invalid()),
        Err(error) if super::super::directory::stopped_conflict(&error) => Some(limits::SYNC_SWEEP),
        Err(error) => remote::delay(&directory, &error),
    };
    let set = if let Some(delay) = retry {
        doc! {"resume_due_at":DateTime::from_chrono(Utc::now()+chrono::TimeDelta::from_std(delay).map_err(|_|invalid())?)}
    } else {
        doc! {"resume_due_at":null,"expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL)}
    };
    jobs(db)
        .update_one(
            doc! {"_id":&row.id,"phase":"ended","epoch":row.epoch,"resume_due_at":{"$type":"date"}},
            doc! {"$set":set},
        )
        .await?;
    Ok(())
}

pub(super) async fn resume(state: &AppState, db: &Database, row: &Run) -> AppResult<()> {
    if row.question_id.is_some()
        || row.resume_sent
        || (!row.answered && !row.credit_wait)
        || (!row.credit_wait && row.arguments_until.is_some_and(|d| d <= DateTime::now()))
        || store::revoked(db, row).await?
    {
        return turn::lost(db, row).await;
    }
    if store::refreshing(db, row).await? {
        return defer(db, row, limits::SYNC_SWEEP).await;
    }
    if store::share(db, row).await?.is_none() {
        if store::pending(db, row).await? {
            let attempt = row.provider_attempt.unwrap_or(0).saturating_add(1);
            change(db, row, doc! {"provider_attempt":attempt}).await?;
            return defer(db, row, super::super::credit::delay(Some(attempt))).await;
        }
        return turn::lost(db, row).await;
    }
    if !registration::capability_ready(db, super::super::MODES_READINESS).await? {
        return defer(db, row, limits::SYNC_SWEEP).await;
    }
    if row.credit_wait {
        if row.owner_kind.is_person() || row.card.is_some() || row.answered {
            return Err(invalid());
        }
        // Clear the hint before reading. A racing commit sets it again.
        change(db, row, doc! {"credit_signal":false}).await?;
        if row.credit_reason.as_deref() != Some("publication")
            && !super::super::credit::ready(
                &state.billing,
                db,
                COLLECTION_NAME,
                &row.id,
                &row.user_id,
            )
            .await
            .unwrap_or(false)
        {
            if row.credit_reason.as_deref() == Some("provider_retry") {
                let attempt = row.provider_attempt.unwrap_or(0).saturating_add(1);
                change(db, row, doc! {"provider_attempt":attempt}).await?;
                return defer(db, row, super::super::credit::delay(Some(attempt))).await;
            }
            jobs(db).update_one(store::local(row),vec![doc!{"$set":{"lease_until":null,
                "due_at":{"$cond":["$credit_signal","$$NOW",{"$add":["$$NOW",super::super::credit::RETRY.as_millis() as i64]}]}
            }}]).await?;
            return Ok(());
        }
    }
    let directory = Directory::connect(state).await.map_err(|_| invalid())?;
    match remote::eligible(db, row, &directory).await? {
        remote::Eligibility::Stopped => return defer(db, row, limits::SYNC_SWEEP).await,
        remote::Eligibility::Ineligible => {
            if store::share(db, row).await?.is_none() && store::pending(db, row).await? {
                return defer(db, row, limits::SYNC_SWEEP).await;
            }
            return turn::lost(db, row).await;
        }
        remote::Eligibility::Ready => {}
    }
    service_jobs::require_support(db, row).await?;
    let held = remote::held(row)?;
    let item = WorkItemId::try_from(row.item.clone()).map_err(|_| invalid())?;
    let body = Resume {
        run_id: Some(held.run_id),
        note: if row.credit_reason.as_deref() == Some("publication") {
            "The organization agent is available.".into()
        } else if row.credit_reason.as_deref() == Some("provider_retry") {
            "Retrying after a temporary billing interruption.".into()
        } else if row.credit_wait {
            "Organization credit is available.".into()
        } else {
            "The request was reviewed.".into()
        },
    };
    store::owned(db, row).await?;
    match directory
        .client
        .resume_work_item(
            &held.workspace_id,
            &item,
            &body,
            &format!("decision-{}", row.id),
        )
        .await
    {
        Ok(work) if work.id == item && work.workspace_id == held.workspace_id => {}
        Err(error) => {
            if super::super::directory::stopped_conflict(&error) {
                return defer(db, row, limits::SYNC_SWEEP).await;
            }
            if let Some(wait) = remote::delay(&directory, &error) {
                return defer(db, row, wait).await;
            }
            if remote::ends(&error) {
                return turn::lost(db, row).await;
            }
            // A person can already have resumed the item. Only a matching
            // new claim with our checkpoint can still use the decision.
        }
        _ => return Err(invalid()),
    }
    // Keep the checkpoint and any child links until admission. No polling.
    change(
        db,
        row,
        doc! {"lease_until":null,"phase":"waiting",
        "due_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL),"resume_sent":true},
    )
    .await?;
    Ok(())
}

pub(super) async fn prepare(db: &Database, row: &Run, prior: &Run) -> AppResult<Run> {
    let credit = prior.credit_wait
        && prior.card.is_none()
        && !prior.answered
        && !prior.owner_kind.is_person();
    let question = prior.question_id.is_some()
        && prior.phase == "waiting"
        && !prior.credit_wait
        && !prior.answered
        && prior.card.is_none()
        && row.item == row.root
        && row.parent_hash.is_none()
        && row.originator_hash.is_some()
        && row.originator_hash == prior.originator_hash;
    let valid = (question || ((prior.answered || credit) && prior.question_id.is_none()))
        && prior.owner_kind == row.owner_kind
        && !prior.revoked
        && prior.reason.as_deref() == Some(WAIT)
        && prior.user_id == row.user_id
        && prior.runtime_id == row.runtime_id
        && prior.workspace_id == row.workspace_id
        && prior.item == row.item
        && prior.generation == row.generation
        && prior.agent_id == row.agent_id
        && prior.remote_id == row.remote_id
        && prior.root == row.root
        && row.checkpoint.as_ref() == Some(&prior.id);
    if !valid {
        return change(db, row, doc! {"reason":recovery::ACTIONS}).await;
    }
    // An older replica may have parked before recording the job IDs.
    if prior.owner_kind.is_person() && prior.phase == "waiting" {
        let watches = service_jobs::checkpoint(db, prior).await?;
        if watches != prior.service_jobs {
            jobs(db)
                .update_one(
                    doc! {"_id":&prior.id,"phase":"waiting","reason":WAIT,"revoked":{"$ne":true}},
                    doc! {"$set":{"service_jobs":watches}},
                )
                .await?;
        }
    }
    let mut fields = doc! {"conversation_id":&prior.conversation_id,"round":prior.round,
    "comment_heads":bson::to_bson(&prior.comment_heads).map_err(|_|invalid())?,
    "resumed_card":&prior.card,"credit_resume":credit};
    if row.owner_kind.is_person() && input::role_generation(prior) < input::role_generation(row) {
        fields.insert("role_generation", input::role_generation(prior));
    }
    if question {
        fields.insert(
            "resumed_question",
            prior.question_id.as_deref().ok_or_else(invalid)?,
        );
    }
    if credit && let Some(attempt) = prior.provider_attempt {
        fields.insert("provider_attempt", attempt);
    }
    change(db, row, fields).await
}

pub(super) async fn context(
    state: &AppState,
    db: &Database,
    row: &Run,
) -> AppResult<(String, Option<bson::Binary>)> {
    let warning = if !row.owner_kind.is_person()
        && db
            .collection::<Document>(crate::models::async_service_operation::COLLECTION_NAME)
            .find_one(
                doc! {"workspace_owner":&row.user_id,"conversation_id":&row.conversation_id,
                "state":{"$in":["cancelling","cancellation_review"]}},
            )
            .projection(doc! {"_id":1})
            .await?
            .is_some()
    {
        " A remote operation may still be running. Check its status before resubmitting. Never start it again while its status is unknown."
    } else {
        ""
    };
    if row.resumed_question.is_some() {
        return Ok((
            format!(
                "Continue this goal with the person's answer. No new permission was granted. Never repeat completed actions or uncertain submissions.{warning}"
            ),
            None,
        ));
    }
    if row.credit_resume {
        let mut sealed = None;
        let mut note = "The organization agent is available again. Continue this task from the last confirmed step. No new permission was granted. Never repeat completed actions.".to_owned();
        if let Some(prior) = jobs(db)
            .find_one(doc! {"_id":&row.checkpoint,"credit_wait":true,
            "conversation_id":&row.conversation_id,"revoked":{"$ne":true}})
            .await?
        {
            if prior.credit_reason.as_deref() == Some("publication") {
                note.push_str(" The agent’s permissions or settings were reviewed. A withdrawn request has no approval. Check current access before continuing.");
            }
            if prior.approved_call.is_some()
                && let Some(id) = &prior.resumed_card
                && let Some(card) = db
                    .collection::<Card>(ACKS)
                    .find_one(doc! {
                        "_id":id, "user_id":&row.user_id, "conversation_id":&row.conversation_id,
                        "kind":"action", "status":"allowed", "decided_by":"user",
                        "expires_at":{"$gt":DateTime::now()}
                    })
                    .await?
            {
                note.push(' ');
                note.push_str(&notice(&card, false));
                sealed = arguments::transfer(state, &prior, row, &card).await?;
            }
        }
        note.push_str(warning);
        return Ok((note, sealed));
    }
    let prior = jobs(db)
        .find_one(doc! {"_id":&row.checkpoint,"reason":WAIT,"answered":true,
        "card":&row.resumed_card,"conversation_id":&row.conversation_id,"revoked":{"$ne":true}})
        .await?
        .ok_or_else(invalid)?;
    let mut decision = db
        .collection::<Card>(ACKS)
        .find_one(card_filter(&prior)?)
        .await?
        .ok_or_else(invalid)?;
    if decision.status == "allowed" && decision.expires_at <= Utc::now() {
        decision.status = "expired".into();
    }
    let args = arguments::transfer(state, &prior, row, &decision).await?;
    Ok((notice(&decision, prior.arguments_too_large) + warning, args))
}

/// The server's own words about the paused call, its decision and the next
/// step. The agent trusts a decision only inside NyxID's marked turn context
/// and in the words of an ordinary chat, so this never joins the workspace text.
fn notice(decision: &Card, too_large: bool) -> String {
    let next = match (decision.status.as_str(), decision.kind.as_str()) {
        ("allowed", "action") if too_large => "The original call exceeded the 32 KiB storage limit. NyxID did not save it and retired that approval. Prepare a smaller call without an acknowledgement_id for a new card. Do not guess any missing details.".into(),
        ("allowed", "action") => format!(
            "Make the allowed call now, once, with exactly the same arguments and with acknowledgement_id set to {}, unless the task no longer needs it.",
            decision.id
        ),
        ("allowed", _) => {
            "Check that the allowed access is still available and continue under the normal permissions.".into()
        }
        _ => "Continue another way if possible.".into(),
    };
    format!(
        "This turn continues the same workspace task after it paused for the owner's decision. The paused request was not carried out before the decision.{}\n{next} Do not repeat actions that already finished.",
        if too_large && decision.status == "allowed" {
            String::new()
        } else {
            acks::decisions_note(std::slice::from_ref(decision))
        }
    )
}

// Consume the old checkpoint with admission. A failure rolls back both the
// thread binding and any movement of undelivered child results.
pub(super) async fn admit(
    db: &Database,
    tx: &mut ClientSession,
    row: &Run,
    conversation: &AssistantConversation,
    claim: &ClaimInput,
    turn: &str,
) -> AppResult<bool> {
    let arguments = claim.arguments.as_deref();
    let thread = &conversation.id;
    let credit = row.credit_resume && !row.owner_kind.is_person() && row.resumed_card.is_none();
    let mut filter = doc! {
        "_id":&row.checkpoint,"phase":{"$in":["ended","waiting"]},"reason":WAIT,
        "revoked":{"$ne":true},"card":&row.resumed_card,"user_id":&row.user_id,
        "generation":row.generation,"workspace_id":&row.workspace_id,"item":&row.item,"runtime_id":&row.runtime_id,
        "remote_id":&row.remote_id,"agent_id":&row.agent_id,"conversation_id":thread,"fence":{"$lt":row.fence}
    };
    if let Some(id) = &row.resumed_question {
        filter.extend(
            doc! {"phase":"waiting","question_id":id,"originator_hash":&row.originator_hash,
            "answered":{"$ne":true},"credit_wait":{"$ne":true},"root":&row.root,
            "approved_call":null},
        );
    } else if credit {
        filter.extend(doc!{"credit_wait":true,"owner_kind":"organization","answered":{"$ne":true},"root":&row.root});
    } else {
        filter.extend(doc! {"answered":true,"credit_wait":{"$ne":true}});
    }
    if claim.marker.service_results.is_some() {
        filter.extend(doc! {"phase":"waiting","active":false,"service_jobs.0":{"$exists":true}});
    }
    let prior=jobs(db).find_one_and_update(filter,doc!{"$unset":{"service_jobs":1},"$set":{"reason":"continued","phase":"ended","pending_arguments":null,"lease_until":null,"due_at":null,"credit_wait":false,"credit_need":null,
        "expires_at":DateTime::from_chrono(Utc::now()+limits::RECEIPT_TTL)}}).session(&mut *tx).await?.ok_or_else(invalid)?;
    let watches = Box::pin(service_jobs::take_over(
        db,
        tx,
        &prior,
        row,
        conversation,
        turn,
        claim.marker.service_results.as_deref(),
    ))
    .await?;
    let mut fresh = None;
    let mut until = None;
    let mut sealed = None;
    let mut reconfirm = prior.reconfirm_calls.clone();
    let mut receipt = None;
    let (refused, pending) = if row.resumed_question.is_some() {
        (prior.refused_calls, None)
    } else if credit {
        // A funding wake carries only an unused human decision. It
        // neither extends the deadline nor creates a refusal.
        let mut pending = None;
        if let Some(identity) = &prior.approved_call {
            receipt = reviews::carry(db, tx, &prior, &row.id, conversation, identity).await?;
            if receipt.is_some() {
                if prior.pending_arguments.is_some() != arguments.is_some() {
                    return Err(invalid());
                }
                sealed = arguments.cloned();
                until = prior.arguments_until;
                pending = Some(identity.clone());
            } else {
                reconfirm.push(identity.clone());
            }
        }
        (prior.refused_calls, pending)
    } else {
        let mut filter = card_filter(&prior)?;
        filter.insert("api_key_id", &conversation.credential_api_key_id);
        let cards = db.collection::<Card>(ACKS);
        let decision = cards
            .find_one(filter.clone())
            .session(&mut *tx)
            .await?
            .ok_or_else(invalid)?;
        let mut refused = prior.refused_calls;
        // A new pause supersedes an unused one-turn authorization. Consumed
        // actions have already cleared both fields and can be requested normally.
        if let Some(identity) = prior.approved_call {
            reconfirm.push(identity);
            cards.update_one(doc!{
            "_id":prior.resumed_card.as_ref().ok_or_else(invalid)?,
            "user_id":&prior.user_id,"conversation_id":thread,"kind":"action","status":"allowed"
        },doc!{"$set":{"status":"expired","expiry_reason":"stale"}}).session(&mut *tx).await?;
        }
        let now = Utc::now();
        let mut pending = None;
        if decision.status == "allowed" && decision.expires_at > now {
            if decision.kind == "action" && prior.arguments_too_large {
                filter.insert("status", "allowed");
                cards
                    .update_one(
                        filter,
                        doc! {"$set":{"status":"expired","expiry_reason":"stale"}},
                    )
                    .session(&mut *tx)
                    .await?;
                fresh = prior.pending_call;
            } else if decision.kind == "action" {
                if prior.pending_arguments.is_some() != arguments.is_some() {
                    return Err(invalid());
                }
                sealed = arguments.cloned();
                filter.extend(doc!{"status":"allowed","kind":"action","expires_at":{"$gt":DateTime::from_chrono(now)}});
                let expires =
                    DateTime::from_chrono(now + chrono::TimeDelta::seconds(acks::ACTION_SECONDS));
                let mut set = doc! {"expires_at":expires};
                // Keep only this exact reviewed action through key retirement.
                // Both updates are inside the admitting transaction.
                if !row.owner_kind.is_person() {
                    set.insert("api_key_id", &row.id);
                    set.insert("status", "binding");
                }
                if cards
                    .update_one(filter, doc! {"$set":set})
                    .session(&mut *tx)
                    .await?
                    .matched_count
                    != 1
                {
                    return Err(invalid());
                }
                until = Some(expires);
                pending = prior.pending_call;
                if pending.is_some() {
                    receipt = Some(prior.id.clone());
                }
            }
        } else if matches!(decision.status.as_str(), "denied" | "expired" | "allowed") {
            if let Some(identity) = prior.pending_call {
                if decision.status == "denied" {
                    refused.push(identity);
                } else if !reconfirm.contains(&identity) {
                    reconfirm.push(identity);
                }
            }
        } else {
            return Err(invalid());
        }
        (refused, pending)
    };
    let mut child_turns = prior.child_turns;
    if prior.has_children
        || prior.round > 0
        || prior.communication_revision > 0
        || !watches.is_empty()
    {
        child_turns.extend(prior.previous_turns);
        child_turns.push(prior.turn_id.ok_or_else(invalid)?);
    }
    reconfirm.retain(|call| pending.as_ref() != Some(call) && !refused.contains(call));
    let approved_generation = if credit {
        prior.approved_generation
    } else {
        prior.card_generation
    }
    .or(prior.record_generation)
    .unwrap_or(prior.generation);
    let mut fields = doc! {"approved_generation":approved_generation,"refused_calls":&refused,"approved_call":&pending,
    "approval_receipt":receipt,"reconfirm_calls":reconfirm,"child_turns":child_turns};
    if !prior.service_jobs.is_empty() {
        fields.extend(doc! {"service_jobs":watches,"wait_signal":&row.workspace_id});
    }
    fields.extend(doc!{"pending_arguments":sealed,"arguments_until":until,"fresh_card_call":fresh,"communication_revision":prior.communication_revision});
    if credit && pending.is_some() {
        fields.insert(
            "resumed_card",
            prior.resumed_card.as_ref().ok_or_else(invalid)?,
        );
    }
    if jobs(db)
        .update_one(
            store::live(&row.id, row.epoch, row.generation),
            doc! {"$set":fields},
        )
        .session(&mut *tx)
        .await?
        .matched_count
        != 1
    {
        return Err(invalid());
    }
    if prior.has_children || prior.round > 0 || prior.communication_revision > 0 {
        db.collection::<Document>(crate::models::guild_link::COLLECTION_NAME)
            .update_many(
                doc! {"parent.run":&prior.id,"user_id":&row.user_id,"workspace_id":&row.workspace_id,"conversation_id":thread},
                vec![doc! {"$set":{"parent.run":&row.id,
                "lease_until":{"$cond":[{"$eq":["$phase","linked"]},null,"$lease_until"]},
                "due_at":{"$cond":[{"$eq":["$check_answer",true]},"$$NOW","$due_at"]}}}],
            )
            .session(&mut *tx)
            .await?;
    }
    Ok(prior.has_children)
}

pub(crate) async fn consume(
    db: &Database,
    tx: &mut ClientSession,
    chat: &acks::ChatAuthority,
    id: &str,
) -> AppResult<()> {
    let Some(super::super::Authority::Worker(m)) = &chat.guild else {
        return Err(invalid());
    };
    let mut filter = turn::execution(
        m,
        &chat.user_id,
        &chat.conversation_id,
        chat.turn_id.as_deref().ok_or_else(invalid)?,
    );
    filter.extend(doc! {"resumed_card":id,"agent_id":&chat.agent_id});
    let run = jobs(db)
        .find_one_and_update(
            filter,
            doc! {"$set":{"resumed_card":null,"approved_call":null,"approval_receipt":null,"pending_arguments":null}},
        )
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
    if run.owner_kind != m.owner_kind
        || store::share(db, &run).await?.is_none()
        || store::revoked(db, &run).await?
    {
        return Err(invalid());
    }
    if !run.owner_kind.is_person() {
        Box::pin(reviews::consume(db, tx, &run, id)).await?;
    }
    Ok(())
}

/// The owner can review exactly this card, without reading work input, past
/// messages, tool results or the execution key.
pub(crate) async fn review(
    db: &Database,
    thread: &AssistantConversation,
    id: &str,
) -> AppResult<Option<Card>> {
    Ok(review_request(db, thread, id, None)
        .await?
        .map(|(card, _)| card))
}

pub(crate) async fn review_request(
    db: &Database,
    thread: &AssistantConversation,
    id: &str,
    state: Option<&AppState>,
) -> AppResult<Option<(Card, Option<serde_json::Value>)>> {
    if thread.guild_run_id.is_none() {
        return Ok(None);
    }
    let Some(card) = db
        .collection::<Card>(ACKS)
        .find_one(doc! {
            "_id":id,"user_id":&thread.user_id,"conversation_id":&thread.id,
            "requester_agent_id":&thread.agent_id,"decider":"user"
        })
        .await?
    else {
        return Ok(None);
    };
    let Some(receipt) = &card.continuation_receipt_id else {
        return Ok(None);
    };
    let mut filter = doc! {
        "_id":receipt,"user_id":&thread.user_id,"agent_id":&thread.agent_id,
        "conversation_id":&thread.id,"card":id,"turn_id":&card.creation_turn_id
    };
    // History proves the decision against its original receipt. It never
    // authorizes a new decision or exposes the worker's transcript.
    if card.decided_by.as_deref() == Some("user")
        && matches!(
            card.status.as_str(),
            "allowed" | "used" | "denied" | "expired"
        )
    {
        filter.insert("answered", true);
        return Ok(jobs(db)
            .clone_with_type::<Document>()
            .find_one(filter)
            .projection(doc! {"_id":1})
            .await?
            .map(|_| (card, None)));
    }
    if card.status != "pending"
        || thread.guild_run_id.as_ref() != Some(receipt)
        || card.api_key_id != thread.credential_api_key_id
    {
        return Ok(None);
    }
    filter.extend(doc! {"reason":WAIT,"revoked":{"$ne":true}});
    let Some(row) = jobs(db).find_one(filter).await? else {
        return Ok(None);
    };
    if !reviewable(db, &row).await? {
        return Ok(None);
    }
    // Only this still-live owner's private review can see the exact callable
    // arguments. Reuse the authenticated envelope and the organization scrubber.
    let request = if let Some(state) = state
        && row.owner_kind.is_person()
        && card.kind == "action"
        && card.expires_at > chrono::Utc::now()
        && !row.answered
        && let Some(call) =
            Box::pin(arguments::request_data(&state.encryption_keys, &row, id)).await?
        && call["arguments"].is_object()
        && reviews::reviewable(&call)
    {
        Some(call["arguments"].clone())
    } else {
        None
    };
    Ok(Some((card, request)))
}

// A call's digest is descriptive only. The card, checkpoint, share and
// dispatch fences are all in storage. Direct and wrapped calls use the
// same identity, excluding the one-use handle.
pub(crate) struct Call {
    identity: String,
    retry: bool,
    fresh: bool,
    selection_generation: Option<i64>,
    arguments: Option<Arc<arguments::Arguments>>,
    request: Option<(AppState, serde_json::Value)>,
    proof: Option<crate::models::guild_review::Decision>,
}

tokio::task_local! {
    pub(crate) static CALL: Call;
}

pub(crate) fn retrying() -> bool {
    CALL.try_with(|c| c.retry).unwrap_or(false)
}

pub(in crate::services::guild) fn selection_generation() -> Option<i64> {
    CALL.try_with(|c| c.selection_generation.filter(|_| c.retry))
        .ok()
        .flatten()
}

pub(crate) fn needs_card() -> bool {
    CALL.try_with(|c| c.retry || c.fresh).unwrap_or(false)
}

/// Only a refused request or an outstanding decision constrains the call.
/// Normal repeats use the same gates as chat and never write the run.
pub(crate) async fn dispatch(
    db: &Database,
    chat: &acks::ChatAuthority,
    identity: String,
    card: Option<&str>,
) -> AppResult<Call> {
    let Some(super::super::Authority::Worker(m)) = &chat.guild else {
        return Err(invalid());
    };
    let mut filter = turn::execution(
        m,
        &chat.user_id,
        &chat.conversation_id,
        chat.turn_id.as_deref().ok_or_else(invalid)?,
    );
    filter.extend(doc! {"agent_id":&chat.agent_id,"refused_calls":{"$ne":&identity}});
    let refused = || {
        AppError::Conflict(
            "This workspace request was declined, expired or needs its original approval.".into(),
        )
    };
    let row = jobs(db)
        .clone_with_type::<Document>()
        .find_one(filter)
        .projection(
            doc! {"approved_generation":1,"approved_call":1,"resumed_card":1,"fresh_card_call":1,"reconfirm_calls":1},
        )
        .await?
        .ok_or_else(refused)?;
    let mut retry = row.get_str("approved_call").ok() == Some(identity.as_str());
    let mut reconfirm = row
        .get_array("reconfirm_calls")
        .is_ok_and(|ids| ids.iter().any(|id| id.as_str() == Some(&identity)));
    if retry {
        let id = row.get_str("resumed_card").map_err(|_| refused())?;
        if card.is_some_and(|card| card != id) {
            return Err(refused());
        }
        if db
            .collection::<Document>(ACKS)
            .find_one(doc! {
                "_id":id,"user_id":&chat.user_id,"conversation_id":&chat.conversation_id,
                "api_key_id":&chat.api_key_id,"status":"allowed","decided_by":"user",
                "kind":"action","expires_at":{"$gt":DateTime::now()}
            })
            .projection(doc! {"_id":1})
            .await?
            .is_none()
        {
            // A stale handle never authorizes the action. A fresh request
            // without it must go through a new confirmation, even in Full access.
            arguments::forget(db, &m.run_id, id).await?;
            retry = false;
            reconfirm = true;
        } else if card.is_none() {
            return Err(AppError::Conflict(format!(
                "A reviewer approved this exact call. It was not sent. Repeat it once with the same arguments and acknowledgement_id {id}."
            )));
        }
    }
    if reconfirm && card.is_some() {
        return Err(AppError::Conflict(
            "This approval expired. Request the action again without the old acknowledgement_id."
                .into(),
        ));
    }
    Ok(Call {
        selection_generation: row.get_i64("approved_generation").ok(),
        retry,
        fresh: reconfirm || row.get_str("fresh_card_call").ok() == Some(identity.as_str()),
        arguments: None,
        identity,
        request: None,
        proof: None,
    })
}

/// Derive the source turn only through committed worker takeovers. The
/// ordinary dispatch and consume paths still fence every operation.
pub(crate) async fn program_source(
    db: &Database,
    chat: &acks::ChatAuthority,
) -> AppResult<Option<(String, String)>> {
    let Some(super::super::Authority::Worker(m)) = &chat.guild else {
        return Ok(None);
    };
    let mut filter = turn::execution(
        m,
        &chat.user_id,
        &chat.conversation_id,
        chat.turn_id.as_deref().ok_or_else(invalid)?,
    );
    filter.insert("agent_id", &chat.agent_id);
    let mut row = jobs(db).find_one(filter).await?.ok_or_else(invalid)?;
    while let Some(prior) = &row.checkpoint {
        let previous = jobs(db)
            .find_one(doc! {"_id":prior,"user_id":&row.user_id,
                "agent_id":&row.agent_id,"conversation_id":&chat.conversation_id,
                "workspace_id":&row.workspace_id,"root":&row.root,"item":&row.item,
                "runtime_id":&row.runtime_id,"remote_id":&row.remote_id,
                "generation":m.share_generation,"phase":"ended","reason":"continued",
                "revoked":{"$ne":true},"fence":{"$lt":row.fence.ok_or_else(invalid)?}
            })
            .await?
            .ok_or_else(invalid)?;
        if previous.owner_kind != m.owner_kind {
            return Err(invalid());
        }
        row = previous;
    }
    Ok(Some((row.id, row.turn_id.ok_or_else(invalid)?)))
}

pub(crate) async fn program_card(
    db: &Database,
    chat: &acks::ChatAuthority,
) -> AppResult<Option<String>> {
    let Some(super::super::Authority::Worker(m)) = &chat.guild else {
        return Ok(None);
    };
    let row = jobs(db)
        .find_one(doc! {"_id":&m.run_id,"epoch":m.worker_epoch,
        "user_id":&chat.user_id,"agent_id":&chat.agent_id,"conversation_id":&chat.conversation_id,
        "turn_id":&chat.turn_id,"revoked":{"$ne":true}})
        .await?
        .ok_or_else(invalid)?;
    for id in [row.card, row.resumed_card].into_iter().flatten() {
        if db
            .collection::<Document>(ACKS)
            .find_one(doc! {
                "_id": &id, "user_id": &chat.user_id, "conversation_id": &chat.conversation_id,
                "$expr":{"$gt":["$expires_at","$$NOW"]},
                "$or":[{"status":"pending"},{"status":"allowed","kind":"action"}]
            })
            .projection(doc! {"_id":1})
            .await?
            .is_some()
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

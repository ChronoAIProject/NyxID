use super::*;
use crate::services::{erasure_admission, key_service};
use mongodb::ClientSession;

pub(crate) async fn admit(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    agent: &str,
    claim: &ClaimInput,
    conversation: &AssistantConversation,
    turn: &str,
) -> AppResult<bool> {
    let thread = &conversation.id;
    let m = &claim.marker;
    let mut filter = store::live(&m.run_id, m.worker_epoch, m.share_generation);
    filter.extend(doc! {"agent_id":agent,"user_id":owner,"stop_check":null});
    let mut update = doc! {"$set":{"phase":"running","turn_generation":m.share_generation,"conversation_id":thread,"turn_id":turn,"sealed":null,
    "comment_heads":bson::to_bson(&claim.comment_heads).map_err(|_|invalid())?,
    "child_receipts":bson::to_bson(&claim.directed).map_err(|_|invalid())?,"delivered":&claim.guidance,"inputs":&claim.events,"round":m.round,"has_children":false,"response_started":null}};
    if let Some(prior) = &claim.checkpoint {
        filter.extend(
            doc! {"phase":"held","turn_id":null,"conversation_id":thread,"checkpoint":prior,
            "round":m.round,"$or":[{"resumed_card":{"$type":"string"}},{"credit_resume":true},{"resumed_question":{"$type":"string"}}]},
        );
        let next = jobs(db)
            .find_one(filter.clone())
            .session(&mut *tx)
            .await?
            .ok_or_else(invalid)?;
        update
            .get_document_mut("$set")
            .map_err(|_| invalid())?
            .insert("continuation", !next.credit_resume);
        let children = Box::pin(authorization::admit(
            db,
            tx,
            &next,
            conversation,
            claim,
            turn,
        ))
        .await?;
        update
            .get_document_mut("$set")
            .map_err(|_| invalid())?
            .insert("has_children", children);
        update.insert("$currentDate", doc! {"admitted_at":true});
    } else if m.round == 0 {
        filter.extend(doc! {"phase":"held","turn_id":null});
        update.insert("$currentDate", doc! {"admitted_at":true});
    } else if claim.correction() {
        filter.extend(
            doc! {"phase":"settled","conversation_id":thread,"round":m.round-1,
            "has_children":{"$ne":true},"sealed":{"$type":"binData"},
            "$or":[{"tool_check_round":m.round},
                   {"expects_values":true,"value_attempt":{"$gte":1,"$lte":values::MAX_CORRECTIONS}},
                   {"expects_values":false,"value_attempt":1}]},
        );
        let prior = jobs(db)
            .find_one(filter.clone())
            .session(&mut *tx)
            .await?
            .ok_or_else(invalid)?;
        update.insert(
            "$push",
            doc! {"previous_turns":prior.turn_id.ok_or_else(invalid)?},
        );
    } else if (1..=limits::SYNTHESIS_ROUNDS).contains(&m.round) {
        filter.extend(
            doc! {"phase":"settled","has_children":true,"round":m.round-1,"conversation_id":thread},
        );
        let prior = jobs(db)
            .find_one(filter.clone())
            .session(&mut *tx)
            .await?
            .ok_or_else(invalid)?;
        // A part from a prior round may have rejoined after the batch read.
        if prior.communication_revision != claim.communication_revision {
            return Err(AppError::AssistantTurnActive);
        }
        let marker = store::admit_synthesis(db, tx, &prior).await?;
        if let Some(results) = &m.service_results {
            if prior.service_jobs.is_empty() || !prior.owner_kind.is_person() {
                return Err(invalid());
            }
            let remaining = Box::pin(service_jobs::bind(
                db,
                tx,
                &prior,
                conversation,
                turn,
                results,
                &prior.id,
            ))
            .await?;
            update
                .get_document_mut("$set")
                .map_err(|_| invalid())?
                .extend(doc! {"service_jobs":remaining,"wait_signal":&prior.workspace_id});
        }
        let mut unset = doc! {"synthesis_wait":1};
        if let Some(marker) = marker {
            update
                .get_document_mut("$set")
                .map_err(|_| invalid())?
                .insert("parked", marker);
        } else {
            unset.insert("parked", 1);
        }
        update.insert("$unset", unset);
        if claim.children.iter().any(requester::Batch::carried) {
            update
                .get_document_mut("$set")
                .map_err(|_| invalid())?
                .insert("has_children", true);
            // Older workers also look up links by child_turns after a handoff.
            update.insert(
                "$addToSet",
                doc! {"child_turns":prior.turn_id.as_deref().ok_or_else(invalid)?},
            );
        }
        let delivered = requester::consume(db, tx, &prior, &claim.children).await?;
        if !prior.owner_kind.is_person()
            && (prior.delivery_deadline.is_some() || prior.delivery_wait_at.is_some())
            && claim.children.iter().any(requester::Batch::verified_end)
        {
            if prior.delivery_deadline.is_none()
                && let Some(first) = prior.delivery_wait_at
            {
                update
                    .get_document_mut("$set")
                    .map_err(|_| invalid())?
                    .insert(
                        "delivery_deadline",
                        DateTime::from_chrono(first.to_chrono() + limits::CHILD_WAIT),
                    );
            }
            update.insert("$currentDate", doc! {"delivery_wait_at":true});
        }
        let receipts = bson::to_bson(&delivered).map_err(|_| invalid())?;
        update
            .get_document_mut("$set")
            .map_err(|_| invalid())?
            .extend(doc! {"child_receipts":receipts,
                "deadline":DateTime::from_chrono(Utc::now()+chrono::TimeDelta::minutes(limits::RUN_MINUTES.into()))});
        update.insert(
            "$push",
            doc! {"previous_turns":prior.turn_id.ok_or_else(invalid)?},
        );
    } else {
        return Err(invalid());
    }
    erasure_admission::fence_in_session(db, owner, tx).await?;
    let row = jobs(db)
        .find_one_and_update(filter, update)
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
    if row.owner_kind != m.owner_kind {
        return Err(invalid());
    }
    if (m.round == 0 && claim.checkpoint.is_none() && row.repeats == 0) || row.credit_resume {
        // Check the committed count, not an earlier estimate that included
        // parallel reservations which could still be refused.
        use super::super::capacity::Budget;
        Budget::Work
            .windows(
                db,
                tx,
                owner,
                row.owner_kind,
                Some((&row.workspace_id, &row.root)),
            )
            .await?
            .notify(db, tx)
            .await?;
    }
    let share = store::share(db, &row).await?.ok_or_else(invalid)?;
    // Serialize against withdrawal and a connection change, including
    // one which races the external directory check.
    if db
        .collection::<Share>(guild_share::COLLECTION_NAME)
        .update_one(
            store::share_filter(&row),
            doc! {"$inc":{"work_revision":1_i64}},
        )
        .session(tx)
        .await?
        .matched_count
        != 1
    {
        return Err(invalid());
    }
    Ok(m.round == 0 && share.show_model)
}

// The run and share were already written by admit in this transaction.
// Pin the resolved default before any provider can use the new key.
pub(crate) async fn bind_organization_route(
    db: &Database,
    tx: &mut ClientSession,
    claim: &ClaimInput,
    agent: &crate::models::assistant_agent::AssistantAgent,
    route: &guild_share::ModelRoute,
) -> AppResult<()> {
    use super::super::organization::model;
    let m = &claim.marker;
    let run = jobs(db)
        .find_one(store::live(&m.run_id, m.worker_epoch, m.share_generation))
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
    let shares = db.collection::<Share>(guild_share::COLLECTION_NAME);
    let share = shares
        .find_one(store::share_filter(&run))
        .session(&mut *tx)
        .await?
        .ok_or_else(invalid)?;
    let previous = share
        .organization
        .as_ref()
        .and_then(|c| c.model_route.as_ref())
        .ok_or_else(invalid)?;
    if !model::matches_choice(model::automatic(agent), Some(previous), Some(route)) {
        return Err(AppError::AssistantModelAuthorityChanged);
    }
    if previous != route {
        model::audit_change(db, tx, &share, previous, route).await?;
        shares.update_one(doc!{"_id":&share.id},doc!{"$set":{"organization.model_route":bson::to_document(route).map_err(|_|invalid())?}})
            .session(tx).await?;
    }
    Ok(())
}

// Still inside first admission, after policy has resolved the turn. A
// displaced selection ran on Auto, so never expose its fallback route.
pub(crate) async fn bind_model(
    db: &Database,
    tx: &mut ClientSession,
    conversation: &AssistantConversation,
    claim: &ClaimInput,
    automatic: bool,
) -> AppResult<()> {
    let choice = if automatic
        || conversation
            .model_choice
            .as_deref()
            .is_some_and(|id| id != conversation.model)
    {
        crate::services::assistant_model_policy::AUTO
    } else {
        conversation.model.as_str()
    };
    if let Some(label) =
        super::super::card::model(db, &conversation.user_id, &conversation.model, Some(choice))
            .await
    {
        jobs(db)
            .update_one(
                doc! {"_id":&claim.marker.run_id},
                doc! {"$set":{"model_label":label}},
            )
            .session(tx)
            .await?;
    }
    Ok(())
}

pub(super) fn execution(m: &Execution, owner: &str, thread: &str, turn: &str) -> Document {
    let mut filter = store::live(&m.run_id, m.worker_epoch, m.share_generation);
    if m.owner_kind.is_person() {
        filter.remove("generation");
        filter.insert("$or",vec![doc!{"generation":m.share_generation},doc!{"turn_generation":m.share_generation,"generation":{"$gt":m.share_generation},"owner_kind":{"$ne":"organization"}}]);
    }
    filter.extend(doc! {"user_id":owner,"phase":"running","conversation_id":thread,"turn_id":turn});
    filter
}

pub(crate) async fn authorize(
    db: &Database,
    m: &Execution,
    owner: &str,
    thread: &str,
    turn: &str,
) -> AppResult<()> {
    authorized_share(db, m, owner, thread, turn)
        .await
        .map(|_| ())
}

async fn authorized_share(
    db: &Database,
    m: &Execution,
    owner: &str,
    thread: &str,
    turn: &str,
) -> AppResult<Share> {
    let row = jobs(db)
        .find_one(execution(m, owner, thread, turn))
        .await?
        .ok_or_else(invalid)?;
    if row.owner_kind != m.owner_kind {
        return Err(invalid());
    }
    let share = store::share(db, &row).await?.ok_or_else(invalid)?;
    if store::revoked(db, &row).await? {
        return Err(invalid());
    }
    if db
        .collection::<Document>(assistant_conversation::COLLECTION_NAME)
        .find_one(
            doc! {"_id":thread,"user_id":owner,"agent_id":&row.agent_id,"guild_run_id":&row.id,
            "active_turn.turn_id":turn,"active_turn.stop_requested":false,
            "active_turn.guild.worker_epoch":m.worker_epoch,"active_turn.guild.run_id":&row.id},
        )
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Err(invalid());
    }
    Ok(share)
}

pub(in crate::services::guild) async fn execution_share(
    db: &Database,
    row: &AssistantConversation,
    requested: Option<&WorkspaceId>,
) -> AppResult<Share> {
    let turn = engine::live_turn(row, Utc::now())
        .filter(|t| !t.stop_requested)
        .ok_or_else(invalid)?;
    let m = turn
        .guild
        .as_ref()
        .filter(|m| Some(&m.run_id) == row.guild_run_id.as_ref())
        .ok_or_else(invalid)?;
    let share = authorized_share(db, m, &row.user_id, &row.id, &turn.turn_id).await?;
    if row.agent_id.as_ref() != Some(&share.agent_id)
        || requested.is_some_and(|ws| ws.as_str() != share.workspace_id)
    {
        return Err(invalid());
    }
    Ok(share)
}

pub(super) async fn pause_publication(db: &Database, row: &Run) -> AppResult<()> {
    let mut filter = store::local(row);
    filter.extend(doc! {"owner_kind":"organization","phase":"running","reason":null,"card":null,"revoked":{"$ne":true}});
    jobs(db)
        .update_one(
            filter,
            doc! {"$set":{"reason":authorization::WAIT,"credit_wait":true,
            "credit_reason":"publication","credit_signal":true}},
        )
        .await?;
    Ok(())
}

// The stop watcher may observe only the already admitted turn. Keep every
// credential, steering and tool lookup on the active-only path.
pub(crate) async fn watch(
    db: &Database,
    thread: &AssistantConversation,
    turn: &str,
) -> AppResult<AssistantConversation> {
    let m = thread
        .active_turn
        .as_ref()
        .and_then(|t| t.guild.as_ref())
        .ok_or_else(invalid)?;
    let row = jobs(db)
        .find_one(execution(m, &thread.user_id, &thread.id, turn))
        .await?
        .ok_or_else(invalid)?;
    if row.owner_kind != m.owner_kind || store::revoked(db, &row).await? {
        return Err(invalid());
    }
    if store::observed(db, &row).await?.is_none() {
        // The watcher can see a model outage before the worker does.
        if store::pending(db, &row).await? {
            pause_publication(db, &row).await?;
        }
        return Err(invalid());
    }
    db.collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc!{"_id":&thread.id,"user_id":&row.user_id,"agent_id":&row.agent_id,"guild_run_id":&row.id,
            "active_turn.turn_id":turn,"active_turn.guild.worker_epoch":row.epoch,"active_turn.guild.run_id":&row.id,
            "active_turn.guild.share_generation":row.generation})
        .await?.ok_or_else(invalid)
}

pub(crate) async fn check_turn(db: &Database, row: &AssistantConversation) -> AppResult<()> {
    if super::super::execution_thread(row) {
        return execution_share(db, row, None).await.map(|_| ());
    }
    engine::live_turn(row, Utc::now())
        .filter(|t| !t.stop_requested)
        .ok_or_else(invalid)?;
    Box::pin(super::super::requester::check_turn(db, row)).await
}

/// The model has accepted the input only after response.created. Wake the
/// exact worker, including for a stream which also finishes in that frame.
pub(crate) async fn response_started(db: &Database, row: &AssistantConversation) -> AppResult<()> {
    let turn = row.active_turn.as_ref().ok_or_else(invalid)?;
    let m = turn.guild.as_ref().ok_or_else(invalid)?;
    let filter = execution(m, &row.user_id, &row.id, &turn.turn_id);
    if jobs(db)
        .update_one(filter, doc! {"$currentDate":{"response_started":true}})
        .await?
        .matched_count
        != 1
    {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) async fn settled(
    db: &Database,
    tx: &mut ClientSession,
    thread: &AssistantConversation,
    result: &engine::TurnResult,
) -> AppResult<bool> {
    let turn = thread.active_turn.as_ref().ok_or_else(invalid)?;
    let m = turn.guild.as_ref().ok_or_else(invalid)?;
    // Record this before settlement turns unfinished calls into errors.
    // A transfer may have rotated the lease. This is only evidence about
    // the original turn and grants no authority under the new epoch.
    if !m.owner_kind.is_person()
        && turn.workspace_actions.as_ref().map_or_else(
            || !turn.activities.iter().any(|a| a.status == "running"),
            Vec::is_empty,
        )
    {
        jobs(db)
            .update_one(
                doc! {"_id":&m.run_id,"owner_kind":"organization","user_id":&thread.user_id,
                "conversation_id":&thread.id,"turn_id":&turn.turn_id,"phase":"running",
                "reason":authorization::WAIT,"credit_reason":"publication"},
                doc! {"$set":{"actions_settled_for":&turn.turn_id}},
            )
            .session(&mut *tx)
            .await?;
    }
    // A card fences dispatch immediately, but the originating response
    // may finish normally and keep its model session for continuation.
    let mut filter = execution(m, &thread.user_id, &thread.id, &turn.turn_id);
    filter.insert("reason", doc! {"$in":[null,authorization::WAIT]});
    let waiting = doc! {"$and":["$has_children",{"$not":["$reason"]}]};
    let current = jobs(db)
        .find_one_and_update(filter, vec![doc! {"$set":{"phase":"settled",
        "parked":{"$cond":[&waiting,"$_id","$parked"]},
        "deadline":{"$cond":[waiting,
            {"$add":["$$NOW",limits::CHILD_WAIT.num_milliseconds()]},"$deadline"]},
        "due_at":"$lease_until",
        "pending_arguments":{"$cond":[{"$eq":["$reason",authorization::WAIT]},"$pending_arguments",null]}}}, store::schedule()])
        .session(&mut *tx)
        .await?;
    let Some(row) = current else { return Ok(false) };
    Box::pin(service_jobs::settle(db, tx, &row, thread, result)).await?;
    if !row.owner_kind.is_person() && row.has_children && row.reason.is_none() {
        // The old key cannot poll during synthesis. Retain only this turn's
        // watches for cleanup, fencing any concurrent poll in this transaction.
        db.collection::<Document>(crate::models::async_service_operation::COLLECTION_NAME)
            .update_many(
                doc! {"user_id":&row.user_id,"workspace_owner":&row.user_id,
                "agent_id":&row.agent_id,"conversation_id":&thread.id,"turn_id":&turn.turn_id,
                "api_key_id":&thread.credential_api_key_id,"state":{"$in":["submitting","waiting","ready","queued"]}},
                vec![doc! {"$set":{"workspace_parent":&row.id,"lease_id":null,"lease_until":null,
                "poll_at":"$deadline"}}],
            )
            .session(&mut *tx).await?;
    }
    // Preserve the paid result locally during a temporary loss of readiness.
    // The delivery path must still establish the current share independently.
    Ok(!store::revoked(db, &row).await?
        && (store::observed(db, &row).await?.is_some() || store::pending(db, &row).await?))
}

pub(in crate::services::guild) async fn latch(
    db: &Database,
    row: &Run,
    reason: &str,
) -> AppResult<()> {
    let mut filter = store::local(row);
    filter.insert("phase", &row.phase);
    filter.insert("reason", bson::Bson::Null);
    if jobs(db)
        .update_one(filter, doc! {"$set":{"reason":reason}})
        .await?
        .matched_count
        == 0
    {
        let current = store::owned(db, row).await?;
        if current.phase != row.phase || current.reason.as_deref() != Some(reason) {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) async fn stop(db: &Database, row: &Run) -> AppResult<()> {
    stop_and_cleanup(db, row, false).await
}
pub(super) async fn cleanup(db: &Database, row: &Run) -> AppResult<()> {
    stop_and_cleanup(db, row, true).await
}
async fn stop_and_cleanup(db: &Database, row: &Run, revoke: bool) -> AppResult<()> {
    let (Some(thread), Some(turn)) = (&row.conversation_id, &row.turn_id) else {
        return Ok(());
    };
    let conversations =
        db.collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME);
    let filter = doc! {"_id":thread,"user_id":&row.user_id,"guild_run_id":&row.id};
    let Some(current) = conversations.find_one(filter.clone()).await? else {
        return Ok(());
    };
    if current
        .active_turn
        .as_ref()
        .is_some_and(|t| t.turn_id == *turn)
    {
        // A recovered pause already fences calls. Even an empty watch
        // scan can race a reservation committing before force_stop closes
        // the turn. Never issue a conversation-wide Stop for this pause.
        if revoke
            || !row.owner_kind.is_person()
            || row.reason.as_deref() != Some(authorization::WAIT)
        {
            Box::pin(engine::request_stop_row_target(db, &current)).await?;
        }
        Box::pin(engine::force_stop(db, &row.user_id, thread, turn)).await?;
    }
    if row.owner_kind.is_person() && revoke {
        // Retiring the execution key ends observation. The external job
        // may continue. Do not create a new authority to stop it.
        db.collection::<Document>(crate::models::async_service_operation::COLLECTION_NAME)
            .update_many(doc!{"user_id":&row.user_id,"agent_id":&row.agent_id,"conversation_id":thread,
                "workspace_run_id":&row.id,"state":{"$in":["submitting","waiting","ready","queued"]}},
                doc!{"$unset":{"secret_context_versions.result_encrypted":""},
                "$set":{"state":"cancelled","result_encrypted":null,"lease_id":null,"lease_until":null}})
            .await?;
    } else if !row.owner_kind.is_person() {
        // A synthesis round never inherits control of earlier operations.
        // Retire them together only when the parent stops or ends.
        for prior in row
            .previous_turns
            .iter()
            .map(String::as_str)
            .chain([turn.as_str()])
        {
            crate::services::async_service_operation::cancel_turn(db, &row.user_id, thread, prior)
                .await?;
        }
    }
    if revoke && !current.credential_api_key_id.is_empty() {
        match key_service::delete_api_key(db, &row.user_id, &current.credential_api_key_id).await {
            Ok(()) | Err(AppError::NotFound(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

pub(in crate::services::guild) async fn lost(db: &Database, row: &Run) -> AppResult<()> {
    // A terminal signal outranks any in-flight local transition. Persist
    // it before cleanup, including if the model settles in this instant.
    let latest = jobs(db)
        .find_one_and_update(
            store::local(row),
            vec![doc! {"$set":{"reason":{"$cond":[{"$eq":["$reason",authorization::WAIT]},authorization::WAIT,"lost"]},
                "revoked":true,"pending_arguments":null}}],
        )
        .return_document(mongodb::options::ReturnDocument::After)
        .await?
        .ok_or_else(invalid)?;
    // Keep the authorization marker through cleanup. A crash here must
    // leave enough evidence for finish() to queue the fenced resume.
    if latest.reason.as_deref() != Some(authorization::WAIT) {
        cleanup(db, &latest).await?;
    }
    end(db, &latest, "lost").await
}

pub(super) async fn freeze(db: &Database, row: &Run) -> AppResult<()> {
    if row.phase == "running" {
        latch(db, row, "turn_lost").await?;
        cleanup(db, row).await?;
    }
    defer(db, row, Duration::from_secs(5)).await
}

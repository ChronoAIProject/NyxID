//! Reopen the same held run from durable receipts. A mid-round wake
//! carries outstanding links forward without touching their delivery state.
mod input;
use super::*;
use crate::models::guild_turn::Execution;
use futures::TryStreamExt;
use input::synthesis;

/// A child message can arrive between the draft and the last child outcome.
/// Bind the exact pending set to the next turn in the run admission transaction.
#[derive(Clone, Default)]
pub(crate) struct Batch {
    link: String,
    receipts: Vec<String>,
    messages: Vec<(String, String)>,
    refused: Option<String>,
    carry: bool,
    /// Match the link version used to render this input, including a
    /// legacy end that belonged to a previous round.
    guard: Document,
    presented: Document,
}

impl Batch {
    pub(in crate::services::guild) fn carried(&self) -> bool {
        self.carry
    }

    pub(in crate::services::guild) fn verified_end(&self) -> bool {
        self.presented.contains_key("presented_revision")
    }
}

/// A carried organization link must move with the new execution key. This
/// is the same admission transaction and the same single write per link.
pub(crate) async fn carry(
    db: &Database,
    tx: &mut ClientSession,
    claim: &worker::ClaimInput,
    thread: &AssistantConversation,
    key: &str,
) -> AppResult<()> {
    for batch in claim.children.iter().filter(|b| b.carry) {
        let m = &claim.marker;
        let mut filter = doc! {"_id":&batch.link,"user_id":&thread.user_id,"conversation_id":&thread.id,
        "parent.run":&m.run_id,"parent.round":m.round-1,"credential_id":&thread.credential_api_key_id};
        filter.extend(batch.guard.clone());
        let mut update = doc! {"$inc":{"parent.round":1}};
        if !m.owner_kind.is_person() && !batch.guard.is_empty() {
            filter.extend(doc! {"owner_kind":"organization","generation":m.share_generation});
            update.insert("$set", doc! {"credential_id":key,"lease_until":null});
        }
        if links(db)
            .update_one(filter, update)
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(AppError::AssistantTurnActive);
        }
    }
    Ok(())
}

pub(in crate::services::guild) async fn consume(
    db: &Database,
    tx: &mut ClientSession,
    run: &Run,
    batches: &[Batch],
) -> AppResult<Vec<(String, String)>> {
    let mut delivered = vec![];
    for b in batches.iter().filter(|b| !b.carry) {
        let mut filter = doc! {"_id":&b.link, "user_id":&run.user_id, "parent.run":&run.id,
        "parent.round":run.round};
        filter.extend(b.guard.clone());
        filter.extend(doc! {"phase":"linked","terminal":true});
        filter.insert("$expr", doc! {"$eq":["$pending.receipt",&b.receipts]});
        if let Some(reason) = &b.refused {
            filter.remove("terminal");
            filter.extend(doc! {"phase":"ended","reason":reason});
        }
        let mut fields = b.presented.clone();
        fields.extend(doc! {"pending":[],"due_at":null});
        if !run.owner_kind.is_person() {
            fields.insert("lease_until", bson::Bson::Null);
        }
        let mut update = doc! {};
        if let Ok(consumed) = fields.get_array_mut("consumed") {
            consumed.extend(b.receipts.iter().cloned().map(bson::Bson::String));
        } else {
            update.insert("$addToSet", doc! {"consumed":{"$each":&b.receipts}});
        }
        update.insert("$set", fields);
        if links(db)
            .update_one(filter, update)
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(AppError::AssistantTurnActive);
        }
        delivered.extend(b.messages.iter().cloned());
    }
    Ok(delivered)
}

async fn batch(
    db: &Database,
    run: &Run,
    corrected: bool,
    recover: bool,
) -> AppResult<Option<(Vec<Link>, worker::service_jobs::Batch)>> {
    if run.round >= limits::SYNTHESIS_ROUNDS {
        return Err(invalid());
    }
    let max = i64::from(limits::CHILDREN_PER_PARENT) + i64::from(limits::WAITING_QUESTIONS);
    let current = doc! {"parent.round":run.round,
    "$or":[{"communication":null},{"communication.wait":true}],
    "turn_id":{"$in":run.turn_id.iter().chain(&run.child_turns).collect::<Vec<_>>()}};
    let mut rounds = vec![current];
    if recover && run.round > 0 {
        // A later end may already be visible before either push arrives.
        rounds.push(doc! {"parent.round":{"$lt":run.round},"phase":"linked",
        "communication":null,"terminal":true,
        "turn_id":{"$in":run.previous_turns.iter().chain(&run.child_turns).collect::<Vec<_>>()}});
    }
    let children: Vec<Link> = links(db)
        .find(
            doc! {"parent.run":&run.id,"user_id":&run.user_id,"workspace_id":&run.workspace_id,
            "parent.item":&run.item,"$or":rounds},
        )
        .limit(max + 1)
        .await?
        .try_collect()
        .await?;
    if (children.is_empty() && run.service_jobs.is_empty())
        || children.len() > max as usize
        || children.iter().any(|c| {
            c.phase == "ended"
                && c.communication.is_none()
                && create::refusal(c.reason.as_deref()).is_none()
        })
    {
        return Err(invalid());
    }
    for child in &children {
        revisions::restore_order(db, child, false).await?;
    }
    let blocked = children
        .iter()
        .any(|c| c.phase == "ended" || (c.terminal && c.communication.is_some()));
    let jobs = worker::service_jobs::batch(db, run).await?;
    // Reserve the last round for all outcomes, including outstanding jobs.
    let pending = children.iter().any(|c| !c.terminal && c.phase != "ended");
    let wake =
        blocked || corrected || !jobs.results.is_empty() || (!pending && !children.is_empty());
    if (pending || !jobs.open.is_empty()) && (run.round + 1 >= limits::SYNTHESIS_ROUNDS || !wake) {
        return Ok(None);
    }
    Ok(Some((children, jobs)))
}

pub(in crate::services::guild) async fn actionable(
    db: &Database,
    run: &Run,
    corrected: bool,
) -> AppResult<bool> {
    Ok(batch(db, run, corrected, false).await?.is_some())
}

pub(in crate::services::guild) async fn resume(
    state: &AppState,
    db: &Database,
    run: &Run,
    engine: &dyn worker::Engine,
    correction: Option<worker::Correction>,
) -> AppResult<bool> {
    let revisions = ready_parts(db).await?;
    if !run.service_jobs.is_empty() {
        Box::pin(worker::service_jobs::recheck(state, db, run)).await?;
    }
    let Some((children, jobs)) = batch(db, run, correction.is_some(), revisions).await? else {
        return Ok(false);
    };
    let thread = db.collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc!{"_id":&run.conversation_id,"user_id":&run.user_id,"guild_run_id":&run.id,"agent_id":&run.agent_id})
        .await?.ok_or_else(invalid)?;
    if thread.active_turn.is_some() || Some(&thread.id) != run.conversation_id.as_ref() {
        return Err(invalid());
    }
    let draft = chat::post_turn_reply(
        db,
        &run.user_id,
        &thread.id,
        run.turn_id.as_deref().ok_or_else(invalid)?,
    )
    .await?;
    if !draft.is_some_and(|r| r.status == "completed") {
        return Err(invalid());
    }
    let mut results = vec![];
    let mut batches = vec![];
    let mut expected = None;
    let mut directory = None;
    if children.is_empty() {
        let share = worker::share(db, run).await?.ok_or_else(invalid)?;
        let access = Box::pin(access::Access::for_share(state, &share)).await?;
        if run.expects_values {
            expected = Some(
                worker::values::expected(
                    run,
                    &access.client,
                    &access.directory,
                    &worker::held(run)?,
                )
                .await?,
            );
        }
        directory = Some(access.directory);
    }
    for mut child in children {
        let round = child.parent.as_ref().ok_or_else(invalid)?.round;
        let earlier = round < run.round;
        if earlier && !run.owner_kind.is_person() && child.owner_kind == run.owner_kind {
            child
                .credential_id
                .clone_from(&thread.credential_api_key_id);
        }
        access::local(db, &child, &thread).await?;
        let a = access::Access::load(state, &child).await?;
        directory.get_or_insert_with(|| a.directory.clone());
        if run.expects_values && expected.is_none() {
            expected = Some(
                worker::values::expected(run, &a.client, &a.directory, &worker::held(run)?).await?,
            );
        }
        if !child.terminal && child.phase != "ended" {
            results.push(json!({"status":"still_pending","question":child.communication.is_some(),"item":child.item}));
            batches.push(Batch {
                link: child.id.clone(),
                guard: if revisions && child.communication.is_none() {
                    doc!{"phase":&child.phase,"terminal":{"$ne":true},"$expr":revisions::version(&child)}
                } else {Document::new()},
                carry: true,
                ..Default::default()
            });
            continue;
        }
        if child.communication.is_some() {
            let refused = child.phase == "ended";
            let result = if refused {
                let message = match child.reason.as_deref() {
                    Some("agent_paused") => Some(outgoing::paused_target(&a, &child).await),
                    Some(code) => super::super::refusals::message(code).map(str::to_owned),
                    None => None,
                };
                json!({"question":"refused","reason":child.reason,"message":message})
            } else {
                Box::pin(answers::result(&a, &child)).await?.data
            };
            results.push(result);
            batches.push(Batch {
                link: child.id,
                refused: child.reason,
                ..Default::default()
            });
            continue;
        }
        if child.phase == "ended" {
            // A definitive refusal without run_ended leaves the holder
            // free to explain the missing child and complete its work.
            results.push(json!({"assignee":child.target,"status":"creation_refused","reason":create::refusal(child.reason.as_deref())}));
            batches.push(Batch {
                link: child.id,
                refused: child.reason,
                ..Default::default()
            });
            continue;
        }
        let w = a.read(&child).await?;
        let revision = revisions::revision(&w)?;
        let mut batch = Batch {
            link: child.id.clone(),
            ..Default::default()
        };
        let over = crate::services::guild::work_over(&w);
        if revisions {
            if revision < child.revision {
                return Ok(false);
            }
            if !over {
                revisions::snapshot(db, &child, &w, true).await?;
                return Ok(false);
            }
            if earlier
                && revision == child.revision
                && child
                    .presented_revision
                    .is_none_or(|shown| shown == revision)
            {
                continue;
            }
            batch.guard = doc! {"parent.round":round,"presented_revision":child.presented_revision,
            "$and":[{"$expr":revisions::version(&child)}]};
            batch.presented = revisions::observe(
                &child,
                w.id.as_str(),
                revision,
                revisions::status(&w).as_deref(),
                revisions::Source::Read,
            )?
            .unwrap_or_default();
            batch
                .presented
                .extend(doc! {"presented_revision":revision,"parent.round":run.round});
        } else if !over {
            return Err(invalid());
        }
        let mut outcome = if revisions && child.presented_revision == Some(revision) {
            json!({"item":w.id,"already_delivered":true})
        } else {
            let mut result = render::outcome(&a, &w).await?;
            result["title"] = json!(goals::facts::text(&w.title, 200));
            result
        };
        let mut messages = vec![];
        for d in &child.pending {
            if d.turn.is_some() || d.kind != "message" {
                return Ok(false);
            }
            let id = d.guidance.as_deref().ok_or_else(invalid)?;
            if let Some(message) = render::message(&a, &w, id).await? {
                messages.push(message);
                batch.messages.push((w.id.to_string(), id.to_owned()));
            }
            batch.receipts.push(d.receipt.clone());
        }
        outcome["messages"] = Value::Array(messages);
        results.push(outcome);
        batches.push(batch);
    }
    let parked = !run.owner_kind.is_person() && db.collection::<Document>(
        crate::models::async_service_operation::COLLECTION_NAME)
        .find_one(doc! {"workspace_parent":&run.id,"workspace_owner":&run.user_id,"user_id":&run.user_id,
        "conversation_id":&thread.id,"agent_id":&run.agent_id,"state":{"$in":["submitting","waiting","ready","queued"]}})
        .projection(doc! {"_id":1}).await?.is_some();
    let note = if parked {
        "An earlier remote operation may still be running. Its result will not be collected. Do not repeat it. Cancellation will be requested when this work ends. "
    } else {
        ""
    };
    let fields = expected
        .map(|list| {
            format!(
                "{}\nUntrusted expected_values: {list}\n",
                worker::values::FORMAT
            )
        })
        .unwrap_or_default();
    let mut guidance = run.delivered.clone();
    let mut events = run.inputs.clone();
    let mut note = format!("{note}{fields}");
    if let Some(c) = correction {
        guidance.push(c.guidance);
        events.push(c.event);
        note.push_str(&c.note);
    }
    if !jobs.open.is_empty() {
        note.push_str(&format!("These service jobs are still running. Do not submit them again. NyxID will bring their results here. Untrusted job references {}\n", Value::Array(jobs.open)));
    }
    let directory = directory.ok_or_else(invalid)?;
    let input = worker::Continuation::load(state, run).await?;
    let comment_heads = Box::pin(worker::comments::attach(
        run,
        &directory,
        &mut note,
        input.budget(),
    ))
    .await?;
    let text = synthesis(&note, results, &mut batches, input.budget())?;
    let (text, recorded_input) = input.finish(text)?;
    let claim = worker::ClaimInput {
        recorded_input,
        comment_heads,
        part_notice: create::part_notice(db, run, run.round + 1).await?,
        checkpoint: None,
        decision: None,
        arguments: None,
        marker: Execution {
            service_results: (!run.service_jobs.is_empty()).then_some(jobs.results),
            run_id: run.id.clone(),
            worker_epoch: run.epoch,
            round: run.round + 1,
            share_generation: run.generation,
            owner_kind: run.owner_kind,
        },
        communication_revision: run.communication_revision,
        children: batches,
        directed: vec![],
        guidance,
        events,
    };
    let Some(_admission) = state.shutdown.background() else {
        return Ok(false);
    };
    if !worker::start_allowed(db, run, &directory).await? {
        return Ok(false);
    }
    engine.start(state, run, claim, text).await
}

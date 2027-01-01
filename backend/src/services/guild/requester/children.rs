//! Reopen the same held run from durable receipts. A mid-round wake
//! carries outstanding links forward without touching their delivery state.
mod input;
use super::*;
use crate::models::guild_turn::Execution;
use futures::TryStreamExt;
use input::synthesis;

/// A child message can arrive between the draft and the last child outcome.
/// Bind the exact pending set to the next turn in the run admission transaction.
#[derive(Clone)]
pub(crate) struct Batch {
    link: String,
    receipts: Vec<String>,
    messages: Vec<(String, String)>,
    refused: Option<String>,
    carry: bool,
}

impl Batch {
    pub(in crate::services::guild) fn carried(&self) -> bool {
        self.carry
    }
}

pub(in crate::services::guild) async fn consume(
    db: &Database,
    tx: &mut ClientSession,
    run: &Run,
    batches: &[Batch],
) -> AppResult<Vec<(String, String)>> {
    let mut delivered = vec![];
    for b in batches {
        let mut filter = doc! {"_id":&b.link, "user_id":&run.user_id, "parent.run":&run.id,
        "parent.round":run.round};
        if b.carry {
            // A return racing this transaction either moves with the link or
            // causes a write conflict. Never reset a send, lease or receipt.
            if links(db)
                .update_one(filter, doc! {"$inc":{"parent.round":1}})
                .session(&mut *tx)
                .await?
                .matched_count
                != 1
            {
                return Err(AppError::AssistantTurnActive);
            }
            continue;
        }
        filter.extend(doc! {"phase":"linked","terminal":true,
        "$expr":{"$eq":["$pending.receipt",&b.receipts]}});
        if let Some(reason) = &b.refused {
            filter.remove("terminal");
            filter.extend(doc! {"phase":"ended","reason":reason});
        }
        let update = doc! {"$set":{"pending":[],"due_at":null},
        "$addToSet":{"consumed":{"$each":&b.receipts}}};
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
) -> AppResult<Option<(Vec<Link>, worker::service_jobs::Batch)>> {
    if run.round >= limits::SYNTHESIS_ROUNDS {
        return Err(invalid());
    }
    let max = i64::from(limits::CHILDREN_PER_PARENT) + i64::from(limits::WAITING_QUESTIONS);
    let children: Vec<Link> = links(db)
        .find(
            doc! {"parent.run":&run.id,"parent.round":run.round,"user_id":&run.user_id,
            "$or":[{"communication":null},{"communication.wait":true}],"workspace_id":&run.workspace_id,"parent.item":&run.item,"turn_id":{"$in":run.turn_id.iter().chain(&run.child_turns).collect::<Vec<_>>()}},
        )
        .limit(max+1)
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
    Ok(batch(db, run, corrected).await?.is_some())
}

pub(in crate::services::guild) async fn resume(
    state: &AppState,
    db: &Database,
    run: &Run,
    engine: &dyn worker::Engine,
    correction: Option<worker::Correction>,
) -> AppResult<bool> {
    ready(db).await?;
    if !run.service_jobs.is_empty() {
        Box::pin(worker::service_jobs::recheck(state, db, run)).await?;
    }
    let Some((children, jobs)) = batch(db, run, correction.is_some()).await? else {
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
    for child in children {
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
                link: child.id,
                receipts: vec![],
                messages: vec![],
                refused: None,
                carry: true,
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
                receipts: vec![],
                messages: vec![],
                refused: child.reason,
                carry: false,
            });
            continue;
        }
        if child.phase == "ended" {
            // A definitive refusal without run_ended leaves the holder
            // free to explain the missing child and complete its work.
            results.push(json!({"assignee":child.target,"status":"creation_refused","reason":create::refusal(child.reason.as_deref())}));
            batches.push(Batch {
                link: child.id,
                receipts: vec![],
                messages: vec![],
                refused: child.reason,
                carry: false,
            });
            continue;
        }
        let w = a.read(&child).await?;
        if !crate::services::guild::work_over(&w) {
            // A person can start an ended part again while this goal waits.
            // Wait for its next end, which can already be there.
            store::reopen(db, &child, true).await?;
            if crate::services::guild::work_over(&a.read(&child).await?) {
                store::reopen(db, &child, false).await?;
            }
            return Ok(false);
        }
        let mut outcome = render::outcome(&a, &w).await?;
        outcome["title"] = json!(goals::facts::text(&w.title, 200));
        let mut messages = vec![];
        let mut batch = Batch {
            link: child.id.clone(),
            receipts: vec![],
            messages: vec![],
            refused: None,
            carry: false,
        };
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
    let comment_heads = Box::pin(worker::comments::attach(run, &directory, &mut note)).await?;
    let text = synthesis(&note, results, &mut batches)?;
    let claim = worker::ClaimInput {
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

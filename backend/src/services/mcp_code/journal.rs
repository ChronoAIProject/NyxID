use super::*;

const MAX_ANSWER: usize = Limits::CODE.answer as usize;
const MAX_ANSWERS: i64 = 4_194_304;
const MAX_FUEL: i64 = 10_000_000_000;
// Allow a full Data value, a rotated DEK, the answer event and terminal dates.
pub(super) const RESERVE: usize = MAX_ANSWER + crate::crypto::aes::MAX_WRAPPED_DEK_SIZE + 1024;

pub(super) fn bounded(run: &McpCodeRun) -> Result<()> {
    let size = bson::to_vec(run)
        .map_err(|_| Error::StorageUnavailable)?
        .len();
    let reserve = if run
        .journal
        .iter()
        .any(|p| p.state == PositionState::Dispatching)
    {
        RESERVE
    } else {
        0
    };
    // The terminal update fills three BSON dates from the database clock.
    let dates = if run.final_answer.is_some() {
        3 * 8
    } else if matches!(
        run.state,
        RunState::Done | RunState::Error | RunState::Expired
    ) {
        2 * 8
    } else {
        0
    };
    if size + reserve + dates > MAX_BSON {
        return Err(Error::StorageUnavailable);
    }
    Ok(())
}

fn index(run: &McpCodeRun, position: i32) -> Result<usize> {
    if position < 1 || position as usize > run.journal.len() {
        return Err(Error::InvalidTransition);
    }
    Ok((position - 1) as usize)
}

fn at_frontier(run: &McpCodeRun, index: usize) -> bool {
    run.journal[..index]
        .iter()
        .all(|p| matches!(p.state, PositionState::Answered | PositionState::NotSent))
}

impl Store<'_> {
    pub(super) async fn write(
        &self,
        filter: Document,
        run: &McpCodeRun,
        tx: &mut ClientSession,
    ) -> Result<()> {
        bounded(run)?;
        let row = bson::to_document(run).map_err(|_| Error::StorageUnavailable)?;
        let mut times = doc! {"updated_at":"$$NOW"};
        if matches!(
            run.state,
            RunState::Done | RunState::Error | RunState::Expired | RunState::Unknown
        ) {
            times.insert("finished_at", "$$NOW");
            if run.operation_digest.is_none() {
                times.insert("purge_at", doc! {"$add":["$$NOW",RETENTION_MS]});
            }
            if run.final_answer.is_some() {
                times.insert("answer_expires_at", doc! {"$add":["$$NOW",REPEAT_MS]});
            }
        }
        let result = self
            .db
            .collection::<McpCodeRun>(RUNS)
            .update_one(
                filter,
                vec![doc! {"$replaceWith":{"$literal":row}}, doc! {"$set":times}],
            )
            .session(tx)
            .await
            .map_err(|e| {
                if crate::services::mcp_session_store::is_duplicate_key_error(&e) {
                    Error::OutcomeUnknown
                } else {
                    e.into()
                }
            })?;
        if result.matched_count == 0 {
            return Err(Error::LeaseLost);
        }
        Ok(())
    }

    async fn edit<C: Sync, T: Send>(
        &self,
        lease: &Lease,
        context: C,
        action: impl for<'b> Fn(&'b Self, &'b mut McpCodeRun, &'b C) -> BoxFuture<'b, Result<T>> + Sync,
    ) -> Result<T> {
        self.transact(
            &lease.caller,
            (lease, &context, &action),
            |store, tx, &(lease, context, action)| {
                Box::pin(async move {
                    let mut run = store
                        .db
                        .collection::<McpCodeRun>(RUNS)
                        .find_one(lease.filter())
                        .session(&mut *tx)
                        .await?
                        .ok_or(Error::LeaseLost)?;
                    let value = action(store, &mut run, context).await?;
                    if run.state != RunState::Running {
                        let mut slots = store.slots(&lease.caller, tx).await?;
                        if run
                            .wait_expires_at
                            .is_some_and(|end| end <= slots.updated_at)
                        {
                            return Err(Error::InvalidTransition);
                        }
                        store.assign(&mut slots, &run, tx).await?;
                    }
                    let mut filter = lease.filter();
                    if let Some((i, marker)) = run
                        .journal
                        .iter()
                        .enumerate()
                        .find(|(_, p)| p.state == PositionState::Dispatching)
                    {
                        filter.insert(format!("journal.{i}.state"), "prepared");
                        filter.insert(format!("journal.{i}.attempt"), marker.attempt);
                    }
                    store.write(filter, &run, tx).await?;
                    Ok(value)
                })
            },
        )
        .await
    }

    pub async fn history(&self, lease: &Lease) -> Result<History> {
        let runs = self.db.collection::<McpCodeRun>(RUNS);
        let run = runs
            .find_one(lease.filter())
            .await?
            .ok_or(Error::LeaseLost)?;
        if erasure_admission::is_erasure_accepted(self.db, &run.owner_id).await? {
            return Err(Error::LeaseLost);
        }
        let (program, authority, intent) =
            self.open(&run, "program", 0, run.program.as_ref()).await?;
        let input = self.open(&run, "input", 0, run.input.as_ref()).await?;
        let checkpoint = match &run.checkpoint {
            Some(sealed) => Some(self.open(&run, "checkpoint", 0, Some(sealed)).await?),
            None => None,
        };
        let mut entries = Vec::with_capacity(run.history.len());
        let mut journal = Vec::with_capacity(run.journal.len());
        let mut answers = Vec::with_capacity(run.journal.len());
        for event in &run.history {
            match *event {
                Event::Ask(position) => {
                    let i = index(&run, position)?;
                    if i != journal.len() {
                        return Err(Error::InvalidTransition);
                    }
                    let p = &run.journal[i];
                    let payload = self.payload(&run, i).await?;
                    answers.push(payload.answer);
                    entries.push(Entry::Ask(program_engine::Request {
                        n: position as u32,
                        name: payload.request.name.clone(),
                        args: payload.request.arguments.clone(),
                    }));
                    journal.push(JournalEntry {
                        request: payload.request,
                        attempt: p.attempt,
                        state: p.state,
                        decision: payload.decision,
                        bytes: p.bytes,
                    });
                }
                Event::Answer(position) => {
                    let i = index(&run, position)?;
                    let result = answers
                        .get_mut(i)
                        .and_then(Option::take)
                        .ok_or(Error::InvalidTransition)?;
                    entries.push(Entry::Answer(position as u32, result));
                }
            }
        }
        if journal.len() != run.journal.len() || answers.iter().any(Option::is_some) {
            return Err(Error::InvalidTransition);
        }
        let mut replays = Vec::with_capacity(run.replays.len());
        for (i, sealed) in run.replays.iter().enumerate() {
            replays.push(
                self.open(&run, "replay", i as i32 + 1, Some(sealed))
                    .await?,
            );
        }
        if erasure_admission::is_erasure_accepted(self.db, &run.owner_id).await?
            || self
                .db
                .collection::<Document>(RUNS)
                .find_one(lease.filter())
                .projection(doc! {"_id":1})
                .await?
                .is_none()
        {
            return Err(Error::LeaseLost);
        }
        Ok(History {
            invocation: Invocation {
                program,
                input,
                authority,
                intent,
            },
            journal,
            checkpoint,
            entries,
            replays,
            engine: run.engine,
            fuel: run.fuel,
            steps: run.steps,
            changes: run.changes,
        })
    }

    pub async fn checkpoint(
        &self,
        lease: &Lease,
        code_id: &CodeId,
        result: &std::result::Result<Replay, program_engine::Error>,
        data: &Value,
    ) -> Result<()> {
        let total = self
            .edit(
                lease,
                (code_id, result, data),
                |store, run, &(code_id, result, data)| {
                    Box::pin(async move {
                        if run.steps > MAX_FUEL {
                            return Err(Error::FuelLimit);
                        }
                        if run.operation_digest.is_some() {
                            return Err(Error::InvalidTransition);
                        }
                        let allowance = code_id.limits.code().fuel;
                        let fuel = if let Ok(replay) = result {
                            if replay.issued > MAX_CALLS as u32 || replay.steps > allowance {
                                return Err(Error::InvalidTransition);
                            }
                            let revision = run.replays.len() as i64 + 1;
                            let snapshot = RecordedReplay {
                                after_entries: run.history.len(),
                                engine: ENGINE_REVISION.to_owned(),
                                code_id: code_id.clone(),
                                replay: replay.clone(),
                            };
                            let step = store
                                .seal(run, "replay", revision as i32, 1, &snapshot)
                                .await?;
                            run.replays.push(step);
                            run.checkpoint =
                                Some(store.seal(run, "checkpoint", 0, revision, data).await?);
                            run.calls = run.calls.max(replay.issued as i32);
                            replay.steps
                        } else {
                            // Host errors consume fuel but supply no program result to replay.
                            allowance
                        };
                        run.engine = ENGINE_REVISION.to_owned();
                        run.fuel = fuel as i64;
                        run.steps += run.fuel;
                        Ok(run.steps)
                    })
                },
            )
            .await?;
        if total > MAX_FUEL {
            Err(Error::FuelLimit)
        } else {
            Ok(())
        }
    }

    pub async fn record_prepared(
        &self,
        lease: &Lease,
        position: i32,
        request: &Request,
    ) -> Result<()> {
        self.edit(
            lease,
            (position, request),
            |store, run, &(position, request)| {
                Box::pin(async move {
                    if run.journal.len() >= MAX_CALLS {
                        return Err(Error::CallLimit);
                    }
                    if run.steps > MAX_FUEL {
                        return Err(Error::FuelLimit);
                    }
                    if position as usize != run.journal.len() + 1 || run.operation_digest.is_some()
                    {
                        return Err(Error::InvalidTransition);
                    }
                    let request = request.clone();
                    let effect = request.effect;
                    let payload = store
                        .seal(
                            run,
                            "journal",
                            position,
                            1,
                            &Payload {
                                request,
                                decision: None,
                                answer: None,
                            },
                        )
                        .await?;
                    run.journal.push(Position {
                        state: PositionState::Prepared,
                        effect,
                        attempt: 1,
                        bytes: 0,
                        payload: Some(payload),
                    });
                    run.history.push(Event::Ask(position));
                    run.calls = run.calls.max(position);
                    Ok(())
                })
            },
        )
        .await
    }

    pub(super) async fn payload(&self, run: &McpCodeRun, i: usize) -> Result<Payload> {
        self.open(
            run,
            "journal",
            i as i32 + 1,
            run.journal[i].payload.as_ref(),
        )
        .await
    }

    async fn replace_payload(
        &self,
        run: &mut McpCodeRun,
        i: usize,
        payload: &Payload,
    ) -> Result<()> {
        let revision = run.journal[i]
            .payload
            .as_ref()
            .ok_or(Error::StorageUnavailable)?
            .revision
            + 1;
        run.journal[i].payload = Some(
            self.seal(run, "journal", i as i32 + 1, revision, payload)
                .await?,
        );
        Ok(())
    }

    pub async fn mark_dispatching(&self, lease: &Lease, position: i32, attempt: i32) -> Result<()> {
        self.edit(
            lease,
            (lease, position, attempt),
            |store, run, &(lease, position, attempt)| {
                Box::pin(async move {
                    let i = index(run, position)?;
                    let p = &run.journal[i];
                    if run.steps > MAX_FUEL {
                        return Err(Error::FuelLimit);
                    }
                    if p.effect != Effect::Change
                        || p.state != PositionState::Prepared
                        || p.attempt != attempt
                        || !at_frontier(run, i)
                    {
                        return Err(Error::InvalidTransition);
                    }
                    let payload = store.payload(run, i).await?;
                    let digest = store.change_digest(&lease.caller, &payload.request);
                    run.journal[i].state = PositionState::Dispatching;
                    run.operation_digest = Some(digest);
                    run.changes += 1;
                    Ok(())
                })
            },
        )
        .await
        .map_err(|e| match e {
            Error::StorageUnavailable | Error::Retry => Error::NotMarked,
            other => other,
        })
    }

    pub async fn release_marker(&self, lease: &Lease, position: i32, refusal: &Data) -> Result<()> {
        self.answer(
            lease,
            position,
            &Err(refusal.clone()),
            PositionState::NotSent,
        )
        .await
    }

    pub async fn settle_answered(
        &self,
        lease: &Lease,
        position: i32,
        answer: &Answer,
    ) -> Result<()> {
        self.answer(lease, position, answer, PositionState::Answered)
            .await
    }

    async fn answer(
        &self,
        lease: &Lease,
        position: i32,
        answer: &Answer,
        state: PositionState,
    ) -> Result<()> {
        let (Ok(value) | Err(value)) = answer;
        let size = value.len() as i64;
        let overflow = self
            .edit(
                lease,
                (position, answer, state, size),
                |store, run, &(position, answer, state, size)| {
                    Box::pin(async move {
                        let i = index(run, position)?;
                        let p = &run.journal[i];
                        let read = p.effect == Effect::Read
                            && p.state == PositionState::Prepared
                            && state == PositionState::Answered
                            && run.journal[..i].iter().all(|p| {
                                p.effect == Effect::Read
                                    || matches!(
                                        p.state,
                                        PositionState::Answered | PositionState::NotSent
                                    )
                            });
                        if !read && p.state != PositionState::Dispatching {
                            return Err(Error::InvalidTransition);
                        }
                        let total = run.journal.iter().map(|p| p.bytes).sum::<i64>() + size;
                        let overflow = if size > MAX_ANSWER as i64 {
                            Some((Error::AnswerTooLarge, "answer_too_large", MAX_ANSWER as i64))
                        } else if total > MAX_ANSWERS {
                            Some((Error::AnswersTooLarge, "answers_too_large", MAX_ANSWERS))
                        } else {
                            None
                        };
                        if state == PositionState::NotSent {
                            run.changes -= 1;
                        }
                        run.journal[i].state = state;
                        run.journal[i].bytes = size;
                        run.operation_digest = None;
                        if let Some((error, code, limit)) = overflow {
                            let failure = json!({
                                "status": "error", "run": run.id, "error": code, "call": position,
                                "max_bytes": limit, "calls": run.calls, "changes": run.changes,
                                "fuel": run.fuel, "repeated": false
                            });
                            store.terminal(run, RunState::Error, &failure).await?;
                            return Ok(Some(error));
                        }
                        let mut payload = store.payload(run, i).await?;
                        payload.answer = Some(answer.clone());
                        run.history.push(Event::Answer(position));
                        store.replace_payload(run, i, &payload).await?;
                        Ok(None)
                    })
                },
            )
            .await?;
        match overflow {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    pub async fn record_waiting(
        &self,
        lease: &Lease,
        position: i32,
        decision: &Decision,
        expiry: DateTime,
    ) -> Result<()> {
        self.edit(
            lease,
            (position, decision, expiry),
            |store, run, &(position, decision, expiry)| {
                Box::pin(async move {
                    let i = index(run, position)?;
                    let p = &run.journal[i];
                    if !at_frontier(run, i)
                        || !matches!(
                            (p.effect, p.state),
                            (Effect::Read, PositionState::Prepared)
                                | (Effect::Change, PositionState::Dispatching)
                        )
                    {
                        return Err(Error::InvalidTransition);
                    }
                    let mut payload = store.payload(run, i).await?;
                    payload.decision = Some(decision.clone());
                    if p.state == PositionState::Dispatching {
                        run.changes -= 1;
                        if !decision.background {
                            run.operation_digest = None;
                        }
                    }
                    run.journal[i].state = PositionState::Waiting;
                    run.state = RunState::Waiting;
                    run.lease_token = None;
                    run.lease_expires_at = None;
                    run.wait_expires_at = Some(expiry.min(run.expires_at));
                    store.replace_payload(run, i, &payload).await
                })
            },
        )
        .await
    }

    pub(super) async fn wait(&self, run: &McpCodeRun) -> Result<Wait> {
        let i = run
            .journal
            .iter()
            .position(|p| p.state == PositionState::Waiting)
            .ok_or(Error::InvalidTransition)?;
        let decision = self
            .payload(run, i)
            .await?
            .decision
            .ok_or(Error::StorageUnavailable)?;
        Ok(Wait {
            id: run.id.clone(),
            position: i as i32 + 1,
            decision,
            expires_at: run.wait_expires_at.ok_or(Error::InvalidTransition)?,
            calls: run.calls,
            changes: run.changes,
            fuel: run.fuel,
        })
    }

    pub async fn resume(
        &self,
        caller: &Caller,
        invocation: &Invocation,
        wait: &Wait,
    ) -> Result<Lease> {
        let fingerprint = self.fingerprint(caller, invocation);
        self.transact(
            caller,
            (caller, wait, &fingerprint),
            |store, tx, &(caller, wait, fingerprint)| {
                Box::pin(async move {
                    let mut slots = store.slots(caller, tx).await?;
                    let id = Uuid::parse_str(&wait.id).map_err(|_| Error::RunNotFound)?;
                    let mut run = store
                        .select(caller, fingerprint, Selector::Id(id), slots.updated_at, tx)
                        .await?
                        .ok_or(Error::RunNotFound)?;
                    let stored = store.wait(&run).await?;
                    if stored.position != wait.position
                        || stored.decision != wait.decision
                        || stored.expires_at != wait.expires_at
                    {
                        return Err(Error::InvalidTransition);
                    }
                    let i = index(&run, wait.position)?;
                    let p = &mut run.journal[i];
                    if run.operation_digest.is_some() {
                        // A background sender already owns this occurrence. Only settle its receipt.
                        p.state = PositionState::Dispatching;
                        run.changes += 1;
                    } else {
                        p.state = PositionState::Prepared;
                        p.attempt += 1;
                    }
                    store.claim(caller, &mut slots, &mut run, tx).await
                })
            },
        )
        .await
    }

    pub async fn settle_unknown(&self, lease: &Lease, position: i32) -> Result<()> {
        self.edit(lease, position, |store, run, &position| {
            Box::pin(async move {
                let i = index(run, position)?;
                if run.journal[i].state != PositionState::Dispatching {
                    return Err(Error::InvalidTransition);
                }
                store.unknown(run).await
            })
        })
        .await
    }

    pub(super) async fn unknown(&self, run: &mut McpCodeRun) -> Result<()> {
        let i = run
            .journal
            .iter()
            .position(|p| {
                p.effect == Effect::Change
                    && matches!(p.state, PositionState::Dispatching | PositionState::Waiting)
            })
            .ok_or(Error::InvalidTransition)?;
        if run.journal[i].state == PositionState::Waiting {
            run.changes += 1;
        }
        run.journal[i].state = PositionState::Unknown;
        self.terminal(
            run,
            RunState::Unknown,
            &json!({"status":"error","run":run.id,"error":"outcome_unknown",
            "call":i+1,"changes":run.changes,"calls":run.calls,"fuel":run.fuel,"repeated":false}),
        )
        .await
    }

    pub async fn finish(
        &self,
        lease: &Lease,
        outcome: RunState,
        answer: &impl Serialize,
    ) -> Result<()> {
        let answer = to_raw_value(answer).map_err(|_| Error::StorageUnavailable)?;
        self.edit(
            lease,
            (outcome, &answer),
            |store, run, &(outcome, answer)| {
                Box::pin(async move {
                    if !matches!(outcome, RunState::Done | RunState::Error)
                        || run.operation_digest.is_some()
                        || (outcome == RunState::Done && !at_frontier(run, run.journal.len()))
                        || !answer.get().starts_with('{')
                    {
                        return Err(Error::InvalidTransition);
                    }
                    store.terminal(run, outcome, answer).await
                })
            },
        )
        .await
    }

    pub(super) async fn terminal(
        &self,
        run: &mut McpCodeRun,
        state: RunState,
        answer: &(impl Serialize + Sync),
    ) -> Result<()> {
        run.state = state;
        run.lease_token = None;
        run.lease_expires_at = None;
        run.wait_expires_at = None;
        run.program = None;
        run.input = None;
        run.checkpoint = None;
        run.history.clear();
        run.replays.clear();
        for p in &mut run.journal {
            p.payload = None;
        }
        if run.changes > 0 {
            run.final_answer = Some(self.seal(run, "final_answer", 0, 1, answer).await?);
        }
        Ok(())
    }

    pub async fn unresolved_change(&self, caller: &Caller, digest: &str) -> Result<bool> {
        let db = transaction_service::durable_database(self.db);
        Ok(db
            .collection::<Document>(RUNS)
            .find_one(doc! {
                "owner_id":&caller.owner_id,"caller":&caller.key,"operation_digest":digest
            })
            .projection(doc! {"_id":1})
            .await?
            .is_some())
    }

    pub async fn reconcile(&self, caller: &Caller, id: &str, digest: &str) -> Result<bool> {
        self.transact(
            caller,
            (caller, id, digest),
            |store, tx, &(caller, id, digest)| {
                Box::pin(async move {
                    let filter = doc! {
                        "_id": id, "owner_id": &caller.owner_id, "caller": &caller.key,
                        "operation_digest": digest, "state": "unknown"
                    };
                    let update = doc! {"$set":{
                        "operation_digest": null, "state": "error",
                        "purge_at": {"$ifNull":[{"$add":["$finished_at",RETENTION_MS]},"$$NOW"]}
                    }};
                    let result = store
                        .db
                        .collection::<Document>(RUNS)
                        .update_one(filter, vec![update])
                        .session(tx)
                        .await?;
                    Ok(result.matched_count == 1)
                })
            },
        )
        .await
    }
}

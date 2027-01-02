//! Translate the synchronous decisions of the coordinator into conditional
//! writes on the caller's leased journal.
use super::*;
use crate::services::audit_service;
use nyxid_programs::{
    self as runner,
    answer::{Audience, Counts, Output},
};
use sha2::{Digest, Sha256};

impl From<Error> for runner::Failure {
    fn from(value: Error) -> Self {
        Self(match value {
            Error::AccessChanged => "authority_changed",
            Error::RunNotFound => "run_not_found",
            Error::RunClosed => "run_closed",
            Error::RunBusy => "run_busy",
            Error::OwnerRunningLimit => "owner_running_limit",
            Error::OwnerWaitingLimit => "owner_waiting_limit",
            Error::RunningLimit => "running_limit",
            Error::WaitingLimit => "waiting_limit",
            Error::CallLimit => "call_limit",
            Error::FuelLimit => "fuel_limit",
            Error::AnswerTooLarge => "answer_too_large",
            Error::AnswersTooLarge => "answers_too_large",
            Error::OutcomeUnknown => "outcome_unknown",
            Error::InvalidTransition => "replay_mismatch",
            Error::StorageUnavailable
            | Error::UnreadableRecord
            | Error::LeaseLost
            | Error::NotMarked
            | Error::Retry
            | Error::Transient(_) => "storage_unavailable",
        })
    }
}

pub struct RunJournal<'a> {
    pub store: Store<'a>,
    pub caller: Caller,
    pub authority: Value,
    pub audience: Audience,
}

// Complete values live on their sealed positions, never in both records.
fn checkpoint_progress(p: &runner::Progress) -> runner::Progress {
    runner::Progress {
        active_ms: p.active_ms,
        reads: p.reads.clone(),
        ready: p
            .ready
            .iter()
            .filter(|(_, r)| !matches!(r, runner::Reply::Known(_)))
            .cloned()
            .collect(),
    }
}

impl RunJournal<'_> {
    async fn bound_wait(&self, invocation: &Invocation, w: &runner::Wait) -> Result<Wait> {
        let row = self
            .store
            .db
            .collection::<McpProgramRun>(RUNS)
            .find_one(doc! {
                "_id":&w.id,"caller":&self.caller.key,"owner_id":&self.caller.owner_id,
                "fingerprint":self.store.fingerprint(&self.caller,invocation)
            })
            .await?
            .ok_or(Error::RunClosed)?;
        if row.state == RunState::Running {
            return Err(Error::RunBusy);
        }
        if row.state != RunState::Waiting {
            return Err(Error::RunClosed);
        }
        self.store.check_access(&row)?;
        let stored = self.store.wait(&row).await?;
        let (mut original, read) = pending(&stored.decision)?;
        original.expires_ms = stored.expires_at.timestamp_millis() as u64;
        if original != w.pending || read != w.read || stored.position as u32 != w.position {
            return Err(Error::RunClosed);
        }
        Ok(stored)
    }

    fn invocation(&self, program: &Program, input: &Data) -> Invocation {
        Invocation {
            program: program.clone(),
            input: input.clone(),
            authority: self.authority.clone(),
            intent: json!("inline"),
        }
    }
}

fn request(p: &runner::Prepared) -> Request {
    Request {
        name: p.request.name.clone(),
        arguments: p.request.args.clone(),
        destination: p.binding.destination.clone(),
        operation: p.binding.operation.clone(),
        connection: p.binding.connection.clone(),
        generations: p.binding.generations.clone(),
        remaining_budget: Value::Null,
        effect: if p.binding.read {
            Effect::Read
        } else {
            Effect::Change
        },
    }
}

pub(super) fn pending(d: &Decision) -> Result<(runner::Pending, bool)> {
    serde_json::from_str(&d.reference).map_err(|_| Error::InvalidTransition)
}

fn wait(w: Wait) -> Result<runner::Wait> {
    let (mut pending, read) = pending(&w.decision)?;
    pending.expires_ms = w.expires_at.timestamp_millis() as u64;
    Ok(runner::Wait {
        id: w.id,
        position: w.position as u32,
        pending,
        read,
        counts: Counts {
            calls: w.calls as u32,
            changes: w.changes as u32,
            fuel: w.fuel as u64,
        },
    })
}

fn decision(w: &runner::Wait) -> Result<Decision> {
    Ok(Decision {
        reason: json!(w.pending.reason)
            .as_str()
            .ok_or(Error::InvalidTransition)?
            .to_owned(),
        reference: serde_json::to_string(&(&w.pending, w.read))
            .map_err(|_| Error::InvalidTransition)?,
        background: w.pending.receipt_only(),
    })
}

#[async_trait::async_trait]
impl runner::Journal for RunJournal<'_> {
    type Lease = Lease;
    fn caller(&self) -> &str {
        self.store
            .quota_owner
            .as_deref()
            .unwrap_or(&self.caller.owner_id)
    }

    async fn admit(
        &self,
        program: &Program,
        input: &Data,
        selector: runner::Selector,
    ) -> runner::Result<runner::Selection<Lease>> {
        let selector = match selector {
            runner::Selector::Latest => Selector::Latest,
            runner::Selector::New => Selector::New,
            runner::Selector::Id(id) => Selector::Id(id),
        };
        Ok(
            match self
                .store
                .admit_or_select(&self.caller, &self.invocation(program, input), selector)
                .await?
            {
                Selection::Acquired(lease) => runner::Selection::Acquired(runner::Selected {
                    id: lease.id.clone(),
                    lease,
                }),
                Selection::Waiting(w) => runner::Selection::Waiting(wait(w)?),
                Selection::Repeated(answer) => runner::Selection::Closed(Output::from_stored(
                    String::from_utf8(
                        runner::answer::record_json(&answer)
                            .map_err(|_| Error::StorageUnavailable)?,
                    )
                    .map_err(|_| Error::StorageUnavailable)?,
                    self.audience,
                    &runner::limits::DEFAULT,
                )),
                Selection::Unknown {
                    id,
                    position,
                    calls,
                    changes,
                    fuel,
                } => runner::Selection::Closed(runner::answer::failure(
                    &runner::limits::DEFAULT,
                    &id,
                    Counts {
                        calls: calls as u32,
                        changes: changes as u32,
                        fuel: fuel as u64,
                    },
                    runner::Failure("outcome_unknown"),
                    Some(position as u32),
                )),
            },
        )
    }
    async fn park(
        &self,
        lease: &Lease,
        w: &runner::Wait,
        progress: &runner::Progress,
    ) -> runner::Result<runner::Wait> {
        if !w.read
            && let Some(row) = self
                .store
                .db
                .collection::<McpProgramRun>(RUNS)
                .find_one(
                    doc! {"_id":&lease.id,"caller":&lease.caller.key,"generation":lease.generation,
                    "fingerprint":&lease.fingerprint,"state":"waiting"},
                )
                .await
                .map_err(Error::from)?
        {
            let saved = wait(self.store.wait(&row).await?)?;
            if saved.position != w.position || saved.pending.reference != w.pending.reference {
                return Err(Error::LeaseLost.into());
            }
            return Ok(saved);
        }
        let decision = decision(w)?;
        let expiry = DateTime::from_millis(w.pending.expires_ms as i64);
        let stored = self
            .store
            .park(
                lease,
                w.position as i32,
                &decision,
                expiry,
                Some(&checkpoint_progress(progress)),
            )
            .await?;
        Ok(wait(stored)?)
    }

    async fn resume(
        &self,
        program: &Program,
        input: &Data,
        w: &runner::Wait,
    ) -> runner::Result<runner::Selected<Lease>> {
        let invocation = self.invocation(program, input);
        let stored = self.bound_wait(&invocation, w).await?;
        let lease = self
            .store
            .resume(&self.caller, &invocation, &stored)
            .await?;
        Ok(runner::Selected {
            id: lease.id.clone(),
            lease,
        })
    }

    async fn stop(
        &self,
        program: &Program,
        input: &Data,
        w: &runner::Wait,
        out: &Output,
    ) -> runner::Result<()> {
        let invocation = self.invocation(program, input);
        let fingerprint = self.store.fingerprint(&self.caller, &invocation);
        let stored = self.bound_wait(&invocation, w).await?;
        self.store
            .transact(
                &self.caller,
                (&self.caller, &fingerprint, &stored, out),
                |store, tx, &(caller, fingerprint, expected, out)| {
                    Box::pin(async move {
                        let mut slots = store.slots(caller, tx).await?;
                        let mut filter = doc! {
                            "_id": &expected.id, "caller": &caller.key,
                            "owner_id": &caller.owner_id, "fingerprint": fingerprint,
                            "state": "waiting", "wait_expires_at": expected.expires_at
                        };
                        let mut row = store
                            .db
                            .collection::<McpProgramRun>(RUNS)
                            .find_one(filter.clone())
                            .session(&mut *tx)
                            .await?
                            .ok_or(Error::RunClosed)?;
                        let current = store.wait(&row).await?;
                        if current.position != expected.position
                            || current.decision != expected.decision
                        {
                            return Err(Error::RunClosed);
                        }
                        filter.insert("generation", row.generation);
                        if out.unknown() {
                            store.unknown(&mut row).await?;
                        } else {
                            row.operation_digest = None;
                            store.terminal(&mut row, RunState::Error, out).await?;
                        }
                        store.assign(&mut slots, &row, tx).await?;
                        store.write(filter, &row, tx).await
                    })
                },
            )
            .await
            .map_err(Into::into)
    }

    async fn renew(&self, lease: &Lease) -> runner::Result<()> {
        self.store.keep_alive(lease).await.map_err(Into::into)
    }
    async fn history(
        &self,
        lease: &Lease,
        program: &Program,
        input: &Data,
    ) -> runner::Result<runner::History> {
        let h = self.store.load_history::<runner::Progress>(lease).await?;
        let saved = h.invocation.program;
        if h.invocation.input != *input
            || saved.language != program.language
            || saved.source != program.source
            || saved.bindings != program.bindings
            || h.invocation.authority != self.authority
        {
            return Err(runner::Failure("replay_mismatch"));
        }
        let mut progress = h.checkpoint.unwrap_or_default();
        for (n, answer) in h.buffered {
            progress.ready.push((n, runner::Reply::Known(answer)));
        }
        for (i, p) in h.journal.iter().enumerate() {
            let n = i as u32 + 1;
            if p.state == PositionState::Prepared
                && p.request.effect == Effect::Read
                && p.request.remaining_budget["pending_attempt"] == p.attempt
                && let Some(d) = &p.decision
            {
                progress.ready.retain(|(pos, _)| *pos != n);
                progress.ready.push((n, runner::Reply::Wait(pending(d)?.0)));
            }
        }
        let counts = Counts {
            calls: h.replays.last().map_or(0, |r| r.replay.issued),
            changes: h.changes as u32,
            fuel: h.fuel as u64,
        };
        Ok(runner::History {
            prelude: Some(saved.prelude),
            boundaries: h
                .replays
                .into_iter()
                .map(|b| runner::Boundary {
                    after_entries: b.after_entries,
                    identity: b.code_id,
                    replay: b.replay,
                })
                .collect(),
            dispatching: h
                .journal
                .iter()
                .position(|p| p.state == PositionState::Dispatching)
                .map(|n| n as u32 + 1),
            entries: h.entries,
            prepared: h
                .journal
                .into_iter()
                .enumerate()
                .map(|(i, p)| {
                    Ok(runner::Prepared {
                        continuation: p
                            .decision
                            .as_ref()
                            .map(pending)
                            .transpose()?
                            .map(|(pending, _)| pending),
                        attempt: p.attempt as u32,
                        request: program_engine::Request {
                            n: i as u32 + 1,
                            name: p.request.name,
                            args: p.request.arguments,
                        },
                        binding: runner::Binding {
                            read: p.request.effect == Effect::Read,
                            connection: p.request.connection,
                            destination: p.request.destination,
                            operation: p.request.operation,
                            generations: p.request.generations,
                        },
                    })
                })
                .collect::<Result<_>>()?,
            progress,
            fuel_used: h.steps as u64,
            counts,
        })
    }
    async fn checkpoint(
        &self,
        lease: &Lease,
        id: &CodeId,
        turn: &runner::Turn,
        progress: &runner::Progress,
    ) -> runner::Result<()> {
        self.store
            .checkpoint(lease, id, turn, &checkpoint_progress(progress))
            .await
            .map_err(Into::into)
    }
    async fn charge_check(&self, lease: &Lease, fuel: u64) -> runner::Result<()> {
        self.store
            .edit(lease, fuel, |_, row, &cost| {
                Box::pin(async move {
                    row.steps = runner::rules::charge_fuel(row.steps as u64, cost)
                        .ok_or(Error::FuelLimit)? as i64;
                    Ok(())
                })
            })
            .await
            .map_err(Into::into)
    }
    async fn prepare(&self, lease: &Lease, call: &runner::Prepared) -> runner::Result<()> {
        self.store
            .record_prepared(lease, call.request.n as i32, &request(call))
            .await
            .map_err(Into::into)
    }
    async fn progress(&self, lease: &Lease, progress: &runner::Progress) -> runner::Result<()> {
        // All reads in a group share a single run slot. Release it only
        // after the last reply and only if no card remains buffered.
        let reserve = progress.reads.iter().any(|(n, _)| {
            !progress
                .ready
                .iter()
                .any(|(pos, reply)| pos == n && !matches!(reply, runner::Reply::Wait(_)))
        });
        self.store
            .edit_with_slot(lease, progress, Some(reserve), |store, row, &value| {
                Box::pin(async move {
                    let revision = row
                        .checkpoint
                        .as_ref()
                        .ok_or(Error::InvalidTransition)?
                        .revision
                        + 1;
                    for (n, reply) in &value.ready {
                        let i = n.checked_sub(1).ok_or(Error::InvalidTransition)? as usize;
                        let pos = row.journal.get(i).ok_or(Error::InvalidTransition)?;
                        match reply {
                            runner::Reply::Known(answer)
                                if pos.state != PositionState::Answered =>
                            {
                                store.buffer_read(row, *n as i32, answer).await?;
                            }
                            runner::Reply::Stopped(runner::Stop::TimeLimit)
                                if pos.state == PositionState::Answered =>
                            {
                                // A cancelled write committed before the timeout checkpoint.
                                return Err(Error::LeaseLost);
                            }
                            runner::Reply::Stopped(runner::Stop::AnswersTooLarge)
                                if pos.state == PositionState::Answered
                                    && pos.effect == Effect::Read =>
                            {
                                // An earlier arrival displaced this buffered value.
                                // Its terminal size disposition now lives in the
                                // checkpoint and it has never had an answer event.
                                if i + row.journal.len() < row.history.len() {
                                    return Err(Error::InvalidTransition);
                                }
                                let mut payload = store.payload(row, i).await?;
                                payload.answer = None;
                                store.replace_payload(row, i, &payload).await?;
                                row.journal[i].state = PositionState::Prepared;
                                row.journal[i].bytes = 0;
                            }
                            _ => {}
                        }
                    }
                    row.checkpoint = Some(
                        store
                            .seal(row, "checkpoint", 0, revision, &checkpoint_progress(value))
                            .await?,
                    );
                    Ok(())
                })
            })
            .await
            .map_err(Into::into)
    }
    async fn mark(&self, lease: &Lease, call: &runner::Prepared) -> runner::Result<()> {
        let digest = self.store.change_digest(&self.caller, &request(call));
        if self.store.unresolved_change(&self.caller, &digest).await? {
            return Err(Error::OutcomeUnknown.into());
        }
        self.store
            .mark_dispatching(lease, call.request.n as i32, call.attempt as i32)
            .await
            .map_err(Into::into)
    }
    async fn stop_unsent(&self, lease: &Lease, n: u32, out: &Output) -> runner::Result<()> {
        self.store
            .edit(lease, (n, out), |store, row, &(n, out)| {
                Box::pin(async move {
                    let p = row
                        .journal
                        .get_mut(n as usize - 1)
                        .ok_or(Error::InvalidTransition)?;
                    if p.state != PositionState::Dispatching {
                        return Err(Error::InvalidTransition);
                    }
                    p.state = PositionState::NotSent;
                    row.changes -= 1;
                    row.operation_digest = None;
                    store.terminal(row, RunState::Error, out).await
                })
            })
            .await
            .map_err(Into::into)
    }

    async fn refuse(&self, lease: &Lease, n: u32, refusal: &Data) -> runner::Result<()> {
        self.store
            .release_marker(lease, n as i32, refusal)
            .await
            .map_err(Into::into)
    }
    async fn unknown(&self, lease: &Lease, n: u32) -> runner::Result<()> {
        self.store
            .settle_unknown(lease, n as i32)
            .await
            .map_err(Into::into)
    }
    async fn answer(&self, lease: &Lease, n: u32, answer: &Answer) -> runner::Result<()> {
        self.store
            .settle_answered(lease, n as i32, answer)
            .await
            .map_err(Into::into)
    }
    async fn finish_read_timeout(&self, lease: &Lease, n: u32, out: &Output) -> runner::Result<()> {
        self.store
            .finish_read_timeout(lease, n as i32, out)
            .await
            .map_err(Into::into)
    }
    async fn finish(&self, lease: &Lease, out: &Output) -> runner::Result<()> {
        self.store
            .finish(
                lease,
                if out.error {
                    RunState::Error
                } else {
                    RunState::Done
                },
                out,
            )
            .await
            .map_err(Into::into)
    }
}

impl Store<'_> {
    // Only a keyed comparison survives clearing the encrypted payload.
    pub(super) fn access_digest(&self, caller: &str, generations: &Value) -> String {
        self.digest(
            b"mcp-program-access",
            json!([caller, self.access, generations]),
        )
    }

    pub fn bind_access(&mut self, caller: &Caller, visible: impl Iterator<Item = Value>) {
        self.visible = Some(
            visible
                .map(|g| self.access_digest(&caller.key, &g))
                .collect(),
        );
    }

    pub(super) fn check_access(&self, run: &McpProgramRun) -> Result<()> {
        if let Some(access) = &self.visible
            && run
                .journal
                .iter()
                .any(|p| !p.access_digest.as_ref().is_some_and(|d| access.contains(d)))
        {
            return Err(Error::AccessChanged);
        }
        Ok(())
    }

    pub async fn delivery(&self, caller: &Caller, id: &str) -> Result<()> {
        let run = self
            .db
            .collection::<McpProgramRun>(RUNS)
            .find_one(doc! {"_id":id,"caller":&caller.key,"owner_id":&caller.owner_id})
            .await?
            .ok_or(Error::RunNotFound)?;
        self.check_access(&run)
    }

    pub(super) async fn audit_transition(
        &self,
        run: &McpProgramRun,
        tx: &mut ClientSession,
    ) -> Result<()> {
        if matches!(run.state, RunState::Running | RunState::Interrupted) {
            return Ok(());
        }
        // The terminal write discards the sealed source. Read it from the
        // transaction snapshot so expiry and takeover use the same evidence.
        let prior = self
            .db
            .collection::<McpProgramRun>(RUNS)
            .find_one(doc! {"_id":&run.id})
            .session(&mut *tx)
            .await?
            .ok_or(Error::LeaseLost)?;
        let (program, authority, _): (Program, Value, Value) = self
            .open(&prior, "program", 0, prior.program.as_ref())
            .await?;
        let actor = self
            .actor
            .clone()
            .unwrap_or_else(|| audit_service::AuditActor {
                user_id: run.owner_id.clone(),
                api_key_id: authority["key"].as_str().map(str::to_owned),
                ip_address: authority["_audit"]["ip"].as_str().map(str::to_owned),
                user_agent: authority["_audit"]["client"].as_str().map(str::to_owned),
                api_key_name: authority["_audit"]["name"].as_str().map(str::to_owned),
            });
        let mut data = json!({"run":run.id,"calls":run.calls,"changes":run.changes});
        let event = if run.state == RunState::Waiting {
            data["call"] = json!(self.wait(run).await?.position);
            "mcp_program_waiting"
        } else {
            data["source_sha256"] = json!(hex::encode(Sha256::digest(program.source.as_bytes())));
            data["outcome"] = json!(run.state);
            "mcp_program_finished"
        };
        audit_service::log_actor_event_in_transaction(self.db, tx, &actor, event, data).await?;
        Ok(())
    }
}
// The ordinary card writer invokes this hook inside its own transaction.
// A handler-local context distinguishes a tool occurrence from user input.
struct Occurrence {
    state: crate::AppState,
    lease: Lease,
    active: runner::ActiveTime,
    n: u32,
    attempt: u32,
    read: bool,
    limit: std::sync::atomic::AtomicBool,
    actor: audit_service::AuditActor,
}

tokio::task_local! {
    static OCCURRENCE: Occurrence;
}

// The outer header starts at ingress. Each inner wait starts now and
// gets its own owner timeout and the remaining active-time allowance.
pub(super) fn call_wait_budget(
    now: chrono::DateTime<chrono::Utc>,
    available_ms: u64,
) -> super::super::approval_service::WaitBudget {
    use super::super::approval_service::{WaitBudget, connected_budget_deadline};
    let available = available_ms as i64;
    let remaining = connected_budget_deadline(300)
        .map_or(available, |d| (d - now).num_milliseconds().min(available))
        .max(0);
    let seconds = ((remaining + 999) / 1000) as u32;
    WaitBudget {
        received_at: now - chrono::Duration::milliseconds(i64::from(seconds) * 1000 - remaining),
        seconds,
    }
}

pub(crate) async fn dispatch<F: std::future::Future>(
    state: &crate::AppState,
    lease: &Lease,
    p: &runner::Prepared,
    active: runner::ActiveTime,
    actor: audit_service::AuditActor,
    f: F,
) -> (F::Output, bool) {
    let context = Occurrence {
        state: state.clone(),
        lease: lease.clone(),
        active,
        n: p.request.n,
        attempt: p.attempt,
        read: p.binding.read,
        limit: Default::default(),
        actor,
    };
    use super::super::approval_service::CONNECTED_WAIT_BUDGET;
    let now = chrono::Utc::now();
    let budget = call_wait_budget(
        now,
        context.active.wait_budget_ms(now.timestamp_millis() as u64),
    );
    OCCURRENCE
        .scope(context, async {
            let reply = CONNECTED_WAIT_BUDGET.scope(budget, f).await;
            (
                reply,
                OCCURRENCE.with(|c| c.limit.load(std::sync::atomic::Ordering::Relaxed)),
            )
        })
        .await
}

pub(crate) async fn bind_card(
    tx: &mut ClientSession,
    reason: runner::Reason,
    id: &str,
    expires: chrono::DateTime<chrono::Utc>,
    background: bool,
) -> crate::errors::AppResult<()> {
    let Ok((state, lease, n, attempt, read, active)) = OCCURRENCE.try_with(|c| {
        (
            c.state.clone(),
            c.lease.clone(),
            c.n,
            c.attempt,
            c.read,
            c.active.clone(),
        )
    }) else {
        return Ok(());
    };
    let mut store = Store::new(&state);
    store.actor = Some(OCCURRENCE.with(|c| c.actor.clone()));
    let pending = runner::Pending {
        reason,
        reference: id.to_owned(),
        expires_ms: expires.timestamp_millis().max(0) as u64,
        background,
        assistant_proposal: false,
    };
    let wait = runner::Wait {
        id: lease.id.clone(),
        position: n,
        pending,
        read,
        counts: Counts::default(),
    };
    let result = store.capture(&lease, &wait, attempt, active, tx).await;
    if matches!(result, Err(Error::WaitingLimit)) {
        OCCURRENCE.with(|c| c.limit.store(true, std::sync::atomic::Ordering::Relaxed));
    }
    result.map_err(|error| match error {
        Error::Transient(source) => AppError::DatabaseError(source),
        _ => AppError::Conflict("Cannot reserve this program decision".into()),
    })
}

impl Store<'_> {
    async fn capture(
        &self,
        lease: &Lease,
        wait: &runner::Wait,
        attempt: u32,
        active: runner::ActiveTime,
        tx: &mut ClientSession,
    ) -> Result<()> {
        erasure_admission::fence_in_session(self.db, &lease.caller.owner_id, tx).await?;
        let mut slots = self.slots(&lease.caller, tx).await?;
        let mut row = self
            .db
            .collection::<McpProgramRun>(RUNS)
            .find_one(lease.filter())
            .session(&mut *tx)
            .await?
            .ok_or(Error::LeaseLost)?;
        let i = wait.position as usize - 1;
        let read = wait.read;
        let position = row.journal.get(i).ok_or(Error::InvalidTransition)?;
        if position.attempt != attempt as i32
            || (read
                && (position.effect != Effect::Read || position.state != PositionState::Prepared))
            || (!read && position.state != PositionState::Dispatching)
        {
            return Err(Error::InvalidTransition);
        }
        let expiry = DateTime::from_millis(wait.pending.expires_ms as i64).min(row.expires_at);
        if expiry <= slots.updated_at {
            return Err(Error::InvalidTransition);
        }
        let checkpoint = row.checkpoint.as_ref().ok_or(Error::InvalidTransition)?;
        let mut progress: runner::Progress =
            self.open(&row, "checkpoint", 0, Some(checkpoint)).await?;
        let elapsed = active.elapsed(runner::Clock::now_ms(&runner::SystemClock));
        progress.active_ms = progress.active_ms.max(elapsed);
        row.checkpoint = Some(
            self.seal(&row, "checkpoint", 0, checkpoint.revision + 1, &progress)
                .await?,
        );
        let mut payload = self.payload(&row, i).await?;
        payload.decision = Some(decision(wait)?);
        payload.request.remaining_budget = json!({"pending_attempt":attempt});
        self.replace_payload(&mut row, i, &payload).await?;
        // The marker or read schedule owns this place before entering
        // the card writer. A parallel read keeps the original lease.
        if !slots.waiting.contains(&row.id) {
            return Err(Error::WaitingLimit);
        }
        if !read {
            row.changes -= 1;
            if !wait.pending.background {
                row.operation_digest = None;
            }
            row.journal[i].state = PositionState::Waiting;
            row.state = RunState::Waiting;
            row.lease_token = None;
            row.lease_expires_at = None;
            row.wait_expires_at = Some(expiry);
            self.assign(&mut slots, &row, tx).await?;
        }
        self.write(lease.filter(), &row, tx).await
    }
}

pub(crate) fn call_timer() -> Option<runner::ActiveTime> {
    OCCURRENCE.try_with(|c| c.active.clone()).ok()
}

/// The independent approval worker takes ownership at transaction commit.
/// Synchronous sends take ownership at the common forwarding boundary.
pub(crate) fn dispatching() {
    let _ = super::super::service_tool_outcome::PROGRAM_CALL.try_with(|slot| {
        let mut call = slot.borrow_mut();
        if let Some(timer) = &call.timer {
            timer.dispatching();
        }
        call.result.disposition = super::super::service_tool_outcome::Disposition::Failed;
    });
}

pub(crate) fn require_wait_budget(
    end: chrono::DateTime<chrono::Utc>,
) -> crate::errors::AppResult<()> {
    if super::super::service_tool_outcome::program_active()
        && end
            < chrono::Utc::now()
                + chrono::Duration::seconds(runner::limits::DEFAULT.min_wait_seconds)
    {
        use super::super::service_tool_outcome::{PROGRAM_CALL, StopReason};
        PROGRAM_CALL
            .with(|slot| slot.borrow_mut().result.stop_reason = Some(StopReason::TimeLimit));
        return Err(AppError::ApprovalUnsupported);
    }
    Ok(())
}

pub(crate) async fn connected_wait() -> crate::errors::AppResult<Option<runner::ConnectedPause>> {
    let Ok((db, actor, data, clock)) = OCCURRENCE.try_with(|c| {
        (
            c.state.db.clone(),
            c.actor.clone(),
            json!({"run":c.lease.id,"call":c.n}),
            c.active.clone(),
        )
    }) else {
        return Ok(None);
    };
    audit_service::log_actor_event(db, &actor, "mcp_program_waiting", Some(data)).await?;
    Ok(Some(clock.pause()))
}

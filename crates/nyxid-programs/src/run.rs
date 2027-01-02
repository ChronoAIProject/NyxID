//! The only side effects of a replay are journal writes. Each tool entry
//! follows a verified frontier and a durable scheduling transition.
use crate::{
    answer::{self, Audience, Counts, Output},
    rules::{self, Action, Call, Decision, Disposition, Effect, Event, State},
    *,
};
use futures::{StreamExt, stream};
use program_engine::{Data, Entry, Outcome, Program, Replay, Request};
use serde_json::Value;
use tokio::time::{Duration, Instant, timeout, timeout_at};

const MISMATCH: Failure = Failure("replay_mismatch");
const TIME: Failure = Failure("time_limit");
const FUEL: Failure = Failure("fuel_limit");
const STORAGE: Failure = Failure("storage_unavailable");
const INVALID: Failure = Failure("invalid_input");
const CLOSE_GRACE: Duration = Duration::from_secs(2);

// Distinguish a cancelled answer write from a confirmed one that used
// the last active time. Only a confirmed checkpoint can stand in for a close.
enum ReceiptStage {
    Pending,
    Writing,
    Answered,
    Checkpointed,
}

pub struct Input {
    source: String,
    selector: Selector,
}

pub fn parse(args: &Value) -> std::result::Result<Input, Output> {
    let invalid = || Output::error(INVALID.0);
    if args.get("program").is_some() {
        return Err(Output::invalid_program());
    }
    let object = args.as_object().ok_or_else(invalid)?;
    if object.keys().any(|k| !matches!(k.as_str(), "code" | "run")) {
        return Err(invalid());
    }
    let code = args["code"]
        .as_str()
        .filter(|s| s.len() <= limits::DEFAULT.source && !s.trim().is_empty())
        .ok_or_else(invalid)?;
    let selector = match args.get("run") {
        None => Selector::Latest,
        Some(Value::String(s)) if s == "new" => Selector::New,
        Some(Value::String(s)) if s.len() == 36 => {
            Selector::Id(uuid::Uuid::parse_str(s).map_err(|_| invalid())?)
        }
        _ => return Err(invalid()),
    };
    Ok(Input {
        source: code.into(),
        selector,
    })
}

pub struct Runner<'a, J, T, C> {
    pub journal: &'a J,
    pub tools: &'a T,
    pub clock: &'a C,
    pub audience: Audience,
}

struct Execution<'a, L> {
    selected: &'a Selected<L>,
    program: Program,
    input: &'a Data,
    history: History,
    calls: Vec<Call>,
    fed: u32,
    bytes: u64,
    active: ActiveTime,
    charged: std::collections::BTreeSet<u32>,
    position: Option<u32>,
    ended: bool,
    parked: bool,
}

impl<L> Execution<'_, L> {
    fn id(&self) -> &str {
        &self.selected.id
    }
    fn lease(&self) -> &L {
        &self.selected.lease
    }
    fn counts(&self) -> Counts {
        self.history.counts
    }

    // A closing write may have stalled after the exhaustion checkpoint.
    // Only the next unanswered position can still own that timeout.
    fn timed_out_read(&self) -> Option<u32> {
        let h = &self.history;
        if h.dispatching.is_some() || h.progress.active_ms < self.active.limits.active_ms {
            return None;
        }
        let i = h.entries.len().checked_sub(h.prepared.len())?;
        let p = h.prepared.get(i)?;
        let n = p.request.n;
        (n as usize == i + 1
            && p.binding.read
            && p.continuation.as_ref().is_some_and(Pending::receipt_only)
            && h.progress
                .ready
                .iter()
                .any(|(pos, reply)| *pos == n && matches!(reply, Reply::Stopped(Stop::TimeLimit))))
        .then_some(n)
    }

    // A resumed read may precede answers already held for this group.
    // An earlier pending answer can change which position crosses the
    // cumulative limit. Count the contiguous prefix before feeding it.
    fn check_group(&mut self) -> Result<()> {
        let mut used = self.bytes;
        self.history
            .progress
            .ready
            .sort_unstable_by_key(|(n, _)| *n);
        for (offset, (n, reply)) in self.history.progress.ready.iter().enumerate() {
            if *n != self.fed + 1 + offset as u32 {
                break;
            }
            let size = match reply {
                Reply::Wait(_) => break,
                Reply::Stopped(stop) => {
                    self.position = Some(*n);
                    return Err(stop.failure());
                }
                Reply::Known(answer) => answer::bytes(answer),
                Reply::Refused(msg) | Reply::Failed(msg) => msg.len() as u64,
            };
            used = charge_bytes(&self.active.limits, used, size)
                .inspect_err(|_| self.position = Some(*n))?;
        }
        Ok(())
    }

    fn record_time(&mut self, now: u64) {
        self.history.progress.active_ms = self.active.elapsed(now);
    }

    fn charge_time(&mut self, now: u64) -> Result<u64> {
        self.record_time(now);
        let used = self.history.progress.active_ms;
        if used == self.active.limits.active_ms {
            return Err(TIME);
        }
        Ok(self.active.limits.active_ms - used)
    }
}

// Even with missing earlier replies, the ordered sum of the known sizes
// is a lower bound. An answer beyond this bound can never be delivered.
// Keep a small stop at its position. check_group resolves the first error
// only after every earlier position has a disposition.
pub(crate) fn bound_buffer(limits: &Limits, mut used: u64, ready: &mut [(u32, Reply)]) {
    ready.sort_unstable_by_key(|(n, _)| *n);
    for (_, reply) in ready {
        let size = match reply {
            Reply::Known(a) => answer::bytes(a),
            Reply::Refused(v) | Reply::Failed(v) => v.len() as u64,
            Reply::Stopped(_) | Reply::Wait(_) => continue,
        };
        if let Ok(total) = charge_bytes(limits, used, size) {
            used = total;
        } else {
            *reply = Reply::Stopped(if size > limits.answer as u64 {
                Stop::AnswerTooLarge
            } else {
                Stop::AnswersTooLarge
            });
        }
    }
}

fn effect(call: &Prepared) -> Effect {
    if call.binding.read {
        Effect::Read
    } else {
        Effect::Change
    }
}

fn disposition(reply: &Reply) -> Disposition {
    match reply {
        Reply::Known(Ok(_)) => Disposition::Answer,
        Reply::Known(Err(_)) => Disposition::ToolError,
        Reply::Refused(_) | Reply::Stopped(_) => Disposition::NotSent,
        Reply::Failed(_) => Disposition::Failed,
        Reply::Wait(p) if p.receipt_only() => Disposition::Background,
        Reply::Wait(_) => Disposition::Wait,
    }
}

fn check_ask(request: &Request, stored: &Request) -> Result<()> {
    if !rules::matches(
        request.n,
        stored.n,
        request.name == stored.name,
        request.args == stored.args || request.args.to_json() == stored.args.to_json(),
    ) {
        return Err(MISMATCH);
    }
    Ok(())
}

fn charge_bytes(limits: &Limits, used: u64, bytes: u64) -> Result<u64> {
    if bytes > limits.answer as u64 {
        return Err(Failure("answer_too_large"));
    }
    rules::charge_answer(used, bytes)
        .filter(|total| *total <= limits.answers as u64)
        .ok_or(Failure("answers_too_large"))
}

fn check_prefix(limits: &Limits, history: &History) -> Result<(u32, u64)> {
    let mut offset = 0;
    let mut issued = 0;
    let mut fed = 0;
    let mut bytes = 0;
    for (i, b) in history.boundaries.iter().enumerate() {
        if b.after_entries != offset {
            return Err(MISMATCH);
        }
        let last = i + 1 == history.boundaries.len();
        if let Outcome::Waiting(asks) = &b.replay.outcome {
            for ask in asks {
                issued += 1;
                if ask.n != issued {
                    return Err(MISMATCH);
                }
                match history.entries.get(offset) {
                    Some(Entry::Ask(stored)) => {
                        check_ask(ask, stored)?;
                        check_ask(
                            ask,
                            &history
                                .prepared
                                .get(issued as usize - 1)
                                .ok_or(MISMATCH)?
                                .request,
                        )?;
                        offset += 1;
                    }
                    None if last => {}
                    _ => return Err(MISMATCH),
                }
            }
            if let Some(Entry::Answer(n, answer)) = history.entries.get(offset) {
                if !rules::accept_answer(*n, fed + 1) || *n > issued {
                    return Err(MISMATCH);
                }
                bytes = charge_bytes(limits, bytes, answer::bytes(answer))?;
                offset += 1;
                fed += 1;
            } else if !last {
                return Err(MISMATCH);
            }
        } else if !last {
            return Err(MISMATCH);
        }
    }
    if offset != history.entries.len() || history.prepared.len() + fed as usize != offset {
        return Err(MISMATCH);
    }
    Ok((fed, bytes))
}

impl<J: Journal, T: Tools<J::Lease>, C: Clock> Runner<'_, J, T, C> {
    pub async fn execute(&self, input: Input, host: Host) -> Output {
        let budget = self.audience.budget(host.limits());
        let output = match self.select(input, host).await {
            Ok(out) => out,
            Err(e) => Output::error(e.0),
        };
        // A host can also supply an already closed result.
        if output.result().to_string().len() <= budget {
            output
        } else {
            Output::error("storage_unavailable")
        }
    }
    async fn select(&self, input: Input, host: Host) -> Result<Output> {
        self.tools.live().await?;
        let policy = host.limits.clone();
        let program = engine::blocking(self.journal.caller(), &policy, move || {
            host.bind(input.source)
        })
        .await?;
        let data = Data::parse(b"{}").map_err(|_| INVALID)?;
        self.tools.live().await?;
        let mut receipt = None;
        let mut receipt_start = None;
        let selected = match self.journal.admit(&program, &data, input.selector).await? {
            Selection::Acquired(s) => s,
            Selection::Waiting(wait) => {
                let pending = &wait.pending;
                // The prompt deadline limits permission to start. A receipt
                // describes work already owned by a separate dispatcher.
                let (resolution, decision) = if pending.receipt_only() {
                    // A completed poll may already read the stored result.
                    // Only the winner resumes and charges this interval.
                    receipt_start = Some(self.clock.now_ms());
                    let r = self.tools.decision(pending).await?;
                    let decision = r.decision;
                    (r, decision)
                } else {
                    let r = if self.clock.now_ms() >= pending.expires_ms {
                        Resolution {
                            decision: Decision::Expired,
                            receipt: None,
                        }
                    } else {
                        self.tools.decision(pending).await?
                    };
                    let decision =
                        rules::resume(r.decision, self.clock.now_ms(), pending.expires_ms);
                    (r, decision)
                };
                let parked = Call {
                    effect: if wait.read {
                        Effect::Read
                    } else {
                        Effect::Change
                    },
                    matched: true,
                    state: if pending.receipt_only() {
                        State::Background
                    } else {
                        State::Waiting
                    },
                };
                let state = rules::step(parked, Event::Resume(decision)).ok_or(MISMATCH)?;
                match state {
                    State::Waiting | State::Background => return answer::waiting(&wait),
                    State::Stopped => {
                        let failure = match decision {
                            Decision::Denied => Failure("denied"),
                            Decision::Expired => Failure("expired"),
                            Decision::Revoked => Failure("authority_changed"),
                            Decision::Cancelled => Failure("cancelled"),
                            _ => return Err(MISMATCH),
                        };
                        let out = answer::failure(
                            &policy,
                            &wait.id,
                            wait.counts,
                            failure,
                            Some(wait.position),
                        );
                        self.journal.stop(&program, &data, &wait, &out).await?;
                        return Ok(out);
                    }
                    State::Prepared | State::Receipt => {
                        self.tools.live().await?;
                        let s = self.journal.resume(&program, &data, &wait).await?;
                        if state == State::Receipt {
                            receipt = Some((wait, Call { state, ..parked }, resolution));
                        }
                        s
                    }
                    _ => return Err(MISMATCH),
                }
            }
            Selection::Closed(out) => {
                self.tools.live().await?;
                return Ok(out);
            }
        };
        let start = receipt_start.unwrap_or_else(|| self.clock.now_ms());
        let mut run = Execution {
            selected: &selected,
            program,
            input: &data,
            history: History::default(),
            calls: vec![],
            fed: 0,
            bytes: 0,
            active: ActiveTime::new(start, policy.clone()),
            charged: Default::default(),
            position: None,
            ended: false,
            parked: false,
        };
        // Poll the same renewal future from lease acquisition through replay.
        // Until the receipt settles, a cancelled writer leaves recovery to the
        // durable marker or answer. It cannot finish an apparently empty run.
        let renewal = self.journal.renew(&selected.lease);
        tokio::pin!(renewal);
        let resumed_receipt = receipt.is_some();
        if let Some((wait, call, resolution)) = receipt {
            let outcome = tokio::select! {
                biased;
                lost = &mut renewal => return Err(lost.err().unwrap_or(STORAGE)),
                result = self.receive(&mut run, wait, call, resolution) => result?,
            };
            if let Some(out) = outcome {
                return Ok(out);
            }
        }
        let result = tokio::select! {
            result = self.drive(&mut run, resumed_receipt) => result,
            lost = &mut renewal => Err(lost.err().unwrap_or(STORAGE)),
        };
        if run.parked {
            self.tools.live().await?;
            return result;
        }
        let output = match rules::finish(&run.calls, run.ended) {
            rules::Finish::AlreadyEnded => result.unwrap_or_else(|err| {
                answer::failure(&policy, run.id(), run.counts(), err, run.position)
            }),
            rules::Finish::Unknown(n) => self.close_unknown(&run, n, None).await?,
            rules::Finish::End => {
                let output = match result {
                    Ok(output) => output,
                    Err(err) if err == STORAGE => return Err(err),
                    Err(err) => answer::failure(&policy, run.id(), run.counts(), err, run.position),
                };
                self.journal.finish(run.lease(), &output).await?;
                output
            }
        };
        self.tools.live().await?;
        Ok(output)
    }

    async fn close_unknown(
        &self,
        run: &Execution<'_, J::Lease>,
        n: u32,
        receipt_deadline: Option<Instant>,
    ) -> Result<Output> {
        let now = Instant::now();
        let remaining = run.active.limits.active_ms - run.active.elapsed(self.clock.now_ms());
        let mut deadline = now + Duration::from_millis(remaining);
        if let Some(end) = receipt_deadline {
            deadline = deadline.min(end);
        }
        if deadline <= now {
            deadline = now + CLOSE_GRACE;
        }
        // A conditional write can reject a stale marker because an answer
        // already committed. Propagate that error. On timeout leave the
        // marker for recovery and report the uncertainty to this caller.
        if let Ok(result) = timeout_at(deadline, self.journal.unknown(run.lease(), n)).await {
            result?;
        }
        Ok(answer::failure(
            &run.active.limits,
            run.id(),
            run.counts(),
            Failure("outcome_unknown"),
            Some(n),
        ))
    }

    // A size failure is a committed disposition too. Release the count only
    // once the journal confirms the refusal, including on that error path.
    async fn settle_answer(
        &self,
        r: &mut Execution<'_, J::Lease>,
        n: u32,
        answer: &Answer,
        refused: bool,
    ) -> Result<()> {
        let result = if refused {
            let Err(message) = answer else {
                return Err(MISMATCH);
            };
            self.journal.refuse(r.lease(), n, message).await
        } else {
            self.journal.answer(r.lease(), n, answer).await
        };
        r.ended = matches!(
            result,
            Err(Failure("answer_too_large" | "answers_too_large"))
        );
        if refused && (result.is_ok() || r.ended) {
            r.history.counts.changes = r.history.counts.changes.checked_sub(1).ok_or(MISMATCH)?;
        }
        result
    }

    async fn close_read_timeout(
        &self,
        r: &mut Execution<'_, J::Lease>,
        n: u32,
        stage: ReceiptStage,
    ) -> Result<Output> {
        let out = answer::failure(&r.active.limits, r.id(), r.counts(), TIME, Some(n));
        let mut checkpointed = matches!(stage, ReceiptStage::Checkpointed);
        let close = async {
            if matches!(stage, ReceiptStage::Writing) {
                // Cancellation can lose the acknowledgement of a committed
                // answer. Leave that answer available to the next lease.
                let stored = self.journal.history(r.lease(), &r.program, r.input).await?;
                if stored
                    .entries
                    .iter()
                    .any(|e| matches!(e, Entry::Answer(i, _) if *i == n))
                {
                    return Err(STORAGE);
                }
            }
            // Only a pending read needs a stop in the replay buffer. An
            // acknowledged answer stays in history and requires a confirmed end.
            if matches!(stage, ReceiptStage::Pending | ReceiptStage::Writing) {
                let progress = &mut r.history.progress;
                progress.active_ms = r.active.limits.active_ms;
                progress.ready.retain(|(i, _)| *i != n);
                progress.ready.push((n, Reply::Stopped(Stop::TimeLimit)));
                self.journal.progress(&r.selected.lease, progress).await?;
                checkpointed = true;
            }
            self.journal.finish_read_timeout(r.lease(), n, &out).await
        };
        match timeout(CLOSE_GRACE, close).await {
            Ok(result) => result?,
            Err(_) if checkpointed => {}
            Err(_) => return Err(STORAGE),
        }
        Ok(out)
    }

    async fn receive(
        &self,
        r: &mut Execution<'_, J::Lease>,
        wait: Wait,
        call: Call,
        resolution: Resolution<'_>,
    ) -> Result<Option<Output>> {
        // The prior balance belongs to the sealed checkpoint. Load it once,
        // then extend that history only after the journal confirms the write.
        r.history = timeout(
            Duration::from_millis(r.active.limits.active_ms),
            self.journal.history(r.lease(), &r.program, r.input),
        )
        .await
        .map_err(|_| STORAGE)??;
        r.active.prior = r.history.progress.active_ms;
        let n = wait.position;
        if r.history.dispatching != (!wait.read).then_some(n) {
            return Err(MISMATCH);
        }
        let remaining = r.active.limits.active_ms - r.active.elapsed(self.clock.now_ms());
        let deadline = Instant::now() + Duration::from_millis(remaining);
        r.position = Some(n);
        let mut stage = ReceiptStage::Pending;
        let result = if remaining == 0 {
            Err(TIME)
        } else {
            let settle = async {
                let receipt = match resolution.receipt {
                    Some(project) => project.await,
                    None => Reply::Failed(answer::failed(None)),
                };
                let state = rules::step(call, Event::Settle(disposition(&receipt)));
                let (value, refused) = match (receipt, state) {
                    (Reply::Refused(message), Some(State::Refused)) if !wait.read => {
                        (Err(message), true)
                    }
                    (Reply::Known(value), Some(State::Answered)) => (value, false),
                    _ if wait.read => (Err(answer::failed(None)), false),
                    _ => return Err(Failure("outcome_unknown")),
                };
                r.charge_time(self.clock.now_ms())?;
                stage = ReceiptStage::Writing;
                self.settle_answer(r, n, &value, refused).await?;
                stage = ReceiptStage::Answered;
                r.history.entries.push(Entry::Answer(n, value));
                r.history.dispatching = None;
                r.charge_time(self.clock.now_ms()).map(|_| ())
            };
            timeout_at(deadline, settle).await.unwrap_or(Err(TIME))
        };
        match result {
            Ok(()) => Ok(None),
            Err(err) if r.ended => Ok(Some(answer::failure(
                &r.active.limits,
                r.id(),
                r.counts(),
                err,
                Some(n),
            ))),
            Err(TIME) if wait.read => self.close_read_timeout(r, n, stage).await.map(Some),
            Err(err) if wait.read => Err(err),
            Err(TIME) if matches!(stage, ReceiptStage::Answered) => {
                // The change is already settled. Its marker no longer exists.
                let out = answer::failure(&r.active.limits, r.id(), r.counts(), TIME, Some(n));
                timeout(CLOSE_GRACE, self.journal.finish(r.lease(), &out))
                    .await
                    .map_err(|_| STORAGE)??;
                Ok(Some(out))
            }
            // The background owner may have sent the change.
            Err(_) => self.close_unknown(r, n, Some(deadline)).await.map(Some),
        }
    }

    async fn restore(&self, r: &mut Execution<'_, J::Lease>) -> Result<Option<Replay>> {
        if let Some(prelude) = r.history.prelude.take() {
            r.program.prelude = prelude;
        }
        if let Some(n) = r.history.dispatching {
            for call in &r.history.prepared {
                let mut step = Call {
                    effect: effect(call),
                    state: State::Prepared,
                    matched: false,
                };
                if call.request.n == n {
                    step.state = State::Dispatching;
                    step.state = rules::step(step, Event::Recover).ok_or(MISMATCH)?;
                }
                r.calls.push(step);
            }
            return Err(Failure("outcome_unknown"));
        }
        if r.history.prepared.len() > r.active.limits.calls
            || r.history
                .progress
                .reads
                .iter()
                .any(|(n, a)| *n == 0 || *a == 0 || *n as usize > r.history.prepared.len())
            || r.history
                .progress
                .ready
                .iter()
                .enumerate()
                .any(|(i, (n, _))| {
                    *n == 0
                        || !r.history.progress.reads.iter().any(|(p, _)| p == n)
                        || r.history.progress.ready[..i].iter().any(|(p, _)| p == n)
                })
        {
            return Err(MISMATCH);
        }
        (r.fed, r.bytes) = check_prefix(&r.active.limits, &r.history)?;
        for b in &r.history.boundaries {
            if r.active.elapsed(self.clock.now_ms()) == r.active.limits.active_ms {
                return Err(TIME);
            }
            let entries = r.history.entries.get(..b.after_entries).ok_or(MISMATCH)?;
            if b.identity.limits.fuel > rules::MAX_REPLAY_FUEL
                || r.history.fuel_used >= r.active.limits.fuel
            {
                return Err(FUEL);
            }
            let mut check_limits = b.identity.limits;
            check_limits.fuel = check_limits
                .fuel
                .min(r.active.limits.fuel - r.history.fuel_used);
            let (id, result) = engine::replay(
                self.journal.caller(),
                &r.program,
                r.input,
                entries,
                check_limits,
                &r.active.limits,
            )
            .await?;
            let cost = result.as_ref().map_or(id.limits.fuel, |x| x.steps);
            self.journal.charge_check(r.lease(), cost).await?;
            r.history.fuel_used = rules::charge_fuel(r.history.fuel_used, cost).ok_or(FUEL)?;
            if check_limits.fuel < b.identity.limits.fuel
                && matches!(
                    &result,
                    Err(program_engine::Error::Steps)
                        | Ok(Replay {
                            outcome: Outcome::Failed(program_engine::Fault::Steps),
                            ..
                        })
                )
            {
                return Err(FUEL);
            }
            if !result.is_ok_and(|current| current.agrees_with(&id, &b.replay, &b.identity)) {
                return Err(MISMATCH);
            }
        }
        r.history.progress.ready.retain(|(n, _)| *n > r.fed);
        r.history.progress.reads.retain(|(n, _)| *n > r.fed);
        for p in &r.history.prepared {
            let n = p.request.n;
            let mut call = Call {
                effect: effect(p),
                state: State::Prepared,
                matched: true,
            };
            if n <= r.fed {
                call.state = State::Answered;
            } else if r.history.progress.reads.contains(&(n, p.attempt)) {
                call.state = rules::step(call, Event::Schedule).ok_or(MISMATCH)?;
                if let Some((_, reply)) = r.history.progress.ready.iter().find(|(i, _)| *i == n) {
                    call.state =
                        rules::step(call, Event::Settle(disposition(reply))).ok_or(MISMATCH)?;
                } else {
                    call.state = rules::step(call, Event::Recover).ok_or(MISMATCH)?;
                    r.history
                        .progress
                        .ready
                        .push((n, Reply::Failed(answer::failed(None))));
                }
            }
            if p.attempt > 1 && !r.history.progress.reads.contains(&(n, p.attempt)) {
                r.history.progress.ready.retain(|(i, _)| *i != n);
                if n > r.fed
                    && p.binding.read
                    && p.continuation.as_ref().is_some_and(|d| d.receipt_only())
                {
                    // A crash between claiming a receipt and recording it
                    // loses a read. The background owner cannot be retried.
                    call.state = rules::step(call, Event::Schedule).ok_or(MISMATCH)?;
                    call.state = rules::step(call, Event::Recover).ok_or(MISMATCH)?;
                    r.history
                        .progress
                        .ready
                        .push((n, Reply::Failed(answer::failed(None))));
                }
            }
            r.calls.push(call);
        }
        r.check_group()?;
        if r.history.boundaries.len() == r.fed as usize {
            return Ok(None);
        }
        Ok(Some(
            r.history.boundaries.last().ok_or(MISMATCH)?.replay.clone(),
        ))
    }

    async fn turn(&self, r: &mut Execution<'_, J::Lease>) -> Result<Replay> {
        let mut limits = program_engine::Limits::CODE;
        limits.program = r.active.limits.source as u64;
        limits.answer = r.active.limits.answer as u64;
        limits.fuel = limits.fuel.min(
            r.active
                .limits
                .fuel
                .checked_sub(r.history.fuel_used)
                .ok_or(FUEL)?,
        );
        if limits.fuel == 0 {
            return Err(FUEL);
        }
        let (id, result) = engine::replay(
            self.journal.caller(),
            &r.program,
            r.input,
            &r.history.entries,
            limits,
            &r.active.limits,
        )
        .await?;
        let cost = result.as_ref().map_or(id.limits.fuel, |x| x.steps);
        let time = r.charge_time(self.clock.now_ms());
        r.history.counts.fuel = cost;
        self.journal
            .checkpoint(r.lease(), &id, &result, &r.history.progress)
            .await?;
        r.history.fuel_used = rules::charge_fuel(r.history.fuel_used, cost).ok_or(FUEL)?;
        time?;
        let replay = result.map_err(|e| match e {
            program_engine::Error::Mismatch { .. } => MISMATCH,
            program_engine::Error::Steps => FUEL,
            program_engine::Error::Memory | program_engine::Error::Depth => Failure("memory_limit"),
            program_engine::Error::AnswerSize => Failure("answer_too_large"),
            program_engine::Error::TotalAnswerSize => Failure("answers_too_large"),
            _ => Failure("engine_unavailable"),
        })?;
        r.history.counts.calls = replay.issued;
        Ok(replay)
    }

    async fn admit_call(&self, r: &mut Execution<'_, J::Lease>, n: u32) -> Result<()> {
        if r.charged.insert(n) {
            let remaining = r.charge_time(self.clock.now_ms())?;
            tokio::time::timeout(
                std::time::Duration::from_millis(remaining),
                self.tools.admit_call(),
            )
            .await
            .map_err(|_| TIME)??;
            r.charge_time(self.clock.now_ms())?;
        }
        Ok(())
    }

    async fn drive(
        &self,
        r: &mut Execution<'_, J::Lease>,
        resumed_receipt: bool,
    ) -> Result<Output> {
        if !resumed_receipt {
            r.history = self.journal.history(r.lease(), &r.program, r.input).await?;
            r.active.prior = r.history.progress.active_ms;
            if let Some(n) = r.timed_out_read() {
                r.ended = true;
                return self
                    .close_read_timeout(r, n, ReceiptStage::Checkpointed)
                    .await;
            }
        }
        let mut restored = self.restore(r).await?;
        r.position = None;
        let bindings = r.program.bindings.to_json();
        let names = bindings.as_array().ok_or(MISMATCH)?;
        loop {
            self.tools.live().await?;
            r.charge_time(self.clock.now_ms())?;
            let replay = match restored.take() {
                Some(t) => t,
                None => self.turn(r).await?,
            };
            r.charge_time(self.clock.now_ms())?;
            let Outcome::Waiting(asks) = &replay.outcome else {
                return Ok(answer::terminal(
                    &r.active.limits,
                    r.id(),
                    r.counts(),
                    &replay,
                    &r.history.entries,
                    self.audience,
                ));
            };
            for ask in asks {
                r.position = Some(ask.n);
                if ask.n == 0 || ask.n as usize > r.active.limits.calls {
                    return Err(Failure("call_limit"));
                }
                if let Some(p) = r.history.prepared.get(ask.n as usize - 1) {
                    check_ask(ask, &p.request)?;
                    continue;
                }
                if ask.n as usize != r.calls.len() + 1 {
                    return Err(MISMATCH);
                }
                if ask.name.len() > r.active.limits.name
                    || ask.args.len() > r.active.limits.arguments
                    || !ask.args.as_str().starts_with('{')
                {
                    return Err(Failure("invalid_arguments"));
                }
                if !names.iter().any(|b| b[0] == ask.name) {
                    return Err(Failure("invalid_binding"));
                }
                self.admit_call(r, ask.n).await?;
                let prepared = Prepared {
                    request: ask.clone(),
                    binding: self.tools.prepare(ask).await?,
                    attempt: 1,
                    continuation: None,
                };
                self.journal.prepare(r.lease(), &prepared).await?;
                r.calls.push(Call {
                    effect: effect(&prepared),
                    state: State::Prepared,
                    matched: true,
                });
                r.history.prepared.push(prepared);
                r.history.entries.push(Entry::Ask(ask.clone()));
            }
            let checked = replay.issued as usize == r.calls.len()
                && replay.open.iter().copied().eq(r.fed + 1..=replay.issued);
            loop {
                r.position = Some(r.fed + 1);
                let action = rules::next(&r.calls, r.fed, checked, r.ended);
                match action {
                    Action::Await(n) => {
                        let Some((_, Reply::Wait(p))) =
                            r.history.progress.ready.iter().find(|(i, _)| *i == n)
                        else {
                            return Err(MISMATCH);
                        };
                        let pending = p.clone();
                        return self.park(r, n, pending).await;
                    }
                    Action::Reads { first, count } => self.reads(r, first, count).await?,
                    Action::Mark(marker) => {
                        if let Some(output) = self.change(r, marker).await? {
                            return Ok(output);
                        }
                    }
                    Action::Unknown(_) => return Err(Failure("outcome_unknown")),
                    Action::Feed(n) => {
                        if !rules::accept_answer(n, r.fed + 1) {
                            return Err(MISMATCH);
                        }
                        let ready = &mut r.history.progress.ready;
                        let i = ready.iter().position(|(p, _)| *p == n).ok_or(MISMATCH)?;
                        let answer = match ready.remove(i).1 {
                            Reply::Known(answer) => answer,
                            Reply::Wait(_) => return Err(MISMATCH),
                            Reply::Stopped(stop) => return Err(stop.failure()),
                            Reply::Failed(msg) | Reply::Refused(msg) => Err(msg),
                        };
                        r.bytes = charge_bytes(&r.active.limits, r.bytes, answer::bytes(&answer))?;
                        if r.calls[n as usize - 1].effect == Effect::Read {
                            self.settle_answer(r, n, &answer, false).await?;
                            r.charge_time(self.clock.now_ms())?;
                        }
                        r.history.entries.push(Entry::Answer(n, answer));
                        r.history.progress.reads.retain(|(pos, _)| *pos != n);
                        r.fed = n;
                        r.position = None;
                        break;
                    }
                    Action::Mismatch => return Err(MISMATCH),
                    _ => return Err(Failure("programs_unavailable")),
                }
            }
        }
    }

    async fn check_continuation(&self, p: &Prepared) -> Result<()> {
        if let Some(pending) = &p.continuation {
            if pending.receipt_only() {
                return Err(MISMATCH);
            }
            let grant = self.tools.decision(pending).await?;
            match rules::resume(grant.decision, self.clock.now_ms(), pending.expires_ms) {
                Decision::Approved => (),
                Decision::Denied => return Err(Failure("denied")),
                Decision::Expired => return Err(Failure("expired")),
                Decision::Cancelled => return Err(Failure("cancelled")),
                _ => return Err(Failure("authority_changed")),
            }
        } else if p.attempt != 1 {
            return Err(MISMATCH);
        }
        Ok(())
    }

    async fn park(
        &self,
        r: &mut Execution<'_, J::Lease>,
        n: u32,
        pending: Pending,
    ) -> Result<Output> {
        let change = r.calls[n as usize - 1].effect == Effect::Change;
        let mut counts = r.counts();
        if change {
            counts.changes -= 1;
        }
        let wait = Wait {
            id: r.id().into(),
            position: n,
            pending,
            counts,
            read: !change,
        };
        // Persist the wait even at the limit. The next lease checks the balance.
        r.record_time(self.clock.now_ms());
        let saved = match self
            .journal
            .park(r.lease(), &wait, &r.history.progress)
            .await
        {
            // The database clock can reach the deadline while parking.
            // The adapter has already committed this terminal disposition.
            Err(Failure("run_closed")) => {
                r.ended = true;
                return Ok(answer::failure(
                    &r.active.limits,
                    r.id(),
                    counts,
                    Failure("expired"),
                    Some(n),
                ));
            }
            Err(e @ Failure("outcome_unknown")) => {
                r.ended = true;
                return Ok(answer::failure(
                    &r.active.limits,
                    r.id(),
                    r.counts(),
                    e,
                    Some(n),
                ));
            }
            other => other?,
        };
        r.parked = true;
        answer::waiting(&saved)
    }

    async fn change(
        &self,
        r: &mut Execution<'_, J::Lease>,
        marker: rules::Marker,
    ) -> Result<Option<Output>> {
        let n = rules::position(&marker);
        let index = n as usize - 1;
        r.charge_time(self.clock.now_ms())?;
        self.admit_call(r, n).await?;
        let p = &r.history.prepared[index];
        self.tools.live().await?;
        if self.tools.prepare(&p.request).await? != p.binding {
            return Err(Failure("authority_changed"));
        }
        self.check_continuation(p).await?;
        r.charge_time(self.clock.now_ms())?;
        let p = &r.history.prepared[index];
        self.journal.mark(r.lease(), p).await?;
        let permit = rules::marked(marker, true).ok_or(STORAGE)?;
        let call = r.calls[index];
        r.calls[index].state = rules::step(call, Event::Marked).ok_or(STORAGE)?;
        r.history.counts.changes += 1;
        // A slow marker commit can outlive authority or the active budget.
        // No handler has been entered, so a definite stop can release it.
        let live = self.tools.live().await;
        let time = match live.and_then(|_| {
            let now = self.clock.now_ms();
            if let Some(grant) = &r.history.prepared[index].continuation
                && rules::resume(Decision::Approved, now, grant.expires_ms) == Decision::Expired
            {
                return Err(Failure("expired"));
            }
            r.charge_time(now)
        }) {
            Ok(time) => time,
            Err(reason) => {
                let mut counts = r.counts();
                counts.changes -= 1;
                let out = answer::failure(&r.active.limits, r.id(), counts, reason, Some(n));
                self.journal.stop_unsent(r.lease(), n, &out).await?;
                r.ended = true;
                return Ok(Some(out));
            }
        };
        let send = rules::send(permit);
        let clock = r.active.for_call();
        let reply = clock
            .timed(
                time,
                self.tools.call(
                    r.lease(),
                    &r.history.prepared[send as usize - 1],
                    clock.clone(),
                ),
            )
            .await;
        let state =
            rules::step(r.calls[index], Event::Settle(disposition(&reply))).ok_or(MISMATCH)?;
        let settled = match &reply {
            Reply::Stopped(stop) => {
                let mut counts = r.counts();
                counts.changes -= 1;
                let out =
                    answer::failure(&r.active.limits, r.id(), counts, stop.failure(), Some(n));
                self.journal.stop_unsent(r.lease(), n, &out).await?;
                r.ended = true;
                return Ok(Some(out));
            }
            Reply::Wait(p) => return self.park(r, n, p.clone()).await.map(Some),
            Reply::Known(a) => self.settle_answer(r, n, a, false).await,
            Reply::Refused(msg) => self.settle_answer(r, n, &Err(msg.clone()), true).await,
            Reply::Failed(_) => return Err(Failure("outcome_unknown")),
        };
        // Until durable settlement, any failure leaves the change in flight.
        if let Err(err) = settled {
            return Err(if r.ended {
                err
            } else {
                Failure("outcome_unknown")
            });
        }
        r.calls[index].state = state;
        r.charge_time(self.clock.now_ms())?;
        r.history.progress.ready.push((n, reply));
        Ok(None)
    }

    async fn reads(&self, r: &mut Execution<'_, J::Lease>, first: u32, count: u32) -> Result<()> {
        let end = first + count.min(r.active.limits.reads as u32) - 1;
        for n in first..=end {
            self.admit_call(r, n).await?;
            let call = &mut r.calls[n as usize - 1];
            call.state = rules::step(*call, Event::Schedule).ok_or(MISMATCH)?;
        }
        r.charge_time(self.clock.now_ms())?;
        let meter = r.active.clone();
        let active = &meter;
        r.history
            .progress
            .reads
            .retain(|(n, _)| *n < first || *n > end);
        for n in first..=end {
            r.history
                .progress
                .reads
                .push((n, r.history.prepared[n as usize - 1].attempt));
        }
        self.journal
            .progress(r.lease(), &r.history.progress)
            .await?;
        let batch = &r.history.prepared[first as usize - 1..end as usize];
        let lease = &r.selected.lease;
        let calls = stream::iter(batch.to_vec())
            .map(|p| async move {
                self.tools.live().await?;
                if self.tools.prepare(&p.request).await? != p.binding {
                    return Err(Failure("authority_changed"));
                }
                self.check_continuation(&p).await?;
                let time = active.limits.active_ms - active.elapsed(self.clock.now_ms());
                if time == 0 {
                    return Err(TIME);
                }
                let clock = active.for_call();
                let reply = clock
                    .timed(time, self.tools.call(lease, &p, clock.clone()))
                    .await;
                Ok::<_, Failure>((p.request.n, reply))
            })
            .buffer_unordered(active.limits.reads);
        // A sibling may hold the database connection needed by the journal.
        // Keep polling it while writing each settlement. The channel holds
        // at most one read group and both futures drop with the lease.
        let (tx, mut rx) = tokio::sync::mpsc::channel(active.limits.reads);
        let drain = async move {
            futures::pin_mut!(calls);
            while let Some(result) = calls.next().await {
                tx.send(result).await.map_err(|_| STORAGE)?;
            }
            Ok::<_, Failure>(())
        };
        let record = async {
            let mut failure = None;
            while let Some(result) = rx.recv().await {
                match result {
                    Ok((n, reply)) => {
                        let call = &mut r.calls[n as usize - 1];
                        call.state = rules::step(*call, Event::Settle(disposition(&reply)))
                            .ok_or(MISMATCH)?;
                        r.history.progress.ready.push((n, reply));
                        bound_buffer(&r.active.limits, r.bytes, &mut r.history.progress.ready);
                        // Drain the whole group before checking the balance below.
                        r.record_time(self.clock.now_ms());
                        self.journal.progress(lease, &r.history.progress).await?;
                    }
                    Err(e) => failure = Some(e),
                }
            }
            Ok::<_, Failure>(failure)
        };
        let (_, failure) = tokio::try_join!(drain, record)?;
        r.check_group()?;
        if let Some(err) = failure {
            return Err(err);
        }
        r.charge_time(self.clock.now_ms())?;
        Ok(())
    }
}

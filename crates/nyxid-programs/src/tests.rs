use super::*;
use answer::{Audience, Output};
use async_trait::async_trait;
use program_engine::{CodeId, Data, Entry, Outcome, Program, Request};
use serde_json::{Value, json};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering::SeqCst},
    },
    time::Duration,
};

#[derive(Default)]
struct Stored {
    history: History,
    terminal: Option<String>,
    sent: Vec<u32>,
    finished: Vec<u32>,
    writes: usize,
    crash: usize,
    replies: Vec<Reply>,
    wait: Option<Wait>,
    decision: Option<rules::Decision>,
    receipt: Option<Reply>,
    polls: usize,
    projections: usize,
    advance_at_decision: u64,
    advance_at_receipt: u64,
    durable_limits: Option<Limits>,
    selective_retention: bool,
    stall_progress: bool,
    stall_finish: bool,
    advance_at_answer: u64,
    stall_receipt: bool,
    stall_answer: bool,
    stall_after_answer: bool,
    stall_unknown: bool,
    unknown_attempts: usize,
    advance_after_send: u64,
    lose_renewal: bool,
    renewal_at_receipt: bool,
    renewal_at_answer: bool,
    disable_at_mark: bool,
    advance_at_mark: u64,
    advance_at_prepare: u64,
    advance_at_admission: u64,
    permits: usize,
    now: u64,
    stalled: Option<tokio::time::Instant>,
}

/// Long enough for a slow machine, far below the active time of a whole run.
const HANG: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Script {
    row: Mutex<Stored>,
    caller: std::sync::OnceLock<String>,
    running: AtomicUsize,
    peak: AtomicUsize,
    renewing: AtomicUsize,
    barrier: Option<tokio::sync::Barrier>,
    slow_second: bool,
    held_connection: Option<tokio::sync::Notify>,
}

fn host(names: impl IntoIterator<Item = String>) -> Host {
    Host::new([("nyx", Catalog::new(names))], Limits::default(), None).unwrap()
}

impl Script {
    async fn stall(&self) {
        let now = tokio::time::Instant::now();
        self.row.lock().unwrap().stalled.get_or_insert(now);
        std::future::pending().await
    }

    /// Counts from the first stall, because a slow machine can need longer than that to start
    /// the engine.
    async fn within<T>(&self, secs: u64, why: &str, run: impl Future<Output = T>) -> T {
        self.row.lock().unwrap().stalled = None;
        let out = tokio::time::timeout(HANG, run).await.expect(why);
        let stalled = self.row.lock().unwrap().stalled;
        if let Some(at) = stalled {
            assert!(at.elapsed() < Duration::from_secs(secs), "{why}");
        }
        out
    }

    // Drop the response immediately after any successful durable mutation.
    fn write(&self, update: impl FnOnce(&mut Stored)) -> Result<()> {
        let mut s = self.row.lock().unwrap();
        update(&mut s);
        s.writes += 1;
        if s.writes == s.crash {
            Err(Failure("storage_unavailable"))
        } else {
            Ok(())
        }
    }
    // Like the host journal, store a size failure in the same write that
    // settles the position, including the release of a refused change.
    fn record_answer(&self, n: u32, value: &Answer, refused: bool) -> Result<()> {
        let mut overflow = None;
        self.write(|s| {
            if !s.history.prepared[n as usize - 1].binding.read {
                assert_eq!(s.history.dispatching.take(), Some(n));
                if refused {
                    s.history.counts.changes -= 1;
                }
            }
            if let Some(limits) = s.durable_limits {
                let used: u64 = s
                    .history
                    .entries
                    .iter()
                    .map(|entry| match entry {
                        Entry::Answer(_, a) => answer::bytes(a),
                        _ => 0,
                    })
                    .sum();
                let bytes = answer::bytes(value);
                overflow = if bytes > limits.answer as u64 {
                    Some(Failure("answer_too_large"))
                } else if used + bytes > limits.answers as u64 {
                    Some(Failure("answers_too_large"))
                } else {
                    None
                };
                if let Some(error) = overflow {
                    s.terminal = Some(
                        answer::failure(&limits, "run", s.history.counts, error, Some(n)).text,
                    );
                    return;
                }
            }
            s.history.entries.push(Entry::Answer(n, value.clone()));
        })?;
        overflow.map_or(Ok(()), Err)
    }

    async fn execute(&self, source: &str) -> Value {
        self.execute_on(
            source,
            host(["task-board__read".into(), "task-board__edit".into()]),
        )
        .await
    }

    async fn execute_on(&self, source: &str, names: Host) -> Value {
        let input = run::parse(&json!({"code":source})).ok().unwrap();
        let budget = names.limits().chat;
        let runner = run::Runner {
            journal: self,
            tools: self,
            clock: self,
            audience: Audience::Chat,
        };
        fn send<F: Future + Send>(future: F) -> F {
            future
        }
        let output = send(runner.execute(input, names)).await;
        assert!(output.result().to_string().len() <= budget);
        serde_json::from_str(&output.text).unwrap()
    }
}

impl Clock for Script {
    fn now_ms(&self) -> u64 {
        self.row.lock().unwrap().now
    }
}

#[async_trait]
impl Journal for Script {
    type Lease = ();
    fn caller(&self) -> &str {
        self.caller.get_or_init(|| format!("{:p}", self))
    }
    async fn admit(&self, _: &Program, _: &Data, _: Selector) -> Result<Selection<()>> {
        self.write(|_| {})?;
        if let Some(wait) = &self.row.lock().unwrap().wait {
            return Ok(Selection::Waiting(wait.clone()));
        }
        if let Some(text) = &self.row.lock().unwrap().terminal {
            return Ok(Selection::Closed(Output::from_stored(
                text.replacen(r#""repeated":false"#, r#""repeated":true"#, 1),
                Audience::Chat,
                &limits::DEFAULT,
            )));
        }
        Ok(Selection::Acquired(Selected {
            id: "run".into(),
            lease: (),
        }))
    }
    async fn park(&self, _: &(), w: &Wait, progress: &Progress) -> Result<Wait> {
        self.write(|s| {
            if !w.read {
                assert_eq!(s.history.dispatching.take(), Some(w.position));
                s.history.counts.changes -= 1;
            }
            assert!(s.wait.replace(w.clone()).is_none());
            s.history.progress = progress.clone();
        })?;
        Ok(w.clone())
    }
    async fn resume(&self, _: &Program, _: &Data, w: &Wait) -> Result<Selected<()>> {
        // Both polls have read the same decision. Only one obtains the lease.
        if let Some(barrier) = &self.barrier
            && !barrier.wait().await.is_leader()
        {
            return Err(Failure("run_busy"));
        }
        self.write(|s| {
            assert!(s.wait.take().is_some());
            let p = &mut s.history.prepared[w.position as usize - 1];
            if w.pending.receipt_only() && !w.read {
                s.history.dispatching = Some(w.position);
                s.history.counts.changes += 1;
            } else {
                p.attempt += 1;
                p.continuation = Some(w.pending.clone());
            }
        })?;
        Ok(Selected {
            id: w.id.clone(),
            lease: (),
        })
    }
    async fn stop(&self, _: &Program, _: &Data, _: &Wait, out: &Output) -> Result<()> {
        self.write(|s| {
            assert!(s.wait.take().is_some());
            s.terminal = Some(out.text.clone());
        })
    }
    async fn renew(&self, _: &()) -> Result<()> {
        struct Guard<'a>(&'a AtomicUsize);
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, SeqCst);
            }
        }
        self.renewing.fetch_add(1, SeqCst);
        let _guard = Guard(&self.renewing);
        if self.row.lock().unwrap().lose_renewal {
            return Err(Failure("storage_unavailable"));
        }
        std::future::pending().await
    }
    async fn history(&self, _: &(), _: &Program, _: &Data) -> Result<History> {
        Ok(self.row.lock().unwrap().history.clone())
    }
    async fn checkpoint(
        &self,
        _: &(),
        id: &CodeId,
        turn: &Turn,
        progress: &Progress,
    ) -> Result<()> {
        self.write(|s| {
            let h = &mut s.history;
            h.progress = progress.clone();
            h.counts.fuel = turn.as_ref().map_or(id.limits.fuel, |r| r.steps);
            h.fuel_used += h.counts.fuel;
            if let Ok(replay) = turn {
                h.counts.calls = replay.issued;
                h.boundaries.push(Boundary {
                    after_entries: h.entries.len(),
                    identity: id.clone(),
                    replay: replay.clone(),
                });
            }
        })
    }
    async fn charge_check(&self, _: &(), fuel: u64) -> Result<()> {
        self.write(|s| s.history.fuel_used += fuel)
    }
    async fn prepare(&self, _: &(), p: &Prepared) -> Result<()> {
        self.write(|s| {
            s.history.entries.push(Entry::Ask(p.request.clone()));
            s.history.prepared.push(p.clone());
        })
    }
    async fn progress(&self, _: &(), p: &Progress) -> Result<()> {
        if self.row.lock().unwrap().stall_progress {
            self.stall().await;
        }
        if let Some(release) = &self.held_connection
            && p.ready.len() == 1
        {
            tokio::time::timeout(HANG, release.notified())
                .await
                .expect("read must release its connection during a sibling write");
        }
        self.write(|s| s.history.progress = p.clone())
    }
    async fn mark(&self, _: &(), p: &Prepared) -> Result<()> {
        self.write(|s| {
            assert!(s.history.dispatching.replace(p.request.n).is_none());
            s.history.counts.changes += 1;
            s.now += s.advance_at_mark;
        })
    }
    async fn stop_unsent(&self, _: &(), n: u32, out: &Output) -> Result<()> {
        self.write(|s| {
            assert_eq!(s.history.dispatching.take(), Some(n));
            s.history.counts.changes -= 1;
            s.terminal = Some(out.text.clone());
        })
    }
    async fn refuse(&self, _: &(), n: u32, msg: &Data) -> Result<()> {
        self.record_answer(n, &Err(msg.clone()), true)
    }
    async fn unknown(&self, _: &(), n: u32) -> Result<()> {
        let stall = {
            let mut row = self.row.lock().unwrap();
            if row.history.dispatching != Some(n) {
                return Err(Failure("storage_unavailable"));
            }
            row.unknown_attempts += 1;
            row.stall_unknown
        };
        if stall {
            self.stall().await;
        }
        self.write(|s| {
            assert_eq!(s.history.dispatching, Some(n));
            s.terminal = Some(
                answer::failure(
                    &limits::DEFAULT,
                    "run",
                    s.history.counts,
                    Failure("outcome_unknown"),
                    Some(n),
                )
                .text,
            );
        })
    }
    async fn answer(&self, _: &(), n: u32, answer: &Answer) -> Result<()> {
        let stall = {
            let mut row = self.row.lock().unwrap();
            row.renewal_at_answer = self.renewing.load(SeqCst) != 0;
            let delay = std::mem::take(&mut row.advance_at_answer);
            row.now += delay;
            row.stall_answer
        };
        if stall {
            self.stall().await;
        }
        self.record_answer(n, answer, false)?;
        if self.row.lock().unwrap().stall_after_answer {
            self.stall().await;
        }
        Ok(())
    }
    async fn finish_read_timeout(&self, _: &(), n: u32, out: &Output) -> Result<()> {
        if self.row.lock().unwrap().stall_finish {
            self.stall().await;
        }
        self.write(|s| {
            assert!(s.history.prepared[n as usize - 1].binding.read);
            assert!(s.terminal.replace(out.text.clone()).is_none());
        })
    }
    async fn finish(&self, _: &(), out: &Output) -> Result<()> {
        if self.row.lock().unwrap().stall_finish {
            self.stall().await;
        }
        self.write(|s| {
            if s.selective_retention && s.history.counts.changes == 0 {
                s.history = History::default();
            } else {
                assert!(s.terminal.replace(out.text.clone()).is_none());
            }
        })
    }
}

#[async_trait]
impl Tools<()> for Script {
    async fn live(&self) -> Result<()> {
        let row = self.row.lock().unwrap();
        if row.disable_at_mark && row.history.dispatching.is_some() {
            return Err(Failure("programs_unavailable"));
        }
        Ok(())
    }
    async fn admit_call(&self) -> Result<()> {
        let mut row = self.row.lock().unwrap();
        row.permits += 1;
        row.now += row.advance_at_admission;
        Ok(())
    }
    async fn prepare(&self, req: &Request) -> Result<Binding> {
        let mut row = self.row.lock().unwrap();
        let elapsed = row.advance_at_prepare;
        row.now += elapsed;
        Ok(Binding {
            connection: "fixture".into(),
            destination: "test".into(),
            operation: req.name.clone(),
            generations: Value::Null,
            read: req.name == "task-board__read",
        })
    }
    async fn decision(&self, _: &Pending) -> Result<Resolution<'_>> {
        use futures::FutureExt;
        let mut s = self.row.lock().unwrap();
        s.polls += 1;
        s.now += s.advance_at_decision;
        Ok(Resolution {
            decision: s.decision.unwrap_or(rules::Decision::Pending),
            receipt: s.receipt.clone().map(|value| {
                async move {
                    let stall = {
                        let mut row = self.row.lock().unwrap();
                        row.projections += 1;
                        row.renewal_at_receipt = self.renewing.load(SeqCst) != 0;
                        row.now += row.advance_at_receipt;
                        row.stall_receipt
                    };
                    if stall {
                        self.stall().await;
                    }
                    value
                }
                .boxed()
            }),
        })
    }
    async fn call(&self, _: &(), p: &Prepared, active: ActiveTime) -> Reply {
        assert!(active.elapsed(self.now_ms()) < active.limits().active_ms);
        let n = p.request.n;
        if !p.binding.read {
            assert_eq!(self.running.load(SeqCst), 0);
            assert_eq!(self.row.lock().unwrap().history.dispatching, Some(n));
        }
        self.row.lock().unwrap().sent.push(n);
        let active = self.running.fetch_add(1, SeqCst) + 1;
        self.peak.fetch_max(active, SeqCst);
        if n <= 8
            && let Some(b) = &self.barrier
        {
            tokio::time::timeout(HANG, b.wait()).await.unwrap();
        }
        if n == if self.slow_second { 2 } else { 1 } {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        if n == 2
            && let Some(release) = &self.held_connection
        {
            release.notify_one();
        }
        self.running.fetch_sub(1, SeqCst);
        let mut s = self.row.lock().unwrap();
        s.finished.push(n);
        s.now += s.advance_after_send;
        if p.continuation.is_some() {
            assert_eq!(s.decision, Some(rules::Decision::Approved));
            assert_eq!(p.attempt, 2);
            return Reply::Known(Ok(Data::new(&json!(n)).unwrap()));
        }
        s.replies
            .get(n as usize - 1)
            .cloned()
            .unwrap_or_else(|| Reply::Known(Ok(Data::new(&json!(n)).unwrap())))
    }
}

#[test]
fn journal_encoding_preserves_exact_compact_scalars_and_order() {
    let raw = r#"{"z":-0,"b":[0.000001,1e-7],"a":true,"$serde_json::private::RawValue":42}"#;
    let value = Data::parse(raw.as_bytes()).unwrap();
    let bytes = answer::record_json(&(value, true)).unwrap();
    assert_eq!(bytes, format!("[{raw},true]").as_bytes());
}

#[test]
fn strict_inline_input() {
    for bad in [
        json!(null),
        json!({}),
        json!({"code":" "}),
        json!({"code":"a","run":null}),
        json!({"code":1}),
        json!({"code":"a","extra":1}),
        json!({"program":"x"}),
        json!({"code":"a","run":"bad"}),
        json!({"code":"é".repeat(16385)}),
    ] {
        assert!(run::parse(&bad).is_err());
    }
    assert!(run::parse(&json!({"code":"é".repeat(16384),"run":"new"})).is_ok());
}

#[tokio::test]
async fn reads_overlap_in_eights_and_feed_in_creation_order() {
    let s = Script {
        barrier: Some(tokio::sync::Barrier::new(8)),
        ..Default::default()
    };
    let out=s.execute("const ids: number[] = await Promise.all(Array.from({length:9}, () => nyx.task_board.read({}))); return ids;").await;
    assert_eq!(out["value"], json!([1, 2, 3, 4, 5, 6, 7, 8, 9]), "{out}");
    assert_eq!(s.peak.load(SeqCst), 8);
    let row = s.row.lock().unwrap();
    assert_ne!(row.finished[0], 1);
    assert_eq!(row.sent, (1..=9).collect::<Vec<_>>());
    assert_eq!(row.history.boundaries.len(), 10);
}

#[tokio::test]
async fn interleaved_asks_and_caught_failure_survive_restart() {
    let code = "const a=nyx.task_board.read({}).catch(e=>e.code);const b=nyx.call('task-board__read',{});return [await a,await nyx.task_board.read({}),await b]";
    let baseline = Script::default();
    assert_eq!(baseline.execute(code).await["value"], json!([1, 3, 2]));
    let writes = baseline.row.lock().unwrap().writes;
    for crash in 1..=writes {
        let s = Script::default();
        s.row.lock().unwrap().crash = crash;
        let _ = s.execute(code).await;
        let result = s.execute(code).await;
        assert!(
            result["status"] == "done" || result["error"] == "call_failed",
            "{crash} {result}"
        );
        let row = s.row.lock().unwrap();
        for n in 1..=3 {
            assert!(row.sent.iter().filter(|i| **i == n).count() <= 1);
        }
    }
}

#[tokio::test]
async fn mismatch_in_later_ask_stops_the_batch() {
    let s = Script::default();
    let code = "return Promise.all([nyx.task_board.read({}),nyx.task_board.read({})]);";
    s.row.lock().unwrap().crash = 4;
    s.execute(code).await;
    s.row.lock().unwrap().history.prepared[1].request.name = "different".into();
    assert_eq!(s.execute(code).await["error"], "replay_mismatch");
    assert!(s.row.lock().unwrap().sent.is_empty());
}

#[tokio::test]
async fn fault_locations_and_exact_failure_message() {
    for (code, err) in [
        ("\nthrow new Error('missing id')", "uncaught"),
        ("\nconst = ;", "syntax_error"),
    ] {
        let out = Script::default().execute(code).await;
        assert_eq!(out["error"], err, "{out}");
        assert_eq!(out["line"], 2);
        assert!(out["column"].as_u64().is_some_and(|n| n > 0));
    }
    let s = Script::default();
    s.row
        .lock()
        .unwrap()
        .replies
        .push(Reply::Failed(answer::failed(Some("request failed"))));
    let out = s.execute("return await nyx.task_board.read({})").await;
    assert_eq!(out["error"], "call_failed", "{out}");
    assert_eq!(out["message"], "request failed");
    assert_eq!(out["call"], 1);
}

#[tokio::test]
async fn invalid_json_diagnostics_never_guess_a_request_position() {
    for (source, error) in [
        ("return {get secret(){return 1}}", "invalid_result"),
        (
            "await nyx.task_board.read({}); return nyx.task_board.read({secret:Infinity})",
            "invalid_arguments",
        ),
    ] {
        let result = Script::default().execute(source).await;
        assert_eq!(result["error"], error, "{result}");
        let message = result["message"].as_str().unwrap();
        assert!(message.contains("JSON") && !message.contains("secret"));
        for key in ["call", "line", "column"] {
            assert!(result.get(key).is_none(), "{result}");
        }
    }
}

#[tokio::test]
async fn a_waiting_run_keeps_the_prelude_it_started_with() {
    let s = Script::default();
    {
        let mut row = s.row.lock().unwrap();
        row.history.prelude = Some(
            host([])
                .bind(String::new())
                .unwrap()
                .prelude
                .replace("Unknown tool: ", "Previous message: "),
        );
        row.replies.push(pending(false));
    }
    let source = "await nyx.task_board.read({}); try { await nyx.call('other__missing', {}) } catch(e) { return e.message }";
    assert_eq!(s.execute(source).await["status"], "waiting");
    s.row.lock().unwrap().decision = Some(rules::Decision::Approved);
    assert_eq!(
        s.execute(source).await["value"],
        "Previous message: other__missing"
    );
}

#[tokio::test]
async fn unbound_and_oversized_requests_never_enter_handler() {
    for code in [
        "return await request('task-board__read',{})",
        "return await nyx.task_board.read({q:'a'.repeat(32768)})",
        "return await nyx.call('nyx__run_code',{})",
    ] {
        let s = Script::default();
        let out = s.execute(code).await;
        assert_eq!(out["status"], "error", "{out}");
        assert!(s.row.lock().unwrap().sent.is_empty());
    }
}

#[test]
fn complete_json_domain_and_wire_boundaries() {
    for raw in ["{\"a\":1,\"a\":2}", "9007199254740992", "  plain\n"] {
        let Reply::Known(Ok(value)) = answer::business(
            &limits::DEFAULT,
            &[json!({"type":"text","text":raw})],
            false,
            None,
        ) else {
            panic!()
        };
        assert_eq!(value.to_json(), raw);
    }
    for audience in [Audience::Chat, Audience::External] {
        let text = "🦀\n\t\"".repeat(60000);
        let value = json!(text).to_string();
        let replay = program_engine::Replay {
            outcome: Outcome::Cut {
                prefix: value[..value.floor_char_boundary(262144)].to_owned(),
                full_bytes: value.len() as u64,
            },
            steps: 1,
            issued: 0,
            open: vec![],
            log: vec!["x".into()],
        };
        let out = answer::terminal(
            &limits::DEFAULT,
            "id",
            Default::default(),
            &replay,
            &[],
            audience,
        );
        let body: Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(body["full_bytes"], value.len());
        assert_eq!(body["truncated"], true);
        assert_eq!(body["log"], json!(["[truncated]"]));
        assert!(value.starts_with(body["value"].as_str().unwrap()));
        assert!(
            (audience.budget(&limits::DEFAULT) - 5..=audience.budget(&limits::DEFAULT))
                .contains(&out.result().to_string().len())
        );
    }
}

#[test]
fn compact_limits_include_the_entire_rejection() {
    for (prior, bytes, valid) in [
        (0, limits::DEFAULT.answer, true),
        (0, limits::DEFAULT.answer + 1, false),
        (limits::DEFAULT.answers - 123, 123, true),
        (limits::DEFAULT.answers - 122, 123, false),
    ] {
        assert_eq!(
            rules::charge_answer(prior as u64, bytes as u64).is_some(),
            valid
        );
    }
    let Reply::Known(Err(msg)) = answer::business(
        &limits::DEFAULT,
        &[json!({"type":"text","text":"data"})],
        true,
        Some("message"),
    ) else {
        panic!()
    };
    assert_eq!(
        msg.to_json(),
        json!({"code":"tool_error","message":"message","value":"data"})
    );
    assert_eq!(msg.len(), msg.as_str().len());
    assert_eq!(
        rules::charge_fuel(limits::DEFAULT.fuel - 1, 1),
        Some(limits::DEFAULT.fuel)
    );
    assert_eq!(rules::charge_fuel(limits::DEFAULT.fuel, 1), None);
    assert_eq!(rules::charge_fuel(u64::MAX, 1), None);
}

#[tokio::test]
async fn missing_and_oversized_change_answers_are_catchable() {
    for response in [
        answer::unavailable(&limits::DEFAULT, true),
        answer::business(
            &limits::DEFAULT,
            &[json!({"type":"text","text":"x".repeat(limits::DEFAULT.answer - 1)})],
            false,
            None,
        ),
    ] {
        let s = Script::default();
        s.row.lock().unwrap().replies.push(response);
        let out = s.execute("try { await nyx.task_board.edit({}) } catch(e) { return [e.code,e.max_bytes,e.message] }").await;
        assert_eq!(out["value"][0], "answer_too_large", "{out}");
        assert_eq!(out["value"][1], limits::DEFAULT.answer);
        assert!(
            out["value"][2]
                .as_str()
                .unwrap()
                .contains("change was made")
        );
        assert_eq!(out["changes"], 1);
    }
}

#[tokio::test]
async fn oversized_answer_fails_before_replay() {
    let s = Script::default();
    s.row
        .lock()
        .unwrap()
        .replies
        .push(Reply::Known(Ok(Data::new(&json!(
            "x".repeat(limits::DEFAULT.answer - 1)
        ))
        .unwrap())));
    let result = s.execute("return await nyx.task_board.read({})").await;
    assert_eq!(result["error"], "answer_too_large");
    assert_eq!(result["max_bytes"], limits::DEFAULT.answer);
    assert_eq!(s.row.lock().unwrap().history.boundaries.len(), 1);
}

#[tokio::test]
async fn limits_and_caught_read_failure() {
    let s = Script::default();
    s.row
        .lock()
        .unwrap()
        .replies
        .push(Reply::Failed(answer::failed(None)));
    let output=s.execute("try {return await nyx.task_board.read({})} catch(e){return [e.code,await nyx.task_board.read({})]}").await;
    assert_eq!(output["value"], json!(["call_failed", 2]));
    assert_eq!(s.row.lock().unwrap().sent, [1, 2]);
    let s = Script::default();
    let output = s
        .execute("return Promise.all(Array.from({length:51},()=>nyx.task_board.read({})))")
        .await;
    assert_eq!(output["error"], "call_limit", "{output}");
    assert!(s.row.lock().unwrap().sent.is_empty());
}

#[tokio::test]
async fn change_is_a_barrier_and_repetition_returns_the_committed_answer() {
    let s = Script::default();
    let code = "return Promise.all([nyx.task_board.read({}),nyx.task_board.read({}),nyx.task_board.edit({}),nyx.task_board.read({})])";
    let first = s.execute(code).await;
    assert_eq!(first["value"], json!([1, 2, 3, 4]), "{first}");
    assert_eq!(first["changes"], 1);
    assert_eq!(s.execute(code).await["value"], first["value"]);
    let row = s.row.lock().unwrap();
    assert_eq!(row.sent, [1, 2, 3, 4]);
    assert_eq!(row.finished, [2, 1, 3, 4]);
}

#[tokio::test]
async fn failed_change_cannot_be_caught_or_replaced() {
    let s = Script::default();
    s.row
        .lock()
        .unwrap()
        .replies
        .push(Reply::Failed(answer::failed(None)));
    let code = "try {await nyx.task_board.edit({})} catch {} return await nyx.task_board.read({});";
    for _ in 0..2 {
        let out = s.execute(code).await;
        assert_eq!(out["error"], "outcome_unknown", "{out}");
        assert_eq!(out["changes"], 1);
        assert_eq!(out["call"], 1);
    }
    assert_eq!(s.row.lock().unwrap().sent, [1]);
}

#[tokio::test]
async fn crash_after_every_change_transition_never_sends_twice() {
    let code = "await nyx.task_board.edit({x:1});return await nyx.task_board.edit({x:2})";
    let baseline = Script::default();
    assert_eq!(baseline.execute(code).await["value"], 2);
    let steps = baseline.row.lock().unwrap().writes;
    for crash in 1..=steps {
        let s = Script::default();
        s.row.lock().unwrap().crash = crash;
        let _ = s.execute(code).await;
        let result = s.execute(code).await;
        let row = s.row.lock().unwrap();
        assert!(matches!(row.sent.as_slice(), [] | [1] | [1, 2]), "{crash}");
        if row.history.dispatching.is_some() {
            assert_eq!(result["error"], "outcome_unknown", "{crash} {result}");
            assert!(row.sent.len() < 2);
        } else {
            assert_eq!(result["value"], 2, "{crash} {result}");
            assert_eq!(result["changes"], 2);
        }
    }
}

#[tokio::test]
async fn known_change_rejections_and_refusals_are_distinct() {
    for (reply, count, err) in [
        (
            Reply::Refused(answer::failed(Some("stopped"))),
            0,
            "call_failed",
        ),
        (
            answer::business(
                &limits::DEFAULT,
                &[json!({"type":"text","text":"conflict"})],
                true,
                Some("conflict"),
            ),
            1,
            "tool_error",
        ),
    ] {
        let s = Script::default();
        s.row.lock().unwrap().replies.push(reply);
        let out = s.execute("return await nyx.task_board.edit({})").await;
        assert_eq!(out["changes"], count);
        assert_eq!(out["error"], err);
        assert_eq!(s.row.lock().unwrap().history.dispatching, None);
    }
}

#[tokio::test]
async fn replay_checks_fuel_and_prefix_length_before_send() {
    let code = "return await nyx.task_board.edit({})";
    for corrupt in [false, true] {
        let s = Script::default();
        s.row.lock().unwrap().crash = 3;
        s.execute(code).await;
        {
            let mut row = s.row.lock().unwrap();
            let b = &mut row.history.boundaries[0];
            if corrupt {
                b.replay.steps += 1;
            } else {
                b.after_entries = 1;
            }
        }
        assert_eq!(s.execute(code).await["error"], "replay_mismatch");
        assert!(s.row.lock().unwrap().sent.is_empty());
    }
}

#[tokio::test]
async fn argument_key_order_does_not_change_the_request() {
    let code = "return await nyx.task_board.edit({x:1,y:2})";
    let s = Script::default();
    s.row.lock().unwrap().crash = 3;
    s.execute(code).await;
    s.row.lock().unwrap().history.prepared[0].request.args =
        Data::parse(br#"{"y":2,"x":1}"#).unwrap();
    assert_eq!(s.execute(code).await["value"], 1);
    assert_eq!(s.row.lock().unwrap().sent, [1]);
}

fn pending(background: bool) -> Reply {
    Reply::Wait(Pending {
        reference: "private-decision".into(),
        reason: Reason::AcknowledgementRequired,
        expires_ms: SystemClock.now_ms() + 60_000,
        background,
        assistant_proposal: false,
    })
}

#[tokio::test]
async fn wait_is_stable_and_non_approvals_stop_the_run() {
    use rules::Decision::*;
    let code = "await nyx.task_board.edit({});return await nyx.task_board.read({})";
    for (decision, err) in [
        (Denied, "denied"),
        (Cancelled, "cancelled"),
        (Revoked, "authority_changed"),
        (Expired, "expired"),
    ] {
        let s = Script::default();
        s.row.lock().unwrap().replies.push(pending(false));
        let wait = s.execute(code).await;
        assert_eq!(wait["status"], "waiting", "{wait}");
        assert_eq!(wait["changes"], 0);
        assert_eq!(wait["call"], 1);
        assert!(!wait.to_string().contains("private-decision"));
        assert_eq!(wait, s.execute(code).await);
        s.row.lock().unwrap().decision = Some(decision);
        let out = s.execute(code).await;
        assert_eq!(out["error"], err, "{out}");
        assert_eq!(s.row.lock().unwrap().sent, [1]);
    }
    assert_eq!(rules::resume(Approved, 500, 500), Expired);
}

#[tokio::test]
async fn approved_once_across_every_commit_boundary() {
    let code = "return await nyx.task_board.edit({})";
    for crash in 0..32 {
        let s = Script::default();
        {
            let mut row = s.row.lock().unwrap();
            row.replies.push(pending(false));
            row.crash = crash;
        }
        let mut out = s.execute(code).await;
        s.row.lock().unwrap().decision = Some(rules::Decision::Approved);
        for _ in 0..4 {
            if out["status"] == "done" || out["error"] == "outcome_unknown" {
                break;
            }
            out = s.execute(code).await;
        }
        let row = s.row.lock().unwrap();
        assert!(
            matches!(row.sent.as_slice(), [] | [1] | [1, 1]),
            "{crash} {out}"
        );
        if out["error"] == "outcome_unknown" {
            assert!(row.history.dispatching.is_some());
        } else {
            assert_eq!(out["value"], 1, "{crash} {out}");
            assert_eq!(out["changes"], 1);
            assert_eq!(row.sent, [1, 1]);
        }
        if crash > row.writes {
            return;
        }
    }
    panic!("transition count exceeded fixture");
}

#[tokio::test]
async fn buffered_read_decisions_keep_position_and_approved_occurrence() {
    let s = Script::default();
    s.row.lock().unwrap().replies = vec![
        Reply::Known(Ok(Data::parse(b"1").unwrap())),
        pending(false),
        pending(false),
    ];
    let code = "return Promise.all([nyx.task_board.read({}),nyx.task_board.read({}),nyx.task_board.read({}),nyx.task_board.edit({})])";
    let wait = s.execute(code).await;
    assert_eq!(wait["call"], 2, "{wait}");
    s.row.lock().unwrap().decision = Some(rules::Decision::Approved);
    let next = s.execute(code).await;
    assert_eq!(next["call"], 3, "{next}");
    let out = s.execute(code).await;
    assert_eq!(out["value"], json!([1, 2, 3, 4]), "{out}");
    assert_eq!(s.row.lock().unwrap().sent, [1, 2, 3, 2, 3, 4]);
}

#[tokio::test]
async fn approved_read_counts_later_buffered_answers_before_replay() {
    let s = Script::default();
    let full = Reply::Known(Ok(Data::new(&json!(
        "x".repeat(limits::DEFAULT.answer - 2)
    ))
    .unwrap()));
    s.row.lock().unwrap().replies = vec![
        pending(false),
        full.clone(),
        full.clone(),
        full.clone(),
        full,
    ];
    let source = "return Promise.all(Array.from({length:5},()=>nyx.task_board.read({})))";
    assert_eq!(s.execute(source).await["status"], "waiting");
    s.row.lock().unwrap().decision = Some(rules::Decision::Approved);
    let out = s.execute(source).await;
    assert_eq!(out["error"], "answers_too_large", "{out}");
    assert_eq!(out["call"], 5);
    let row = s.row.lock().unwrap();
    assert_eq!(row.sent, [1, 2, 3, 4, 5, 1]);
    assert_eq!(row.history.boundaries.len(), 1);
    assert!(
        row.history
            .entries
            .iter()
            .all(|e| matches!(e, Entry::Ask(_)))
    );
}

#[tokio::test]
async fn only_the_resuming_poll_projects_the_kept_image() {
    let mut s = Script::default();
    let source = "return await nyx.task_board.read({})";
    s.row.lock().unwrap().replies.push(pending(true));
    assert_eq!(s.execute(source).await["status"], "waiting");
    {
        let mut row = s.row.lock().unwrap();
        row.decision = Some(rules::Decision::Approved);
        row.receipt = Some(Reply::Known(Ok(
            Data::new(&json!("image attached")).unwrap()
        )));
    }
    s.barrier = Some(tokio::sync::Barrier::new(2));
    let (a, b) = tokio::time::timeout(HANG, async {
        tokio::join!(s.execute(source), s.execute(source))
    })
    .await
    .unwrap();
    let (winner, loser) = if a["error"] == "run_busy" {
        (b, a)
    } else {
        (a, b)
    };
    assert_eq!(loser["error"], "run_busy");
    assert_eq!(winner["value"], "image attached");
    assert_eq!(s.execute(source).await["value"], winner["value"]);
    let row = s.row.lock().unwrap();
    assert_eq!(row.sent, [1]);
    assert_eq!(row.polls, 2);
    assert_eq!(row.projections, 1);
}

#[tokio::test]
async fn lost_background_read_receipt_rejects_without_reentry() {
    let s = Script::default();
    let source = "return nyx.task_board.read({}).catch(e=>e.code)";
    s.row.lock().unwrap().replies.push(pending(true));
    assert_eq!(s.execute(source).await["status"], "waiting");
    {
        let mut row = s.row.lock().unwrap();
        row.decision = Some(rules::Decision::Approved);
        row.receipt = Some(Reply::Known(Ok(Data::parse(b"123").unwrap())));
        row.crash = row.writes + 2; // The resume committed before receipt settlement.
    }
    assert_eq!(s.execute(source).await["error"], "storage_unavailable");
    let out = s.execute(source).await;
    assert_eq!(out["value"], "call_failed", "{out}");
    assert_eq!(s.row.lock().unwrap().sent, [1]);
}

#[tokio::test]
async fn background_owner_is_never_dispatched_again() {
    let code = "return await nyx.task_board.edit({})";
    for success in [true, false] {
        let s = Script::default();
        s.row.lock().unwrap().replies.push(pending(true));
        let wait = s.execute(code).await;
        assert_eq!(wait, s.execute(code).await);
        {
            let mut row = s.row.lock().unwrap();
            row.decision = Some(rules::Decision::Approved);
            if success {
                row.receipt = Some(Reply::Known(Ok(Data::parse(b"123").unwrap())));
            }
        }
        let out = s.execute(code).await;
        if success {
            assert_eq!(out["value"], 123, "{out}");
        } else {
            assert_eq!(out["error"], "outcome_unknown", "{out}");
        }
        assert_eq!(out["changes"], 1);
        assert_eq!(s.row.lock().unwrap().sent, [1]);
    }
}

#[tokio::test]
async fn connected_refusals_stop_even_when_javascript_catches_errors() {
    for stop in [
        Stop::Denied,
        Stop::Expired,
        Stop::Cancelled,
        Stop::Revoked,
        Stop::WaitingLimit,
        Stop::TimeLimit,
        Stop::WorkspaceBusy,
    ] {
        let s = Script::default();
        let error = stop.failure().0;
        s.row.lock().unwrap().replies.push(Reply::Stopped(stop));
        let out = s
            .execute(
                "try{await nyx.task_board.edit({})}catch{} return await nyx.task_board.edit({})",
            )
            .await;
        assert_eq!(out["error"], error, "{out}");
        if error == "waiting_limit" {
            assert_eq!(out["waiting_runs"], json!([]));
            let aggregate = answer::Output::error("owner_waiting_limit");
            let body: Value = serde_json::from_str(&aggregate.text).unwrap();
            assert_eq!(body["error"], error);
            assert!(body.get("waiting_runs").is_none());
        }
        assert_eq!(out["changes"], 0);
        assert_eq!(s.row.lock().unwrap().sent, [1]);
    }
}

#[test]
fn typed_signatures_use_the_complete_scoped_catalog() {
    let schema = json!({"type":"object","required":["state"],"properties":{
        "state":{"enum":["open","closed"]},"limit":{"type":"integer"},
        "q\"uote":{"type":"array","items":{"type":"object","properties":{"id":{"type":"number"}}}},
        "z":{"$ref":"#/unresolved"}
    }});
    let name = "task-board__list_items";
    let visible = host([name.to_string()]);
    let signature = visible.signature(name, &schema, None).unwrap();
    assert_eq!(
        signature,
        r#"nyx.task_board.list_items(args: { limit?: number; "q\"uote"?: { id?: number }[]; state: "open" | "closed"; z?: unknown }): Promise<unknown>"#
    );
    let all = host([
        name.into(),
        "task_board__other".into(),
        "é__class".into(),
        "a__call".into(),
        "x__a.b".into(),
        "x__a_b".into(),
        "7**__foo".into(),
        "a__then".into(),
    ]);
    for n in [
        name,
        "task_board__other",
        "a__call",
        "x__a.b",
        "x__a_b",
        "a__then",
    ] {
        assert!(
            all.signature(n, &schema, None)
                .unwrap()
                .starts_with(&format!("nyx.call({}, ", json!(n)))
        );
    }
    assert!(
        all.signature("é__class", &schema, None)
            .unwrap()
            .starts_with("nyx.é.class(")
    );
    assert!(
        all.signature("7**__foo", &schema, None)
            .unwrap()
            .starts_with("nyx.___.foo(")
    );
    assert!(
        visible
            .signature("task_board__other", &schema, None)
            .is_none()
    );
    for schema in [
        json!({"type":"array","items":{"type":"array","items":{"type":"array","items":{"type":"array","items":{"type":"string"}}}}}),
        json!({"type":"object","properties":{"x":{"enum":["x".repeat(512)]}}}),
    ] {
        assert!(
            visible
                .signature(name, &schema, None)
                .unwrap()
                .contains("Record<string, unknown>")
        );
    }
}

#[test]
fn only_referenced_bindings_reach_the_prelude() {
    let catalog = host(["a__read", "a__then", "b__echo", "c__ignored"].map(str::to_string));
    let p = catalog
        .bind(
            "if(false){await nyx.a.read({})} // nyx.c.ignored({})\n return nyx.call('a__then',{});"
                .into(),
        )
        .unwrap();
    assert_eq!(
        p.bindings.to_json(),
        json!([["a__read", "a", "read"], ["a__then", null, null]])
    );
    assert!(!p.prelude.contains("a__then"));
}

#[tokio::test]
async fn switch_and_time_are_checked_again_after_the_marker() {
    for switched_off in [true, false] {
        let s = Script::default();
        {
            let mut row = s.row.lock().unwrap();
            row.disable_at_mark = switched_off;
            row.advance_at_mark = if switched_off {
                0
            } else {
                limits::DEFAULT.active_ms
            };
        }
        let result = s.execute("return await nyx.task_board.edit({})").await;
        let error = if switched_off {
            "programs_unavailable"
        } else {
            "time_limit"
        };
        assert_eq!(result["error"], error);
        assert_eq!(result["changes"], 0);
        let row = s.row.lock().unwrap();
        assert!(row.sent.is_empty());
        assert_eq!(row.history.dispatching, None);
    }
}

#[tokio::test]
async fn time_spent_in_preparation_prevents_a_late_read() {
    let s = Script::default();
    s.row.lock().unwrap().advance_at_prepare = limits::DEFAULT.active_ms / 2;
    let result = s.execute("return await nyx.task_board.read({})").await;
    assert_eq!(result["error"], "time_limit", "{result}");
    assert!(s.row.lock().unwrap().sent.is_empty());
}

#[tokio::test]
async fn approval_expires_at_equality_without_polling_or_extending() {
    let s = Script::default();
    let code = "return await nyx.task_board.edit({})";
    s.row.lock().unwrap().replies.push(pending(false));
    let wait = s.execute(code).await;
    assert_eq!(wait["status"], "waiting");
    {
        let mut row = s.row.lock().unwrap();
        row.now = row.wait.as_ref().unwrap().pending.expires_ms;
        row.decision = Some(rules::Decision::Approved);
    }
    let out = s.execute(code).await;
    assert_eq!(out["error"], "expired");
    let row = s.row.lock().unwrap();
    assert_eq!(row.polls, 0);
    assert_eq!(row.sent, [1]);
}

#[tokio::test]
async fn approval_expiring_during_the_marker_stops_before_handler_entry() {
    let s = Script::default();
    let code = "return await nyx.task_board.edit({})";
    let Reply::Wait(mut card) = pending(false) else {
        unreachable!()
    };
    card.expires_ms = 100;
    s.row.lock().unwrap().replies.push(Reply::Wait(card));
    assert_eq!(s.execute(code).await["status"], "waiting");
    {
        let mut row = s.row.lock().unwrap();
        row.decision = Some(rules::Decision::Approved);
        row.now = 99;
        row.advance_at_mark = 1;
    }
    let out = s.execute(code).await;
    assert_eq!(out["error"], "expired");
    assert_eq!(out["changes"], 0);
    let row = s.row.lock().unwrap();
    assert_eq!(row.sent, [1]);
    assert!(row.history.dispatching.is_none());
}

#[tokio::test]
async fn active_time_survives_approval_without_charging_the_human_wait() {
    // The scripted handler delays its first response for 5 ms of real time.
    let remaining = 1_000;
    for cost in [1, remaining] {
        let s = Script::default();
        let code = "return await nyx.task_board.edit({})";
        {
            let mut row = s.row.lock().unwrap();
            row.replies.push(pending(false));
            row.advance_at_mark = limits::DEFAULT.active_ms - remaining;
        }
        assert_eq!(s.execute(code).await["status"], "waiting");
        {
            let mut row = s.row.lock().unwrap();
            assert_eq!(
                row.history.progress.active_ms,
                limits::DEFAULT.active_ms - remaining
            );
            row.now += 600_000;
            row.decision = Some(rules::Decision::Approved);
            row.advance_at_mark = cost;
        }
        let out = s.execute(code).await;
        if cost < remaining {
            assert_eq!(out["status"], "done", "{out}");
            assert_eq!(s.row.lock().unwrap().sent, [1, 1]);
        } else {
            assert_eq!(out["error"], "time_limit", "{out}");
            assert_eq!(s.row.lock().unwrap().sent, [1]);
        }
    }
}

#[tokio::test]
async fn background_refusal_releases_only_the_unsent_operation() {
    let s = Script::default();
    let code = "return await nyx.task_board.edit({})";
    s.row.lock().unwrap().replies.push(pending(true));
    assert_eq!(s.execute(code).await["status"], "waiting");
    {
        let mut row = s.row.lock().unwrap();
        row.decision = Some(rules::Decision::Approved);
        row.receipt = Some(Reply::Refused(answer::failed(None)));
    }
    let out = s.execute(code).await;
    assert_eq!(out["error"], "call_failed");
    assert_eq!(out["changes"], 0);
    assert_eq!(s.row.lock().unwrap().sent, [1]);
}

#[tokio::test]
async fn a_different_engine_may_change_only_the_fuel() {
    let code = "return await nyx.task_board.edit({})";
    for change_result in [false, true] {
        let s = Script::default();
        s.row.lock().unwrap().crash = 3;
        s.execute(code).await;
        {
            let mut row = s.row.lock().unwrap();
            let boundary = &mut row.history.boundaries[0];
            boundary.identity.engine.runtime.push_str("-previous");
            boundary.replay.steps += 1;
            if change_result {
                boundary.replay.open.clear();
            }
        }
        let out = s.execute(code).await;
        if change_result {
            assert_eq!(out["error"], "replay_mismatch", "{out}");
            assert!(s.row.lock().unwrap().sent.is_empty());
        } else {
            assert_eq!(out["value"], 1, "{out}");
        }
    }
}

#[tokio::test]
async fn fiftieth_request_is_admitted() {
    let s = Script::default();
    let out = s.execute("return (await Promise.all(Array.from({length:50}, () => nyx.task_board.read({})))).length").await;
    assert_eq!(out["value"], 50, "{out}");
    assert_eq!(out["calls"], 50);
    assert_eq!(s.row.lock().unwrap().sent.len(), 50);
}

#[test]
fn sealed_progress_preserves_order_and_compact_data_without_double_escaping() {
    let text = r#"{"z":"\\\\","a":-0}"#;
    let value = Data::parse(text.as_bytes()).unwrap();
    let mut p = Progress::default();
    p.ready.push((1, Reply::Known(Ok(value.clone()))));
    let saved = serde_json::to_vec(&p).unwrap();
    let restored: Progress = serde_json::from_slice(&saved).unwrap();
    let Reply::Known(Ok(actual)) = &restored.ready[0].1 else {
        panic!()
    };
    assert_eq!(actual, &value);
    assert!(saved.len() < text.len() + 100);
}

#[tokio::test]
async fn crash_after_first_read_issues_third_preserves_later_settlement() {
    let s = Script {
        slow_second: true,
        ..Default::default()
    };
    let code = "return Promise.all([nyx.task_board.read({}).then(x=>nyx.task_board.read({x})), nyx.task_board.read({})])";
    s.row.lock().unwrap().crash = 10; // C prepared after feeding A.
    assert_eq!(s.execute(code).await["error"], "storage_unavailable");
    {
        let row = s.row.lock().unwrap();
        assert_eq!(row.finished, [1, 2]);
        assert!(matches!(
            row.history.entries.as_slice(),
            [
                Entry::Ask(_),
                Entry::Ask(_),
                Entry::Answer(1, _),
                Entry::Ask(_)
            ]
        ));
        assert!(matches!(
            row.history.progress.ready.as_slice(),
            [(2, Reply::Known(Ok(_)))]
        ));
    }
    let out = s.execute(code).await;
    assert_eq!(out["value"], json!([3, 2]), "{out}");
    assert_eq!(s.row.lock().unwrap().sent, [1, 2, 3]);
}

#[tokio::test]
async fn second_read_is_durable_while_first_is_still_in_flight() {
    let s = Script::default();
    let code = "return Promise.all([nyx.task_board.read({}).catch(e=>e.code),nyx.task_board.read({}).then(x=>nyx.task_board.read({x}))])";
    s.row.lock().unwrap().crash = 6; // B stored while A has no disposition.
    assert_eq!(s.execute(code).await["error"], "storage_unavailable");
    assert_eq!(s.row.lock().unwrap().finished, [2]);
    let out = s.execute(code).await;
    assert_eq!(out["value"], json!(["call_failed", 3]), "{out}");
    assert_eq!(s.row.lock().unwrap().sent, [1, 2, 3]);
}

#[tokio::test]
async fn second_read_issues_third_after_first_is_approved() {
    let s = Script::default();
    let code = "return Promise.all([nyx.task_board.read({}), nyx.task_board.read({}).then(x=>nyx.task_board.read({x}))])";
    s.row.lock().unwrap().replies.push(pending(false));
    assert_eq!(s.execute(code).await["call"], 1);
    {
        let mut row = s.row.lock().unwrap();
        assert_eq!(row.finished, [2, 1]);
        assert_eq!(row.history.entries.len(), 2);
        row.decision = Some(rules::Decision::Approved);
    }
    let out = s.execute(code).await;
    assert_eq!(out["value"], json!([1, 3]), "{out}");
    let row = s.row.lock().unwrap();
    assert_eq!(row.sent, [1, 2, 1, 3]);
    assert!(matches!(
        row.history.entries[2..],
        [
            Entry::Answer(1, _),
            Entry::Answer(2, _),
            Entry::Ask(_),
            Entry::Answer(3, _)
        ]
    ));
}

#[tokio::test]
async fn aggregate_crossing_uses_position_even_when_first_finishes_last() {
    let s = Script::default();
    s.row.lock().unwrap().replies = vec![
        Reply::Known(Ok(Data::new(&json!(
            "x".repeat(limits::DEFAULT.answer - 2)
        ))
        .unwrap()));
        5
    ];
    let out = s
        .execute("return Promise.all(Array.from({length:5},()=>nyx.task_board.read({})))")
        .await;
    assert_eq!(out["error"], "answers_too_large", "{out}");
    assert_eq!(out["call"], 5);
    let row = s.row.lock().unwrap();
    assert_eq!(row.finished.last(), Some(&1));
    assert_eq!(row.history.entries.len(), 5);
}

#[test]
fn eight_reverse_results_keep_only_deliverable_bytes_and_the_first_excess_position() {
    let full = Reply::Known(Ok(Data::new(&json!(
        "x".repeat(limits::DEFAULT.answer - 2)
    ))
    .unwrap()));
    let mut ready = Vec::new();
    for n in (1..=8).rev() {
        ready.push((n, full.clone()));
        run::bound_buffer(
            &limits::DEFAULT,
            limits::DEFAULT.answer as u64 * 3,
            &mut ready,
        );
        assert_eq!(
            ready
                .iter()
                .filter(|(_, v)| matches!(v, Reply::Known(_)))
                .count(),
            1
        );
    }
    assert!(matches!(ready[0], (1, Reply::Known(_))));
    assert!(matches!(
        ready[1],
        (2, Reply::Stopped(Stop::AnswersTooLarge))
    ));
}

#[test]
fn reserved_property_is_ordinary_data_through_terminal_storage_and_delivery() {
    use std::collections::BTreeMap;
    for raw in [
        r#"{"$serde_json::private::RawValue":"7"}"#,
        r#"{"$serde_json::private::RawValue":"ordinary text"}"#,
        r#"{"$serde_json::private::RawValue":true}"#,
    ] {
        let output = Output {
            text: format!(r#"{{"status":"done","run":"r","value":{raw}}}"#),
            error: false,
        };
        let bytes = answer::record_json(&output).unwrap();
        let mut fields: BTreeMap<String, Data> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(fields["value"].as_str(), raw);
        fields.insert("repeated".into(), Data::parse(b"true").unwrap());
        let text = String::from_utf8(answer::record_json(&fields).unwrap()).unwrap();
        let out = Output::from_stored(text, Audience::External, &limits::DEFAULT);
        assert_eq!(out.run_id().unwrap().as_deref(), Some("r"));
        assert!(!out.error);
        assert!(out.text.contains(raw));
    }
}

#[tokio::test]
async fn receipt_precedes_expiry_for_background_and_assistant_work() {
    let code = "return await nyx.task_board.edit({})";
    for background in [true, false] {
        for decision in [
            rules::Decision::Approved,
            rules::Decision::Denied,
            rules::Decision::Expired,
        ] {
            let s = Script::default();
            let Reply::Wait(mut card) = pending(background) else {
                unreachable!()
            };
            card.assistant_proposal = !background;
            s.row.lock().unwrap().replies.push(Reply::Wait(card));
            assert_eq!(s.execute(code).await["status"], "waiting");
            {
                let mut row = s.row.lock().unwrap();
                row.now = row.wait.as_ref().unwrap().pending.expires_ms + 1;
                row.decision = Some(decision);
                row.receipt = Some(Reply::Known(Ok(Data::parse(b"87").unwrap())));
            }
            let out = s.execute(code).await;
            match decision {
                rules::Decision::Approved => assert_eq!(out["value"], 87, "{out}"),
                rules::Decision::Denied => assert_eq!(out["error"], "denied", "{out}"),
                _ => assert_eq!(out["error"], "expired", "{out}"),
            }
            let row = s.row.lock().unwrap();
            assert_eq!(row.polls, 1);
            assert_eq!(row.sent, [1]);
        }
    }
}

#[tokio::test]
async fn connected_waits_pause_once_and_timeouts_distinguish_unsent_changes() {
    let active = ActiveTime::new(0, Default::default());
    assert_eq!(active.wait_budget_ms(0), 85_000);
    assert_eq!(active.wait_budget_ms(75_001), 9_999);
    let a = active.for_call();
    let b = active.for_call();
    let start = tokio::time::Instant::now();
    let pauses = (a.pause(), b.pause());
    tokio::time::sleep(Duration::from_millis(20)).await;
    drop(pauses);
    let now = start.elapsed().as_millis() as u64 + 15;
    assert!((14..=17).contains(&active.elapsed(now)));
    assert!(matches!(
        a.timed(1, std::future::pending()).await,
        Reply::Stopped(Stop::TimeLimit)
    ));
    b.dispatching();
    assert!(matches!(
        b.timed(1, std::future::pending()).await,
        Reply::Failed(_)
    ));
}

#[tokio::test]
async fn admission_before_preparation_and_only_once_per_call() {
    let source = "return await Promise.all([nyx.task_board.read({}),nyx.task_board.read({})])";
    let s = Script::default();
    s.row.lock().unwrap().advance_at_admission = limits::DEFAULT.active_ms;
    let out = s.execute(source).await;
    assert_eq!(out["error"], "time_limit", "{out}");
    {
        let row = s.row.lock().unwrap();
        assert!(row.history.prepared.is_empty());
        assert!(row.sent.is_empty());
        assert_eq!(row.permits, 1);
    }
    let s = Script::default();
    let out = s.execute(source).await;
    assert_eq!(out["status"], "done", "{out}");
    assert_eq!(s.row.lock().unwrap().permits, 2);
}

#[tokio::test]
async fn pending_reads_keep_running_during_a_journal_write() {
    let s = Script {
        slow_second: true,
        held_connection: Some(tokio::sync::Notify::new()),
        ..Default::default()
    };
    let out = s
        .execute("return await Promise.all([nyx.task_board.read({}),nyx.task_board.read({})])")
        .await;
    assert_eq!(out["value"], json!([1, 2]), "{out}");
}

#[tokio::test]
async fn another_host_waits_resumes_and_repeats_across_objects() {
    let script = Script::default();
    let build = || {
        Host::new(
            [
                ("tasks", Catalog::new(["task-board__read".into()])),
                (
                    "local",
                    Catalog::new(["nyx__save".into(), "nyxid__other".into()]),
                ),
            ],
            Limits {
                reads: 1,
                calls: 3,
                chat: 800,
                source: 512,
                service_ms: 60_000,
                active_ms: 180_000,
                ..Limits::default()
            },
            None,
        )
        .unwrap()
    };
    let source = "const rows = await Promise.all([tasks.task_board.read({}),tasks.call('task-board__read',{})]); return [...rows, await local.call('nyx__save',{rows})]";
    assert_eq!(build().limits().wait_reserve_ms(), 65_000);
    assert_eq!(
        build().signature("nyx__save", &json!({}), None).unwrap(),
        "local.nyx.save(args: Record<string, unknown>): Promise<unknown>"
    );
    script.row.lock().unwrap().replies = vec![
        Reply::Known(Ok(Data::new(&json!(1)).unwrap())),
        Reply::Known(Ok(Data::new(&json!(2)).unwrap())),
        pending(false),
    ];
    let waiting = script.execute_on(source, build()).await;
    assert_eq!(waiting["status"], "waiting", "{waiting}");
    assert_eq!(waiting["call"], 3);
    assert_eq!(script.peak.load(SeqCst), 1);
    script.row.lock().unwrap().decision = Some(rules::Decision::Approved);
    let mut done = script.execute_on(source, build()).await;
    assert_eq!(done["value"], json!([1, 2, 3]), "{done}");
    assert_eq!(done["changes"], 1);
    done["repeated"] = json!(true);
    assert_eq!(script.execute_on(source, build()).await, done);
    assert_eq!(script.row.lock().unwrap().sent, [1, 2, 3, 3]);

    let other = Script::default();
    let source = "if(false) local.nyx.save({}); return tasks.call('nyx__save',{})";
    assert_eq!(
        other.execute_on(source, build()).await["message"],
        "TypeError: Unknown tool: nyx__save"
    );
    assert!(other.row.lock().unwrap().sent.is_empty());
}

#[test]
fn host_rejects_ambiguous_or_reserved_names() {
    use HostError::*;
    let check = |objects| Host::new(objects, Limits::default(), None).err().unwrap();
    assert_eq!(check(vec![]), NoObjects);
    for name in [
        "",
        "1bad",
        "a.b",
        "a b",
        "x;",
        "let",
        "class",
        "await",
        "yield",
        "this",
        "null",
        "arguments",
        "console",
        "input",
        "request",
        "bindings",
        "root",
        "send",
        "TypeError",
        "Promise",
        "Object",
        "globalThis",
        "call",
        "then",
        "Array",
        "NaN",
        "undefined",
    ] {
        assert_eq!(
            check(vec![(name, Catalog::default())]),
            InvalidIdentifier,
            "{name}"
        );
    }
    assert_eq!(
        check(vec![("a", Catalog::default()), ("a", Catalog::default())]),
        DuplicateObject
    );
    let c = || Catalog::new(["a__get".into()]);
    assert_eq!(check(vec![("a", c()), ("b", c())]), DuplicateTool);
    assert_eq!(
        Host::new(
            [("a", c())],
            Limits::default(),
            Some(DirectCalls {
                prefixes: &["x"],
                message: &"m".repeat(65536)
            })
        )
        .err(),
        Some(PreludeTooLarge)
    );
}

#[test]
fn every_limit_is_validated_at_construction() {
    let check = |limits| Host::new([("$tools", Catalog::default())], limits, None).err();
    macro_rules! bounds {
        ($($field:ident),*) => {$(
            for value in [0, limits::DEFAULT.$field + 1] {
                assert_eq!(check(Limits { $field: value, ..limits::DEFAULT }), Some(HostError::InvalidLimit(stringify!($field))));
            }
        )*};
    }
    bounds!(
        source,
        name,
        arguments,
        calls,
        reads,
        answer,
        answers,
        fuel,
        min_wait_seconds,
        run_ms,
        chat,
        external,
        diagnostic,
        queue,
        queue_ms,
        repeat_ms,
        running,
        waiting,
        owner_running,
        owner_waiting,
        owner_calls_per_second,
        owner_burst
    );
    for (service_ms, active_ms, field) in [
        (0, 1, "service_ms"),
        (1, 0, "active_ms"),
        (120_001, 600_000, "service_ms"),
        (120_000, 600_001, "active_ms"),
        (11, 10, "service_ms"),
    ] {
        assert_eq!(
            check(Limits {
                service_ms,
                active_ms,
                ..limits::DEFAULT
            }),
            Some(HostError::InvalidLimit(field))
        );
    }
    assert_eq!(
        check(Limits {
            service_ms: 120_000,
            active_ms: 600_000,
            ..limits::DEFAULT
        }),
        None
    );
    assert_eq!(
        check(Limits {
            service_ms: 1,
            active_ms: 1,
            ..limits::DEFAULT
        }),
        None
    );
    for limits in [
        Limits {
            chat: 511,
            ..limits::DEFAULT
        },
        Limits {
            external: 511,
            ..limits::DEFAULT
        },
    ] {
        assert!(check(limits).is_some());
    }
}

#[tokio::test]
async fn lower_execution_limits_apply_before_delivery() {
    let read = "return await test.task_board.read({x:1})";
    for (limits, source, code) in [
        (
            Limits {
                source: 5,
                ..limits::DEFAULT
            },
            read,
            "invalid_input",
        ),
        (
            Limits {
                name: 4,
                ..limits::DEFAULT
            },
            read,
            "invalid_arguments",
        ),
        (
            Limits {
                arguments: 2,
                ..limits::DEFAULT
            },
            read,
            "invalid_arguments",
        ),
        (
            Limits {
                calls: 1,
                ..limits::DEFAULT
            },
            "await test.task_board.read({}); return test.task_board.read({})",
            "call_limit",
        ),
        (
            Limits {
                fuel: 1,
                ..limits::DEFAULT
            },
            read,
            "fuel_limit",
        ),
        (
            Limits {
                answer: 173,
                ..limits::DEFAULT
            },
            read,
            "answer_too_large",
        ),
        (
            Limits {
                answers: 173,
                ..limits::DEFAULT
            },
            read,
            "answers_too_large",
        ),
    ] {
        let script = Script::default();
        script
            .row
            .lock()
            .unwrap()
            .replies
            .push(Reply::Known(
                Ok(Data::new(&json!("x".repeat(172))).unwrap()),
            ));
        let host = Host::new(
            [("test", Catalog::new(["task-board__read".into()]))],
            limits,
            None,
        )
        .unwrap();
        let out = script.execute_on(source, host).await;
        assert_eq!(out["error"], code, "{out}");
        if code.contains("large") {
            assert_eq!(out["max_bytes"], 173);
        }
    }
    for source in [
        "return 'x'.repeat(4096)",
        "throw new Error('x'.repeat(4096))",
    ] {
        let host = Host::new(
            [("test", Catalog::default())],
            Limits {
                chat: 512,
                ..limits::DEFAULT
            },
            None,
        )
        .unwrap();
        let out = Script::default().execute_on(source, host).await;
        assert_eq!(out["truncated"], true, "{out}");
    }
}

#[test]
fn result_types_are_bounded_quoted_and_display_only() {
    let h = host(["a__get".to_string()]);
    let show = |schema| {
        let result = signatures::ResultType::new(&schema);
        h.signature("a__get", &json!({}), result.as_ref()).unwrap()
    };
    let hostile = json!({"type":"object","properties":{"x\"\n*/\u{2028}\u{2029}":{"enum":["a\"*/","b"]},"items":{"type":"array","items":{"type":"integer"}}},"required":["items"]});
    assert_eq!(
        show(hostile),
        r#"nyx.a.get(args: Record<string, unknown>): Promise<{ items: number[]; "x\"\n*\u002f\u2028\u2029"?: "a\"*\u002f" | "b" }>"#
    );
    for large in [
        json!({"enum":["a".repeat(513)]}),
        json!({"type":"array","items":{"type":"array","items":{"type":"array","items":{"type":"boolean"}}}}),
    ] {
        let text =
            show(json!({"type":"object","properties":{"nested":large},"required":["nested"]}));
        assert!(text.contains("nested: unknown"), "{text}");
        assert!(text.len() < 512);
    }
    for fallback in [
        Value::Null,
        json!({}),
        json!({"$ref":"#"}),
        json!({"type":"object","properties":{("a".repeat(512)):{"type":"string"}}}),
    ] {
        assert_eq!(
            show(fallback),
            h.signature("a__get", &json!({}), None).unwrap()
        );
    }
}

#[tokio::test]
async fn interpreter_globals_are_reserved_at_host_construction() {
    let globals = Script::default()
        .execute("return Object.getOwnPropertyNames(globalThis)")
        .await;
    for name in globals["value"].as_array().unwrap() {
        assert_eq!(
            Host::new(
                [(name.as_str().unwrap(), Catalog::default())],
                limits::DEFAULT,
                None
            )
            .err(),
            Some(HostError::InvalidIdentifier),
            "{name}"
        );
    }
}

#[tokio::test]
async fn configured_service_and_active_deadlines_follow_each_call() {
    let meter = ActiveTime::new(
        5,
        Limits {
            service_ms: 40_000,
            active_ms: 150_000,
            ..limits::DEFAULT
        }
        .into(),
    );
    assert_eq!(meter.for_call().wait_budget_ms(6), 104_999);
    assert_eq!(meter.elapsed(u64::MAX), 150_000);
    let brief = ActiveTime::new(
        0,
        Limits {
            service_ms: 2,
            ..limits::DEFAULT
        }
        .into(),
    )
    .for_call();
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        brief.timed(10_000, std::future::pending()),
    )
    .await
    .unwrap();
    assert!(matches!(reply, Reply::Stopped(Stop::TimeLimit)));

    let script = Script::default();
    script.row.lock().unwrap().advance_at_admission = 15;
    let host = Host::new(
        [("test", Catalog::new(["task-board__read".into()]))],
        Limits {
            service_ms: 10,
            active_ms: 15,
            ..limits::DEFAULT
        },
        None,
    )
    .unwrap();
    let out = script
        .execute_on("return test.task_board.read({})", host)
        .await;
    assert_eq!(out["error"], "time_limit");
    assert!(script.row.lock().unwrap().sent.is_empty());
}

#[test]
fn object_names_and_alias_collisions_are_scoped_independently() {
    let host = Host::new(
        [
            ("α", Catalog::new(["a-b__read".to_string()])),
            (
                "$local",
                Catalog::new(["a_b__read".to_string(), "ping".to_string()]),
            ),
        ],
        limits::DEFAULT,
        None,
    )
    .unwrap();
    let program = host
        .bind("if(false) $local.call('a-b__read',{}); return α.a_b.read({});".into())
        .unwrap();
    assert_eq!(
        program.bindings.to_json(),
        json!([["a-b__read", "a_b", "read", 1]])
    );
    let text = host
        .signature(
            "ping",
            &json!({}),
            signatures::ResultType::new(&json!({"type":"boolean"})).as_ref(),
        )
        .unwrap();
    assert_eq!(
        text,
        r#"$local.call("ping", Record<string, unknown>): Promise<boolean>"#
    );
}

#[test]
fn direct_call_prefixes_cannot_overlap_any_object_catalog() {
    let build = |name: &str| {
        Host::new(
            [
                ("desk", Catalog::default()),
                ("local", Catalog::new([name.to_owned()])),
            ],
            limits::DEFAULT,
            Some(DirectCalls {
                prefixes: &["external__", "desk__"],
                message: "Call directly.",
            }),
        )
    };
    assert_eq!(
        build("desk__list").err(),
        Some(HostError::DirectCallConflict)
    );
    assert_eq!(
        build("external__then").err(),
        Some(HostError::DirectCallConflict)
    );
    assert!(build("desks__list").is_ok());
}

#[tokio::test]
async fn minimum_budgets_fit_an_object_and_a_catchable_refusal() {
    let build = |limits| {
        Host::new(
            [("tools", Catalog::new(["board__read".into()]))],
            limits,
            None,
        )
    };
    let largest = match answer::unavailable(&limits::DEFAULT, true) {
        Reply::Known(Err(data)) => data.len(),
        _ => unreachable!(),
    };
    assert_eq!(largest, 173);
    for (limits, field) in [
        (
            Limits {
                answer: 128,
                ..limits::DEFAULT
            },
            "answer",
        ),
        (
            Limits {
                answer: largest - 1,
                ..limits::DEFAULT
            },
            "answer",
        ),
        (
            Limits {
                answers: largest - 1,
                ..limits::DEFAULT
            },
            "answers",
        ),
        (
            Limits {
                arguments: 1,
                ..limits::DEFAULT
            },
            "arguments",
        ),
        (
            Limits {
                diagnostic: 3,
                ..limits::DEFAULT
            },
            "diagnostic",
        ),
    ] {
        assert_eq!(build(limits).err(), Some(HostError::InvalidLimit(field)));
    }
    let limits = Limits {
        answer: largest,
        answers: largest,
        arguments: 2,
        diagnostic: 4,
        ..limits::DEFAULT
    };
    for error in [false, true] {
        let s = Script::default();
        s.row.lock().unwrap().replies.push(answer::business(
            &limits,
            &[json!({"type":"text","text":"x".repeat(1024)})],
            error,
            None,
        ));
        let out = s
            .execute_on(
                "return tools.board.read({}).catch(e=>[e.code,e.max_bytes])",
                build(limits).unwrap(),
            )
            .await;
        assert_eq!(out["value"], json!(["answer_too_large", largest]), "{out}");
    }
    let out = Script::default()
        .execute_on(
            ";",
            build(Limits {
                source: 1,
                ..limits
            })
            .unwrap(),
        )
        .await;
    assert_eq!(out["status"], "done", "{out}");
}

const RECEIPT_SOURCE: &str = "return await nyx.task_board.edit({})";

async fn receipt_script(source: &str) -> Script {
    let s = Script::default();
    s.row.lock().unwrap().replies.push(pending(true));
    assert_eq!(s.execute(source).await["status"], "waiting");
    {
        let mut row = s.row.lock().unwrap();
        row.now += 600_000;
        row.decision = Some(rules::Decision::Approved);
        row.receipt = Some(Reply::Known(Ok(Data::parse(b"87").unwrap())));
    }
    s
}

#[tokio::test]
async fn receipt_projection_and_settlement_run_under_one_renewal() {
    let s = receipt_script(RECEIPT_SOURCE).await;
    assert_eq!(s.execute(RECEIPT_SOURCE).await["value"], 87);
    assert_eq!(s.renewing.load(SeqCst), 0);
    let row = s.row.lock().unwrap();
    assert!(row.renewal_at_receipt && row.renewal_at_answer);
    assert_eq!(row.sent, [1]);
}

#[tokio::test]
async fn receipt_cost_includes_the_prior_balance_and_settlement_before_more_work() {
    let source = "await nyx.task_board.edit({}); return nyx.task_board.read({})";
    for cost in [9, 10] {
        let s = receipt_script(source).await;
        {
            let mut row = s.row.lock().unwrap();
            row.history.progress.active_ms = limits::DEFAULT.active_ms - 20;
            row.advance_at_receipt = 10;
            row.advance_at_answer = cost;
        }
        let out = s.execute(source).await;
        assert_eq!(out["changes"], 1, "{out}");
        let row = s.row.lock().unwrap();
        assert!(row.history.dispatching.is_none());
        if cost == 10 {
            assert_eq!(out["error"], "time_limit", "{out}");
            assert_eq!(row.sent, [1]);
        } else {
            assert_eq!(out["value"], 2, "{out}");
            assert_eq!(
                row.history.progress.active_ms,
                limits::DEFAULT.active_ms - 1
            );
            assert_eq!(row.sent, [1, 2]);
        }
    }
}

#[tokio::test]
async fn lost_renewal_before_receipt_never_projects_or_releases_a_change() {
    let s = receipt_script(RECEIPT_SOURCE).await;
    s.row.lock().unwrap().lose_renewal = true;
    let out = s.execute(RECEIPT_SOURCE).await;
    assert_eq!(out["error"], "storage_unavailable", "{out}");
    s.row.lock().unwrap().lose_renewal = false;
    let recovered = s.execute(RECEIPT_SOURCE).await;
    assert_eq!(recovered["error"], "outcome_unknown", "{recovered}");
    let row = s.row.lock().unwrap();
    assert_eq!(row.projections, 0);
    assert_eq!(row.history.dispatching, Some(1));
    assert_eq!(row.sent, [1]);
}

#[tokio::test]
async fn stalled_receipt_and_settlement_obey_remaining_active_time() {
    for stall_receipt in [true, false] {
        let s = receipt_script(RECEIPT_SOURCE).await;
        {
            let mut row = s.row.lock().unwrap();
            row.history.progress.active_ms = limits::DEFAULT.active_ms - 30;
            row.stall_receipt = stall_receipt;
            row.stall_answer = !stall_receipt;
        }
        let why = "the host deadline must cancel the stalled receipt";
        let out = s.within(1, why, s.execute(RECEIPT_SOURCE)).await;
        assert_eq!(out["error"], "outcome_unknown", "{out}");
        assert_eq!(out["changes"], 1);
        let row = s.row.lock().unwrap();
        assert_eq!(row.sent, [1]);
        assert_eq!(row.history.dispatching, Some(1));
        assert!(row.terminal.is_some());
    }

    // Failure leaves active time to close. A stalled projection or answer
    // exhausts it before the conditional close starts.
    for (stall_receipt, stall_answer) in [(false, false), (true, false), (false, true)] {
        let s = receipt_script(RECEIPT_SOURCE).await;
        let expired = stall_receipt || stall_answer;
        {
            let mut row = s.row.lock().unwrap();
            row.history.progress.active_ms = limits::DEFAULT.active_ms - 30;
            row.stall_receipt = stall_receipt;
            row.stall_answer = stall_answer;
            if !expired {
                row.receipt = Some(Reply::Failed(answer::failed(None)));
            }
        }
        check_stalled_unknown(&s, expired).await;
        assert_eq!(s.row.lock().unwrap().projections, 1);
    }
}

#[tokio::test]
async fn stalled_unknown_after_an_ordinary_change_recovers_without_resending() {
    for expired in [false, true] {
        let s = Script::default();
        {
            let mut row = s.row.lock().unwrap();
            row.history.progress.active_ms = limits::DEFAULT.active_ms - 100;
            row.advance_after_send = if expired { 100 } else { 0 };
            row.replies.push(Reply::Failed(answer::failed(None)));
        }
        check_stalled_unknown(&s, expired).await;
    }
}

async fn check_stalled_unknown(s: &Script, expired: bool) {
    s.row.lock().unwrap().stall_unknown = true;
    let start = tokio::time::Instant::now();
    let bound = if expired { 4 } else { 1 };
    let why = "a stalled unknown write must not hold the run open";
    let out = s.within(bound, why, s.execute(RECEIPT_SOURCE)).await;
    if expired {
        assert!(start.elapsed() >= Duration::from_secs(1));
    }
    assert_eq!(out["error"], "outcome_unknown", "{out}");
    assert_eq!(out["call"], 1);
    assert_eq!(out["changes"], 1);
    assert_eq!(s.renewing.load(SeqCst), 0);
    {
        let row = s.row.lock().unwrap();
        assert_eq!(row.unknown_attempts, 1);
        assert_eq!(row.history.dispatching, Some(1));
        assert!(row.terminal.is_none());
    }
    // Recovery still has the saved balance, even if the journal stalls again.
    let why = "recovering a marker must not start a fresh active budget";
    let retry = s.within(1, why, s.execute(RECEIPT_SOURCE)).await;
    assert_eq!(retry["error"], "outcome_unknown", "{retry}");
    s.row.lock().unwrap().stall_unknown = false;
    let recovered = s.execute(RECEIPT_SOURCE).await;
    assert_eq!(recovered["error"], "outcome_unknown", "{recovered}");
    assert_eq!(recovered["call"], 1);
    let row = s.row.lock().unwrap();
    assert!(row.terminal.is_some());
    assert_eq!(row.unknown_attempts, 3);
    assert_eq!(row.sent, [1]);
}

#[tokio::test]
async fn exhausted_read_receipt_stores_a_numbered_timeout_without_reentry() {
    let source = "try { await nyx.task_board.read({}) } catch {} return nyx.task_board.edit({})";
    let s = receipt_script(source).await;
    {
        let mut row = s.row.lock().unwrap();
        row.history.progress.active_ms = limits::DEFAULT.active_ms - 30;
        row.stall_receipt = true;
    }
    let out = s.within(1, "receipt deadline", s.execute(source)).await;
    assert_eq!(out["error"], "time_limit", "{out}");
    assert_eq!(out["run"], "run", "{out}");
    assert_eq!(out["call"], 1);
    assert_eq!(out["calls"], 1);
    assert_eq!(out["changes"], 0);
    assert!(out["fuel"].is_u64());
    assert_eq!(out["repeated"], false);
    let mut expected = out;
    expected["repeated"] = json!(true);
    assert_eq!(s.execute(source).await, expected);
    let row = s.row.lock().unwrap();
    assert_eq!(row.history.progress.active_ms, limits::DEFAULT.active_ms);
    assert_eq!(row.projections, 1);
    assert_eq!(row.sent, [1]);
}

#[tokio::test]
async fn unconfirmed_read_timeout_returns_storage_error_before_recovery() {
    let source = "try { await nyx.task_board.read({}) } catch {} return nyx.task_board.edit({})";
    let s = receipt_script(source).await;
    {
        let mut row = s.row.lock().unwrap();
        row.history.progress.active_ms = limits::DEFAULT.active_ms - 30;
        row.stall_receipt = true;
        row.stall_progress = true;
    }
    let why = "the checkpoint shares the closing deadline";
    let first = s.within(4, why, s.execute(source)).await;
    {
        let mut row = s.row.lock().unwrap();
        assert_eq!(
            row.history.progress.active_ms,
            limits::DEFAULT.active_ms - 30
        );
        assert!(row.terminal.is_none());
        assert_eq!(row.sent, [1]);
        row.stall_progress = false;
    }
    // A retry sees a lost read with time left and can enter the catch block.
    let retry = s.execute(source).await;
    assert_eq!(retry["status"], "done", "{retry}");
    assert_eq!(s.row.lock().unwrap().sent, [1, 2]);
    assert_eq!(
        first,
        json!({"status":"error","error":"storage_unavailable"}),
        "{first} / {retry}"
    );
}

#[tokio::test]
async fn selective_journal_keeps_read_timeout_during_projection_or_answer() {
    let source = "await nyx.task_board.read({}); return nyx.task_board.edit({})";
    for during_answer in [false, true] {
        let s = receipt_script(source).await;
        {
            let mut row = s.row.lock().unwrap();
            row.selective_retention = true;
            row.history.progress.active_ms = limits::DEFAULT.active_ms - 20;
            if during_answer {
                row.advance_at_answer = 30;
            } else {
                row.advance_at_receipt = 30;
            }
        }
        let mut first = s.execute(source).await;
        assert_eq!(first["error"], "time_limit", "{first}");
        assert_eq!(first["call"], 1);
        assert_eq!(first["repeated"], false);
        first["repeated"] = json!(true);
        let retry = s.execute(source).await;
        let row = s.row.lock().unwrap();
        assert_eq!(row.sent, [1], "{retry}");
        assert_eq!(retry, first);
        assert_eq!(row.projections, 1);
        let answers = &row.history.entries[1..];
        if during_answer {
            assert_eq!(
                answers,
                &[Entry::Answer(1, Ok(Data::parse(b"87").unwrap()))]
            );
        } else {
            assert!(answers.is_empty());
        }
    }
}

#[tokio::test]
async fn receipt_committed_before_interruption_resumes_without_another_projection() {
    for source in [RECEIPT_SOURCE, "return await nyx.task_board.read({})"] {
        for lost_ack in [false, true] {
            let s = receipt_script(source).await;
            {
                let mut row = s.row.lock().unwrap();
                if lost_ack {
                    row.history.progress.active_ms = limits::DEFAULT.active_ms - 30;
                    row.stall_after_answer = true;
                } else {
                    row.crash = row.writes + 3; // admit, resume, committed answer
                }
            }
            let out = s.within(1, "settlement deadline", s.execute(source)).await;
            assert_eq!(out["error"], "storage_unavailable", "{out}");
            assert_eq!(s.execute(source).await["value"], 87);
            let row = s.row.lock().unwrap();
            assert_eq!(row.projections, 1);
            assert_eq!(row.sent, [1]);
        }
    }
}

#[tokio::test]
async fn receipt_only_decision_charges_readback_before_any_following_call() {
    let source = "await nyx.task_board.read({}); return nyx.task_board.edit({})";
    for cost in [30, 10] {
        let s = receipt_script(source).await;
        {
            let mut row = s.row.lock().unwrap();
            row.history.progress.active_ms = limits::DEFAULT.active_ms - 20;
            row.advance_at_decision = cost;
        }
        let out = s.execute(source).await;
        let row = s.row.lock().unwrap();
        if cost == 30 {
            assert_eq!(row.projections, 0);
            assert_eq!(out["error"], "time_limit", "{out}");
            assert_eq!(out["call"], 1);
            assert_eq!(row.sent, [1]);
        } else {
            assert_eq!(out["value"], 2, "{out}");
            assert_eq!(
                row.history.progress.active_ms,
                limits::DEFAULT.active_ms - 10
            );
        }
    }
}

#[tokio::test]
async fn pending_polls_do_not_charge_a_resumed_receipt() {
    let s = receipt_script(RECEIPT_SOURCE).await;
    {
        let mut row = s.row.lock().unwrap();
        row.decision = Some(rules::Decision::Pending);
        row.advance_at_decision = limits::DEFAULT.active_ms;
    }
    assert_eq!(s.execute(RECEIPT_SOURCE).await["status"], "waiting");
    {
        let mut row = s.row.lock().unwrap();
        assert_eq!(row.history.progress.active_ms, 0);
        assert_eq!(row.projections, 0);
        row.decision = Some(rules::Decision::Approved);
        row.advance_at_decision = 0;
    }
    assert_eq!(s.execute(RECEIPT_SOURCE).await["value"], 87);
    assert_eq!(s.row.lock().unwrap().sent, [1]);
}

#[tokio::test]
async fn refused_receipt_over_total_budget_releases_the_change_before_reporting_size() {
    let (s, source, names) = two_call_receipt(false, 171).await;
    s.row.lock().unwrap().receipt = Some(Reply::Refused(answer::failed(None)));
    let out = s.execute_on(&source, names.clone()).await;
    assert_eq!(out["error"], "answers_too_large", "{out}");
    assert_eq!(out["call"], 2);
    assert_eq!(out["changes"], 0, "{out}");
    let mut expected = out;
    expected["repeated"] = json!(true);
    assert_eq!(s.execute_on(&source, names).await, expected);
}

async fn two_call_receipt(read: bool, first_bytes: usize) -> (Script, String, Host) {
    let s = Script::default();
    let source = format!(
        "await nyx.task_board.read({{}}); return nyx.task_board.{}({{}})",
        if read { "read" } else { "edit" }
    );
    let limits = Limits {
        answer: 173,
        answers: 173,
        ..limits::DEFAULT
    };
    let names = Host::new(
        [(
            "nyx",
            Catalog::new(["task-board__read".into(), "task-board__edit".into()]),
        )],
        limits,
        None,
    )
    .unwrap();
    {
        let mut row = s.row.lock().unwrap();
        row.durable_limits = Some(limits);
        let data = Data::new(&json!("x".repeat(first_bytes - 2))).unwrap();
        assert_eq!(data.len(), first_bytes);
        row.replies = vec![Reply::Known(Ok(data)), pending(true)];
    }
    let wait = s.execute_on(&source, names.clone()).await;
    assert_eq!(wait["status"], "waiting", "{wait}");
    assert_eq!(wait["call"], 2);
    s.row.lock().unwrap().decision = Some(rules::Decision::Approved);
    (s, source, names)
}

#[tokio::test]
async fn resumed_answers_agree_with_their_repeats_for_reads_and_changes() {
    #[derive(Clone, Copy, Debug)]
    enum End {
        Known,
        Refused,
        Failed,
        Single,
        Total,
        Timeout,
        AnswerAtLimit,
        Lost,
    }
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Stall {
        None,
        Answer,
        Progress,
        Finish,
        AnswerAndFinish,
    }
    use End::*;
    for read in [true, false] {
        for (end, stall) in [
            (Known, Stall::None),
            (Refused, Stall::None),
            (Failed, Stall::None),
            (Single, Stall::None),
            (Total, Stall::None),
            (Timeout, Stall::None),
            (AnswerAtLimit, Stall::None),
            (AnswerAtLimit, Stall::Finish),
            (Lost, Stall::None),
            (Known, Stall::Answer),
            (Timeout, Stall::Progress),
            (Timeout, Stall::Finish),
            (Known, Stall::AnswerAndFinish),
        ] {
            // Changes already have a marker and never checkpoint a read timeout.
            if !read && stall == Stall::Progress {
                continue;
            }
            let (s, source, names) =
                two_call_receipt(read, if matches!(end, Total) { 171 } else { 2 }).await;
            {
                let mut row = s.row.lock().unwrap();
                row.receipt = Some(match end {
                    Refused => Reply::Refused(answer::failed(None)),
                    Failed => Reply::Failed(answer::failed(None)),
                    Single => Reply::Known(Ok(Data::new(&json!("x".repeat(172))).unwrap())),
                    _ => Reply::Known(Ok(Data::parse(b"123").unwrap())),
                });
                if matches!(end, Timeout | AnswerAtLimit) || stall != Stall::None {
                    row.history.progress.active_ms = limits::DEFAULT.active_ms - 30;
                    if matches!(end, AnswerAtLimit) {
                        row.advance_at_answer = 30;
                    }
                    row.stall_receipt = matches!(end, Timeout);
                    row.stall_answer = matches!(stall, Stall::Answer | Stall::AnswerAndFinish);
                    row.stall_progress = stall == Stall::Progress;
                    row.stall_finish = matches!(stall, Stall::Finish | Stall::AnswerAndFinish);
                    row.stall_unknown = row.stall_finish;
                }
                row.lose_renewal = matches!(end, Lost);
            }
            let execute = || s.execute_on(&source, names.clone());
            let mut first = s.within(4, "bounded receipt", execute()).await;
            {
                let mut row = s.row.lock().unwrap();
                row.lose_renewal = false;
                row.stall_answer = false;
                row.stall_progress = false;
                row.stall_finish = false;
                row.stall_unknown = false;
            }
            let unconfirmed_end = matches!(end, AnswerAtLimit) && stall == Stall::Finish;
            if matches!(end, Lost) || stall == Stall::Progress || unconfirmed_end {
                // No confirmed end. The next lease decides from durable state.
                assert_eq!(first["error"], "storage_unavailable", "{first}");
                assert!(first.get("run").is_none());
                first = execute().await;
            }
            let repeated = execute().await;
            assert_eq!(first["repeated"], false, "{first}");
            if matches!(stall, Stall::Finish | Stall::AnswerAndFinish) && !unconfirmed_end {
                // This poll finishes the interrupted write. The next is a stored repeat.
                let stored = execute().await;
                let mut expected = first.clone();
                expected["repeated"] = json!(true);
                assert_eq!(stored, expected);
            } else {
                assert_eq!(repeated["repeated"], true, "{repeated}");
            }
            for key in ["run", "status", "error", "call", "calls", "changes", "fuel"] {
                assert_eq!(
                    first[key], repeated[key],
                    "read={read}, {end:?}, {stall:?}: {first} / {repeated}"
                );
            }
            let error = match end {
                AnswerAtLimit if unconfirmed_end => Value::Null,
                AnswerAtLimit => json!("time_limit"),
                _ if stall == Stall::Progress => json!("call_failed"),
                _ if matches!(end, Timeout) || stall != Stall::None => {
                    if read {
                        json!("time_limit")
                    } else {
                        json!("outcome_unknown")
                    }
                }
                Known => Value::Null,
                Refused => json!("call_failed"),
                Single => json!("answer_too_large"),
                Total => json!("answers_too_large"),
                Failed | Lost if read => json!("call_failed"),
                _ => json!("outcome_unknown"),
            };
            assert_eq!(first["error"], error, "read={read}, {end:?}: {first}");
            assert_eq!(first["calls"], 2);
            assert_eq!(
                first["changes"],
                u32::from(!read && !matches!(end, Refused))
            );
            if !error.is_null() {
                assert_eq!(first["call"], 2, "{first}");
            }
            assert!(s.row.lock().unwrap().terminal.is_some());
            assert_eq!(s.row.lock().unwrap().sent, [1, 2]);
        }
    }
}

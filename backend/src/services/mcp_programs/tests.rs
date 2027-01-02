use super::*;
use crate::test_utils::{
    connect_transaction_test_database, selected_test_database_uri, test_app_state,
};
use program_engine::{Engine, Fault, Language, Limits, Outcome};

fn data(value: Value) -> Data {
    Data::new(&value).unwrap()
}

fn code_id() -> CodeId {
    Engine::new()
        .unwrap()
        .code_id(&invocation().program, Limits::CODE)
}

async fn servers() -> (crate::AppState, crate::AppState) {
    let db = connect_transaction_test_database("mcp_programs").await;
    ensure_indexes(&db).await.unwrap();
    let mut options = mongodb::options::ClientOptions::parse(selected_test_database_uri())
        .await
        .unwrap();
    options.app_name = Some(db.name().to_owned());
    let second = mongodb::Client::with_options(options)
        .unwrap()
        .database(db.name());
    (test_app_state(db), test_app_state(second))
}

fn caller(store: &Store<'_>) -> Caller {
    store.caller(
        "owner",
        "tenant",
        "actor",
        "principal",
        "private-credential",
    )
}

fn invocation() -> Invocation {
    Invocation {
        program: Program {
            source: "return 'private-source';".into(),
            language: Language::Js,
            bindings: service_value(r#"{"names":["private-alias"],"aliases":[]}"#),
            prelude: "/* private-prelude */".into(),
        },
        input: service_value(r#"{"z":"private-input","a":true}"#),
        authority: json!({"generation":3,"turn":"private-turn"}),
        intent: json!("execute"),
    }
}

fn replay(steps: u64) -> Replay {
    Replay {
        outcome: Outcome::Done(data(Value::Null)),
        steps,
        issued: 2,
        open: vec![],
        log: vec!["private-log".into()],
    }
}

fn request(effect: Effect) -> Request {
    Request {
        name: "private-tool".into(),
        arguments: service_value(r#"{"z":"private-argument","a":1}"#),
        destination: "private-destination".into(),
        operation: "private-operation".into(),
        connection: "private-connection".into(),
        generations: json!([1, 2]),
        remaining_budget: json!({"time":32}),
        effect,
    }
}

fn decision() -> Decision {
    Decision {
        reference: "private-decision".into(),
        reason: "approval_required".into(),
        background: false,
    }
}

fn selected(id: &str) -> Selector {
    Selector::Id(Uuid::parse_str(id).unwrap())
}

fn acquired(selection: Selection) -> Lease {
    let Selection::Acquired(lease) = selection else {
        panic!("expected a lease")
    };
    lease
}

async fn new_run(store: &Store<'_>) -> Lease {
    acquired(
        store
            .admit_or_select(&caller(store), &invocation(), Selector::New)
            .await
            .unwrap(),
    )
}

async fn row(store: &Store<'_>, id: &str) -> McpProgramRun {
    store
        .db
        .collection::<McpProgramRun>(RUNS)
        .find_one(doc! {"_id":id})
        .await
        .unwrap()
        .unwrap()
}

async fn set(store: &Store<'_>, id: &str, fields: Document) {
    store
        .db
        .collection::<Document>(RUNS)
        .update_one(doc! {"_id":id}, vec![doc! {"$set":fields}])
        .await
        .unwrap();
}

async fn prepare_change(store: &Store<'_>) -> Lease {
    let lease = new_run(store).await;
    store
        .record_prepared(&lease, 1, &request(Effect::Change))
        .await
        .unwrap();
    lease
}

async fn mark(store: &Store<'_>) -> Lease {
    let lease = prepare_change(store).await;
    store.mark_dispatching(&lease, 1, 1).await.unwrap();
    lease
}

async fn poll(store: &Store<'_>, selector: Selector) -> Wait {
    let Selection::Waiting(wait) = store
        .admit_or_select(&caller(store), &invocation(), selector)
        .await
        .unwrap()
    else {
        panic!("expected wait")
    };
    wait
}

fn deadline() -> DateTime {
    DateTime::from_millis(DateTime::now().timestamp_millis() + 120_000)
}

#[tokio::test]
async fn empty_sweep_creates_no_rows() {
    let (state, _) = servers().await;
    assert_eq!(Store::new(&state).sweep().await, Ok(0));
    for name in [RUNS, CALLERS] {
        assert_eq!(
            state
                .db
                .collection::<Document>(name)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn five_sessions_share_running_and_waiting_slots_across_servers() {
    let (one, two) = servers().await;
    let stores = [Store::new(&one), Store::new(&two)];
    let attempts = futures::future::join_all((0..5).map(|session| {
        let store = &stores[session % 2];
        async move {
            store
                .admit_or_select(&caller(store), &invocation(), Selector::New)
                .await
        }
    }))
    .await;
    assert_eq!(
        attempts
            .iter()
            .filter(|r| matches!(r, Err(Error::RunningLimit)))
            .count(),
        1
    );
    let mut live: Vec<_> = attempts.into_iter().flatten().map(acquired).collect();
    assert_eq!(live.len(), 4);
    let first = &stores[0];
    let end = deadline();
    for i in 0..10 {
        let store = &stores[i % 2];
        let lease = if let Some(lease) = live.pop() {
            lease
        } else {
            new_run(store).await
        };
        store
            .record_prepared(&lease, 1, &request(Effect::Read))
            .await
            .unwrap();
        store
            .record_waiting(&lease, 1, &decision(), end)
            .await
            .unwrap();
    }
    let wait = poll(first, Selector::Latest).await;
    let blocked = prepare_change(first).await;
    assert_eq!(
        first.mark_dispatching(&blocked, 1, 1).await,
        Err(Error::WaitingLimit)
    );
    let unsent = row(first, &blocked.id).await;
    assert_eq!(unsent.changes, 0);
    assert!(unsent.operation_digest.is_none());
    first
        .finish(&blocked, RunState::Error, &json!({}))
        .await
        .unwrap();
    let extra = new_run(first).await;
    first
        .record_prepared(&extra, 1, &request(Effect::Read))
        .await
        .unwrap();
    let before = row(first, &extra.id).await;
    assert_eq!(
        first.record_waiting(&extra, 1, &decision(), end).await,
        Err(Error::WaitingLimit)
    );
    assert_eq!(
        bson::to_vec(&before).unwrap(),
        bson::to_vec(&row(first, &extra.id).await).unwrap()
    );
    for _ in 0..3 {
        new_run(&stores[1]).await;
    }
    assert!(matches!(
        first.resume(&caller(first), &invocation(), &wait).await,
        Err(Error::RunningLimit)
    ));
    assert_eq!(poll(first, Selector::Latest).await.expires_at, end);
    let slots = first
        .db
        .collection::<McpProgramCaller>(CALLERS)
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    assert_eq!((slots.running.len(), slots.waiting.len()), (4, 10));
    set(first, &slots.waiting[0], doc! {"wait_expires_at":"$$NOW"}).await;
    assert_eq!(
        first.record_waiting(&extra, 1, &decision(), end).await,
        Err(Error::WaitingLimit)
    );
    assert_eq!(first.sweep().await.unwrap(), 1);
    first
        .record_waiting(&extra, 1, &decision(), end)
        .await
        .unwrap();
    let replacement = new_run(first).await;
    set(first, &replacement.id, doc! {"lease_expires_at":"$$NOW"}).await;
    new_run(&stores[1]).await;
}

#[tokio::test]
async fn selection_prefers_wait_then_active_and_checks_every_binding() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let c = caller(&a);
    let p = invocation();
    let initial = acquired(a.admit_or_select(&c, &p, Selector::Latest).await.unwrap());
    let id = selected(&initial.id);
    for selector in [id, Selector::Latest] {
        assert!(matches!(
            b.admit_or_select(&c, &p, selector).await,
            Err(Error::RunBusy)
        ));
    }
    let other = b.caller("owner", "tenant", "actor", "principal", "another-key");
    assert!(matches!(
        b.admit_or_select(&other, &p, id).await,
        Err(Error::RunNotFound)
    ));
    let mut changed = p.clone();
    changed.program.source.push(' ');
    assert!(matches!(
        b.admit_or_select(&c, &changed, id).await,
        Err(Error::RunNotFound)
    ));
    changed = p.clone();
    changed.input = service_value(r#"{"a":true,"z":"private-input"}"#);
    assert!(matches!(
        b.admit_or_select(&c, &changed, id).await,
        Err(Error::RunNotFound)
    ));
    changed = p.clone();
    changed.authority = json!({"generation":4});
    assert!(matches!(
        b.admit_or_select(&c, &changed, id).await,
        Err(Error::RunNotFound)
    ));
    assert!(matches!(
        a.admit_or_select(&c, &p, Selector::Id(Uuid::new_v4()))
            .await,
        Err(Error::RunNotFound)
    ));
    let waiting = mark(&a).await;
    let end = deadline();
    a.checkpoint(&waiting, &code_id(), &Ok(replay(1)), &Value::Null)
        .await
        .unwrap_err();
    a.record_waiting(&waiting, 1, &decision(), end)
        .await
        .unwrap();
    let active = new_run(&b).await;
    assert_ne!(initial.id, active.id);
    let wait = poll(&b, Selector::Latest).await;
    assert_eq!(wait.id, waiting.id);
    assert_eq!(wait.decision.reference, "private-decision");
    assert_eq!((wait.calls, wait.changes, wait.fuel), (1, 0, 0));
    let again = poll(&a, selected(&waiting.id)).await;
    assert_eq!((wait.expires_at, again.expires_at), (end, end));
    assert!(row(&a, &waiting.id).await.operation_digest.is_none());
    let resumed = b.resume(&c, &p, &wait).await.unwrap();
    assert!(matches!(a.resume(&c, &p, &wait).await, Err(Error::RunBusy)));
    assert!(
        matches!(&a.history(&resumed).await.unwrap().journal[0],JournalEntry { decision:Some(d),attempt:2,.. } if d==&decision())
    );
    assert_eq!(
        b.mark_dispatching(&resumed, 1, 1).await,
        Err(Error::InvalidTransition)
    );
    b.mark_dispatching(&resumed, 1, 2).await.unwrap();
    b.release_marker(&resumed, 1, &data(json!({"code":"denied"})))
        .await
        .unwrap();
    b.finish(&resumed, RunState::Error, &json!({"error":"denied"}))
        .await
        .unwrap();
    assert!(matches!(
        b.admit_or_select(&c, &p, selected(&resumed.id)).await,
        Err(Error::RunClosed)
    ));
    assert!(matches!(
        b.admit_or_select(&c, &p, Selector::Latest).await,
        Err(Error::RunBusy)
    ));
    set(&a, &active.id, doc! {"expires_at":"$$NOW"}).await;
    assert!(matches!(
        a.admit_or_select(&c, &p, selected(&active.id)).await,
        Err(Error::RunNotFound)
    ));
    assert!(matches!(b.history(&active).await, Err(Error::LeaseLost)));
}

#[tokio::test]
async fn race_takeover_and_late_journal_writes() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let lease = prepare_change(&a).await;
    let (c, p, id) = (caller(&a), invocation(), selected(&lease.id));
    a.refresh(&lease).await.unwrap();
    let renewed = row(&a, &lease.id).await;
    assert_eq!(
        renewed.lease_expires_at.unwrap().timestamp_millis()
            - renewed.updated_at.timestamp_millis(),
        LEASE_MS
    );
    set(&a, &lease.id, doc! {"lease_expires_at":"$$NOW"}).await;
    assert_eq!(a.refresh(&lease).await, Err(Error::LeaseLost));
    let result = tokio::join!(a.admit_or_select(&c, &p, id), b.admit_or_select(&c, &p, id));
    let (winner, other) = match result {
        (Ok(Selection::Acquired(l)), Err(Error::RunBusy)) => (l, &b),
        (Err(Error::RunBusy), Ok(Selection::Acquired(l))) => (l, &a),
        _ => panic!("expected one lease"),
    };
    assert!(winner.generation > lease.generation);
    set(&a, &lease.id, doc! {"lease_expires_at":"$$NOW"}).await;
    let successor = acquired(other.admit_or_select(&c, &p, id).await.unwrap());
    assert!(successor.generation > winner.generation);
    let before = bson::to_vec(&row(&a, &lease.id).await).unwrap();
    assert_eq!(
        a.checkpoint(&winner, &code_id(), &Ok(replay(2)), &json!({}))
            .await,
        Err(Error::LeaseLost)
    );
    assert_eq!(
        a.mark_dispatching(&winner, 1, 1).await,
        Err(Error::LeaseLost)
    );
    assert_eq!(
        a.settle_answered(&winner, 1, &Ok(data(json!(42)))).await,
        Err(Error::LeaseLost)
    );
    assert_eq!(
        a.record_waiting(&winner, 1, &decision(), deadline()).await,
        Err(Error::LeaseLost)
    );
    assert_eq!(bson::to_vec(&row(&b, &lease.id).await).unwrap(), before);
    other.mark_dispatching(&successor, 1, 1).await.unwrap();
}

#[tokio::test]
async fn failed_commit_never_authorizes_the_handler() {
    let (one, two) = servers().await;
    let store = Store::new(&two);
    let lease = prepare_change(&store).await;
    let admin = one.db.client().database("admin");
    let fail_commit = async |name: &str, labels: Vec<&str>| {
        admin
            .run_command(doc! {"configureFailPoint":"failCommand","mode":{"times":1},
            "data":{"failCommands":["commitTransaction"],"appName":name,
                "errorCode":2, "errorLabels":labels}})
            .await
            .unwrap();
    };
    fail_commit(one.db.name(), vec![]).await;
    let result = store.mark_dispatching(&lease, 1, 1).await;
    assert_eq!(result, Err(Error::NotMarked));
    let run = row(&store, &lease.id).await;
    assert_eq!(run.journal[0].state, PositionState::Prepared);
    assert_eq!(run.changes, 0);
    // The failed commit can leave the first transaction open on the server.
    let (fresh, server) = servers().await;
    let second = Store::new(&server);
    let lease = mark(&second).await;
    fail_commit(fresh.db.name(), vec!["UnknownTransactionCommitResult"]).await;
    let settled = second
        .settle_answered(&lease, 1, &Ok(data(Value::Null)))
        .await;
    fail_commit(fresh.db.name(), vec!["TransientTransactionError"]).await;
    let admitted = second
        .admit_or_select(&caller(&second), &invocation(), Selector::New)
        .await;
    admin
        .run_command(doc! {"configureFailPoint":"failCommand","mode":"off"})
        .await
        .unwrap();
    assert_eq!(settled, Ok(()));
    assert!(matches!(admitted, Ok(Selection::Acquired(_))));
    assert_eq!(
        row(&second, &lease.id).await.journal[0].state,
        PositionState::Answered
    );
}

#[tokio::test]
async fn crash_after_marker_blocks_only_the_same_operation_until_reconciled() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let lease = mark(&a).await;
    let c = caller(&a);
    let digest = a.change_digest(&c, &request(Effect::Change));
    let other = b.caller("owner", "tenant", "actor", "principal", "another-key");
    let mut alias = request(Effect::Change);
    alias.name = "different-spelling".into();
    alias.arguments = service_value(r#"{"a":1.0,"z":"private-argument"}"#);
    assert_eq!(b.change_digest(&c, &alias), digest);
    assert!(b.unresolved_change(&c, &digest).await.unwrap());
    assert!(!b.unresolved_change(&other, &digest).await.unwrap());
    assert!(matches!(
        a.finish(&lease, RunState::Error, &json!({})).await,
        Err(Error::InvalidTransition)
    ));
    assert_eq!(
        a.mark_dispatching(&lease, 1, 1).await,
        Err(Error::InvalidTransition)
    );
    let concurrent = prepare_change(&b).await;
    assert_eq!(
        b.mark_dispatching(&concurrent, 1, 1).await,
        Err(Error::OutcomeUnknown)
    );
    assert_eq!(row(&b, &concurrent.id).await.changes, 0);
    let independent = new_run(&b).await;
    let mut different = request(Effect::Change);
    different.operation.push('2');
    b.record_prepared(&independent, 1, &different)
        .await
        .unwrap();
    b.mark_dispatching(&independent, 1, 1).await.unwrap();
    b.settle_unknown(&independent, 1).await.unwrap();
    set(&a, &lease.id, doc! {"lease_expires_at":"$$NOW"}).await;
    assert!(matches!(
        b.admit_or_select(&c, &invocation(), selected(&lease.id)).await,
        Ok(Selection::Unknown {id,position:1,calls:1,changes:1,fuel:0}) if id == lease.id
    ));
    let run = row(&a, &lease.id).await;
    assert_eq!(run.journal[0].state, PositionState::Unknown);
    assert!(run.purge_at.is_none());
    assert_eq!(
        a.release_marker(&lease, 1, &data(json!({}))).await,
        Err(Error::LeaseLost)
    );
    set(
        &a,
        &lease.id,
        doc! {"expires_at":"$$NOW","finished_at":{"$subtract":["$$NOW",RETENTION_MS]}},
    )
    .await;
    b.sweep().await.unwrap();
    let tiny =
        b.db.collection::<Document>(RUNS)
            .find_one(doc! {"_id":&lease.id})
            .await
            .unwrap()
            .unwrap();
    assert!(!tiny.contains_key("journal") && !tiny.contains_key("purge_at"));
    assert!(a.unresolved_change(&c, &digest).await.unwrap());
    let fresh = prepare_change(&b).await;
    assert_eq!(
        b.mark_dispatching(&fresh, 1, 1).await,
        Err(Error::OutcomeUnknown)
    );
    // A bare claim with no bound receipt can never be cleared by a poll.
    assert!(!a.unresolved_change(&other, &digest).await.unwrap());
    assert!(b.unresolved_change(&c, &digest).await.unwrap());
}

#[tokio::test]
async fn reads_replay_in_order_but_never_repeat_from_terminal_storage() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let c = caller(&a);
    for outcome in [RunState::Done, RunState::Error] {
        let lease = new_run(&a).await;
        let read = request(Effect::Read);
        for i in 1..=2 {
            a.record_prepared(&lease, i, &read).await.unwrap();
        }
        assert_eq!(
            a.mark_dispatching(&lease, 1, 1).await,
            Err(Error::InvalidTransition)
        );
        assert_eq!(
            a.settle_unknown(&lease, 1).await,
            Err(Error::InvalidTransition)
        );
        let rejected = data(json!({"code":"call_failed"}));
        assert_eq!(
            a.settle_answered(&lease, 3, &Err(rejected.clone())).await,
            Err(Error::InvalidTransition)
        );
        a.settle_answered(&lease, 1, &Err(rejected.clone()))
            .await
            .unwrap();
        a.settle_answered(&lease, 2, &Ok(data(json!("private-answer"))))
            .await
            .unwrap();
        a.checkpoint(
            &lease,
            &code_id(),
            &Ok(replay(82)),
            &json!("private-budget"),
        )
        .await
        .unwrap();
        let history = a.history(&lease).await.unwrap();
        assert_eq!(
            history.invocation.program.source,
            invocation().program.source
        );
        assert_eq!(history.checkpoint.unwrap(), "private-budget");
        assert_eq!(history.replays[0].replay.log[0], "private-log");
        assert_eq!(history.replays[0].code_id, code_id());
        assert_eq!(
            (
                history.engine.as_str(),
                history.fuel,
                history.steps,
                history.changes
            ),
            (ENGINE_REVISION, 82, 82, 0)
        );
        assert_eq!(history.journal[0].bytes, rejected.len() as i64);
        assert_eq!(history.entries[2], Entry::Answer(1, Err(rejected)));
        let entry = &history.journal[1];
        assert_eq!(entry.state, PositionState::Answered);
        assert_eq!(entry.request.name, read.name);
        assert_eq!(entry.request.arguments, read.arguments);
        assert_eq!(
            entry.request.arguments.as_str(),
            r#"{"z":"private-argument","a":1}"#
        );
        assert_eq!(entry.bytes, 16);
        assert_eq!(
            history.entries[3],
            Entry::Answer(2, Ok(data(json!("private-answer"))))
        );
        let mut run = row(&a, &lease.id).await;
        assert_private(&run);
        assert!(
            a.open::<Payload>(&run, "journal", 1, run.journal[1].payload.as_ref())
                .await
                .is_err()
        );
        run.journal[1].payload.as_mut().unwrap().revision += 1;
        assert!(a.payload(&run, 1).await.is_err());
        run.owner_id = "wrong-owner".into();
        assert!(a.payload(&run, 0).await.is_err());
        a.finish(&lease, outcome, &json!({"value":"private-final"}))
            .await
            .unwrap();
        let run = row(&a, &lease.id).await;
        assert!(
            run.final_answer.is_none()
                && run.program.is_none()
                && run.input.is_none()
                && run.checkpoint.is_none()
        );
        assert!(run.journal.iter().all(|p| p.payload.is_none()));
        assert!(run.history.is_empty() && run.replays.is_empty());
        assert!(matches!(
            a.admit_or_select(&c, &invocation(), selected(&run.id))
                .await,
            Err(Error::RunClosed)
        ));
        let next = acquired(
            a.admit_or_select(&c, &invocation(), Selector::Latest)
                .await
                .unwrap(),
        );
        assert_ne!(lease.id, next.id);
        a.finish(&next, RunState::Done, &json!({})).await.unwrap();
    }
}

fn assert_private(run: &McpProgramRun) {
    let bytes = bson::to_vec(run).unwrap();
    assert!(!bytes.windows(8).any(|w| w == b"private-"));
}

#[tokio::test]
async fn fifty_positions_fit_and_the_next_is_refused() {
    let (one, _) = servers().await;
    let store = Store::new(&one);
    let lease = new_run(&store).await;
    let read = request(Effect::Read);
    for i in 1..=50 {
        store.record_prepared(&lease, i, &read).await.unwrap();
        store
            .settle_answered(&lease, i, &Ok(data(json!(i))))
            .await
            .unwrap();
    }
    assert_eq!(
        store.record_prepared(&lease, 51, &read).await,
        Err(Error::CallLimit)
    );
    let history = store.history(&lease).await.unwrap();
    assert_eq!(history.entries.len(), 100);
    assert_eq!(history.entries[99], Entry::Answer(50, Ok(data(json!(50)))));
}

#[tokio::test]
async fn missing_run_lookup_expires_the_empty_caller_only() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let c = caller(&a);
    let rows = a.db.collection::<McpProgramCaller>(CALLERS);
    for empty in [true, false] {
        if !empty {
            new_run(&a).await;
        }
        assert!(matches!(
            a.admit_or_select(&c, &invocation(), Selector::Id(Uuid::new_v4()))
                .await,
            Err(Error::RunNotFound)
        ));
        let row = rows.find_one(doc! {"_id":&c.key}).await.unwrap().unwrap();
        assert_eq!(
            row.purge_at
                .map(|end| end.timestamp_millis() - row.updated_at.timestamp_millis()),
            empty.then_some(DAY_MS)
        );
    }
}

#[tokio::test]
async fn sweep_repairs_wait_and_lease_slots_and_preserves_markers() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let expired = new_run(&a).await;
    let parked = mark(&a).await;
    a.record_waiting(&parked, 1, &decision(), deadline())
        .await
        .unwrap();
    assert_private(&row(&a, &parked.id).await);
    let lost = mark(&b).await;
    set(&a, &expired.id, doc! {"lease_expires_at":"$$NOW"}).await;
    set(&a, &parked.id, doc! {"wait_expires_at":"$$NOW"}).await;
    set(&a, &lost.id, doc! {"lease_expires_at":"$$NOW"}).await;
    assert!(matches!(
        a.admit_or_select(&caller(&a), &invocation(), selected(&parked.id))
            .await,
        Err(Error::RunClosed)
    ));
    assert_eq!(b.sweep().await.unwrap(), 2);
    assert_eq!(a.sweep().await.unwrap(), 0);
    assert_eq!(row(&a, &parked.id).await.state, RunState::Expired);
    assert_eq!(row(&a, &lost.id).await.state, RunState::Unknown);
    let slots =
        b.db.collection::<McpProgramCaller>(CALLERS)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
    assert!(slots.running.is_empty() && slots.waiting.is_empty());
    assert_eq!(
        slots.purge_at.unwrap().timestamp_millis() - slots.updated_at.timestamp_millis(),
        DAY_MS
    );
    let renewed = acquired(
        b.admit_or_select(&caller(&a), &invocation(), selected(&expired.id))
            .await
            .unwrap(),
    );
    assert!(renewed.generation > expired.generation);
    set(&b, &renewed.id, doc! {"lease_expires_at":"$$NOW"}).await;
    assert_eq!(b.keep_alive(&renewed).await, Err(Error::LeaseLost));
}

#[tokio::test]
async fn terminal_commit_controls_the_half_open_repeat_window() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let c = caller(&a);
    let lease = mark(&a).await;
    a.settle_answered(&lease, 1, &Ok(data(Value::Null)))
        .await
        .unwrap();
    assert_eq!(
        b.history(&lease).await.unwrap().entries[1],
        Entry::Answer(1, Ok(data(Value::Null)))
    );
    let result = json!({"status":"error","run":lease.id,"error":"private-error","log":["private-log"],"repeated":false});
    a.finish(&lease, RunState::Error, &result).await.unwrap();
    let run = row(&b, &lease.id).await;
    assert_private(&run);
    let finish = run.finished_at.unwrap().timestamp_millis();
    assert_eq!(
        run.purge_at.unwrap().timestamp_millis() - finish,
        RETENTION_MS
    );
    assert_eq!(
        run.answer_expires_at.unwrap().timestamp_millis() - finish,
        REPEAT_MS
    );
    assert_eq!(run.changes, 1);
    let bounds = b.db.collection::<Document>(RUNS).find_one(doc!{"_id":&lease.id})
        .projection(doc!{"before":{"$add":["$finished_at",599_999]},"end":{"$add":["$finished_at",600_000]}}).await.unwrap().unwrap();
    async fn select_at(store: &Store<'_>, now: DateTime) -> Selection {
        let caller = caller(store);
        store
            .transact(&caller, (&caller, now), |store, tx, &(caller, now)| {
                Box::pin(async move {
                    let mut slots = store.slots(caller, tx).await?;
                    slots.updated_at = now;
                    store
                        .choose(caller, &invocation(), Selector::Latest, &mut slots, tx)
                        .await
                })
            })
            .await
            .unwrap()
    }
    let Selection::Repeated(before) = select_at(&b, *bounds.get_datetime("before").unwrap()).await
    else {
        panic!("expected a repeated answer one millisecond before expiry");
    };
    assert_eq!(before["repeated"].as_str(), "true");
    assert_eq!(before["run"].as_str(), json!(lease.id).to_string());
    for selector in [Selector::Latest, selected(&lease.id)] {
        let Selection::Repeated(value) = b
            .admit_or_select(&c, &invocation(), selector)
            .await
            .unwrap()
        else {
            panic!("expected stored failure")
        };
        assert_eq!(value["repeated"].as_str(), "true");
        assert_eq!(value["error"].as_str(), result["error"].to_string());
    }
    let fresh = acquired(select_at(&b, *bounds.get_datetime("end").unwrap()).await);
    assert_ne!(fresh.id, lease.id);
    set(
        &a,
        &lease.id,
        doc! {"finished_at":{"$subtract":["$$NOW",600_000]},"answer_expires_at":"$$NOW"},
    )
    .await;
    assert!(matches!(
        a.admit_or_select(&c, &invocation(), selected(&lease.id))
            .await,
        Err(Error::RunClosed)
    ));
    assert!(row(&a, &lease.id).await.final_answer.is_some());
    a.sweep().await.unwrap();
    assert!(row(&a, &lease.id).await.final_answer.is_none());
}

#[tokio::test]
async fn erasure_stops_held_writers_and_removes_private_rows() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let lease = mark(&a).await;
    let mut tx = transaction_service::begin_journaled(&one.db).await.unwrap();
    erasure_admission::close_in_session(&one.db, "owner", &mut tx)
        .await
        .unwrap();
    tx.commit_transaction().await.unwrap();
    assert!(a.refresh(&lease).await.is_err());
    assert!(a.history(&lease).await.is_err());
    assert!(a.settle_unknown(&lease, 1).await.is_err());
    for (name, filter) in crate::services::personal_erasure_service::local::inventory("owner") {
        if [RUNS, CALLERS].contains(&name) {
            let deleted = one
                .db
                .collection::<Document>(name)
                .delete_many(filter)
                .await
                .unwrap();
            // One run and both quota records (caller and owner).
            assert_eq!(deleted.deleted_count, if name == CALLERS { 2 } else { 1 });
        }
    }
    assert!(matches!(
        a.admit_or_select(&caller(&a), &invocation(), Selector::New)
            .await,
        Err(Error::StorageUnavailable)
    ));
    for name in [RUNS, CALLERS] {
        assert_eq!(
            one.db
                .collection::<Document>(name)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
}

async fn pad_to(store: &Store<'_>, lease: &Lease, size: usize) {
    let mut run = row(store, &lease.id).await;
    let revision = run.checkpoint.as_ref().map_or(1, |p| p.revision + 1);
    run.checkpoint = Some(
        store
            .seal(&run, "checkpoint", 0, revision, &"")
            .await
            .unwrap(),
    );
    let padding = size - bson::to_vec(&run).unwrap().len();
    run.checkpoint = Some(
        store
            .seal(&run, "checkpoint", 0, revision, &"x".repeat(padding))
            .await
            .unwrap(),
    );
    assert_eq!(bson::to_vec(&run).unwrap().len(), size);
    store
        .db
        .collection::<McpProgramRun>(RUNS)
        .replace_one(doc! {"_id":&lease.id}, run)
        .await
        .unwrap();
}

#[tokio::test]
async fn bounded_marker_reserves_disposition_and_can_close_a_full_document() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let lease = prepare_change(&a).await;
    pad_to(&a, &lease, MAX_BSON).await;
    assert_eq!(
        a.mark_dispatching(&lease, 1, 1).await,
        Err(Error::NotMarked)
    );
    pad_to(&a, &lease, MAX_BSON - journal::MARK_RESERVE - 100).await;
    a.mark_dispatching(&lease, 1, 1).await.unwrap();
    let size = bson::to_vec(&row(&a, &lease.id).await).unwrap().len();
    assert!(size + journal::MARK_RESERVE <= MAX_BSON);
    pad_to(&a, &lease, MAX_BSON).await;
    a.settle_answered(&lease, 1, &Ok(data(json!({"value":"known"}))))
        .await
        .unwrap();
    let answer = json!({"value":"x".repeat(262_144),"log":["y".repeat(1024)]});
    a.finish(&lease, RunState::Done, &answer).await.unwrap();
    let final_row = row(&a, &lease.id).await;
    assert_eq!(final_row.journal[0].state, PositionState::Answered);
    assert_eq!(final_row.changes, 1);
    assert!(final_row.checkpoint.is_none());
    assert_eq!(
        a.open::<Value>(
            &final_row,
            "final_answer",
            0,
            final_row.final_answer.as_ref()
        )
        .await
        .unwrap(),
        answer
    );
}

#[tokio::test]
async fn background_wait_retains_the_claim_until_receipt() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let c = caller(&a);
    let lease = prepare_change(&a).await;
    pad_to(&a, &lease, MAX_BSON - journal::MARK_RESERVE - 100).await;
    a.mark_dispatching(&lease, 1, 1).await.unwrap();
    let decision = Decision {
        background: true,
        ..decision()
    };
    a.record_waiting(&lease, 1, &decision, deadline())
        .await
        .unwrap();
    assert!(bson::to_vec(&row(&a, &lease.id).await).unwrap().len() + journal::RESERVE <= MAX_BSON);
    let other = prepare_change(&b).await;
    assert_eq!(
        b.mark_dispatching(&other, 1, 1).await,
        Err(Error::OutcomeUnknown)
    );
    let wait = poll(&b, Selector::Latest).await;
    let resumed = b.resume(&c, &invocation(), &wait).await.unwrap();
    assert_eq!(
        b.mark_dispatching(&resumed, 1, 1).await,
        Err(Error::InvalidTransition)
    );
    b.settle_answered(&resumed, 1, &Ok(data(json!(true))))
        .await
        .unwrap();
    assert_eq!(row(&b, &resumed.id).await.changes, 1);
    b.mark_dispatching(&other, 1, 1).await.unwrap();
}

#[tokio::test]
async fn cumulative_fuel_stops_further_dispatch_only_above_the_limit() {
    let (one, _) = servers().await;
    let store = Store::new(&one);
    let lease = prepare_change(&store).await;
    for _ in 0..5 {
        store
            .checkpoint(&lease, &code_id(), &Ok(replay(2_000_000_000)), &Value::Null)
            .await
            .unwrap();
    }
    assert_eq!(store.history(&lease).await.unwrap().steps, 10_000_000_000);
    assert_eq!(
        store
            .checkpoint(&lease, &code_id(), &Ok(replay(1)), &Value::Null)
            .await,
        Err(Error::FuelLimit)
    );
    let history = store.history(&lease).await.unwrap();
    assert_eq!((history.steps, history.fuel), (10_000_000_001, 1));
    assert_eq!(
        store.mark_dispatching(&lease, 1, 1).await,
        Err(Error::FuelLimit)
    );
    assert_eq!(
        store
            .record_prepared(&lease, 2, &request(Effect::Read))
            .await,
        Err(Error::FuelLimit)
    );
}

#[tokio::test]
async fn compact_answer_limits_include_rejection_escapes_and_preserve_known_changes() {
    let (one, _) = servers().await;
    let store = Store::new(&one);
    let lease = new_run(&store).await;
    store
        .record_prepared(&lease, 1, &request(Effect::Read))
        .await
        .unwrap();
    store
        .settle_answered(&lease, 1, &Ok(data(json!([1.0, -0.0, "\n\""]))))
        .await
        .unwrap();
    assert_eq!(
        row(&store, &lease.id).await.journal[0].bytes,
        r#"[1,-0,"\n\""]"#.len() as i64
    );
    let lease = mark(&store).await;
    let mut rejection = json!({"code":"tool_error","value":""});
    rejection["value"] = json!("x".repeat(1_048_577 - rejection.to_string().len()));
    assert_eq!(
        store
            .settle_answered(&lease, 1, &Err(data(rejection)))
            .await,
        Err(Error::AnswerTooLarge)
    );
    let run = row(&store, &lease.id).await;
    assert_eq!(run.state, RunState::Error);
    assert_eq!(run.journal[0].state, PositionState::Answered);
    assert_eq!(run.journal[0].bytes, 1_048_577);
    assert!(run.operation_digest.is_none());
    let Selection::Repeated(answer) = store
        .admit_or_select(&caller(&store), &invocation(), selected(&lease.id))
        .await
        .unwrap()
    else {
        panic!("missing size failure")
    };
    assert_eq!(answer["error"].as_str(), r#""answer_too_large""#);
    assert_eq!(answer["changes"].as_str(), "1");
    let lease = new_run(&store).await;
    for n in 1..=4 {
        store
            .record_prepared(&lease, n, &request(Effect::Read))
            .await
            .unwrap();
        store
            .settle_answered(&lease, n, &Ok(data(json!("x".repeat(1_048_574)))))
            .await
            .unwrap();
    }
    store
        .record_prepared(&lease, 5, &request(Effect::Change))
        .await
        .unwrap();
    store.mark_dispatching(&lease, 5, 1).await.unwrap();
    assert_eq!(
        store
            .settle_answered(&lease, 5, &Ok(data(Value::Null)))
            .await,
        Err(Error::AnswersTooLarge)
    );
    let run = row(&store, &lease.id).await;
    assert_eq!(run.state, RunState::Error);
    assert_eq!(run.changes, 1);
    assert_eq!(run.journal[4].state, PositionState::Answered);
}

#[tokio::test]
async fn replay_each_saved_prefix_on_another_server() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let engine = Engine::new().unwrap();
    for first in [1, 2] {
        let mut invocation = invocation();
        invocation.program.source = if first == 1 {
            "return Promise.all([request('a', input).then(x=>request('c',x)), request('b',{})])"
        } else {
            "return Promise.all([request('a', input), request('b',{}).then(x=>request('c',x))])"
        }
        .into();
        let code = engine.code_id(&invocation.program, Limits::CODE);
        let mut lease = acquired(
            a.admit_or_select(&caller(&a), &invocation, Selector::New)
                .await
                .unwrap(),
        );
        let ordered = service_value(r#"{"z":-0,"a":0.0000001}"#);
        for answer in [Some(1), Some(2), Some(3), None] {
            let h = a.history(&lease).await.unwrap();
            let result = engine.replay(
                &invocation.program,
                &invocation.input,
                &h.entries,
                Limits::CODE,
            );
            a.checkpoint(&lease, &code, &result, &Value::Null)
                .await
                .unwrap();
            match result.unwrap().outcome {
                Outcome::Waiting(asks) => {
                    for ask in asks {
                        let prepared = Request {
                            name: ask.name,
                            arguments: ask.args,
                            ..request(Effect::Read)
                        };
                        a.record_prepared(&lease, ask.n as i32, &prepared)
                            .await
                            .unwrap();
                    }
                    let n = answer.unwrap();
                    let value = Ok(ordered.clone());
                    if n == 1 && first == 2 {
                        // B settles before A parks. B's callback will issue C.
                        a.settle_answered(&lease, 2, &value).await.unwrap();
                        a.record_waiting(&lease, 1, &decision(), deadline())
                            .await
                            .unwrap();
                        let Selection::Waiting(wait) = b
                            .admit_or_select(&caller(&b), &invocation, selected(&lease.id))
                            .await
                            .unwrap()
                        else {
                            panic!("missing wait")
                        };
                        lease = b.resume(&caller(&b), &invocation, &wait).await.unwrap();
                    }
                    a.settle_answered(&lease, n, &value).await.unwrap();
                    if n == 1 {
                        if first == 1 {
                            // A's callback issues C on the next replay. B
                            // arrived before that replay and must be durable.
                            a.settle_answered(&lease, 2, &value).await.unwrap();
                        }
                        set(&a, &lease.id, doc! {"lease_expires_at":"$$NOW"}).await;
                        lease = acquired(
                            b.admit_or_select(&caller(&b), &invocation, selected(&lease.id))
                                .await
                                .unwrap(),
                        );
                        let saved = b.history(&lease).await.unwrap();
                        assert_eq!(saved.buffered, [(2, value)]);
                        assert_eq!(saved.entries.len(), 3);
                    }
                }
                Outcome::Done(_) => assert!(answer.is_none()),
                _ => panic!("unexpected outcome"),
            }
        }
        assert_private(&row(&a, &lease.id).await);
        set(&a, &lease.id, doc! {"lease_expires_at":"$$NOW"}).await;
        let lease = acquired(
            b.admit_or_select(&caller(&a), &invocation, selected(&lease.id))
                .await
                .unwrap(),
        );
        let h = b.history(&lease).await.unwrap();
        assert_eq!(h.invocation.input, invocation.input);
        assert_eq!(h.invocation.program, invocation.program);
        assert_eq!(
            h.invocation.input.as_str(),
            r#"{"z":"private-input","a":true}"#
        );
        assert_eq!(
            h.invocation.program.bindings.as_str(),
            r#"{"names":["private-alias"],"aliases":[]}"#
        );
        assert_eq!(h.entries[2], Entry::Answer(1, Ok(ordered.clone())));
        let ask_index = if first == 1 { 3 } else { 4 };
        assert_eq!(
            h.entries[7 - ask_index],
            Entry::Answer(2, Ok(ordered.clone()))
        );
        assert!(matches!(&h.entries[ask_index],Entry::Ask(r) if r.n==3 && r.name=="c"));
        assert_eq!(
            h.replays
                .iter()
                .map(|r| r.after_entries)
                .collect::<Vec<_>>(),
            if first == 1 {
                [0, 3, 5, 6]
            } else {
                [0, 3, 4, 6]
            }
        );
        assert_eq!(
            h.replays[1].replay.open,
            if first == 1 { vec![2, 3] } else { vec![2] }
        );
        let current_id = engine.code_id(&h.invocation.program, Limits::CODE);
        for saved in h.replays {
            assert_eq!(saved.engine, ENGINE_REVISION);
            let result = engine
                .replay(
                    &h.invocation.program,
                    &h.invocation.input,
                    &h.entries[..saved.after_entries],
                    saved.code_id.limits,
                )
                .unwrap();
            assert!(result.agrees_with(&current_id, &saved.replay, &saved.code_id));
        }
    }
}

#[tokio::test]
async fn faults_cuts_and_host_errors_keep_distinct_replay_accounting() {
    let (one, _) = servers().await;
    let store = Store::new(&one);
    let lease = new_run(&store).await;
    let mut code = code_id();
    let outcomes = [
        Outcome::Failed(Fault::Uncaught {
            message: "private-fault".into(),
            line: 1,
            column: 2,
            answer: Some(2),
        }),
        Outcome::Cut {
            prefix: "private-cut".into(),
            full_bytes: 300002,
        },
        Outcome::Done(service_value(r#"{"z":-0,"a":1e-7}"#)),
    ];
    for outcome in &outcomes {
        let result = Ok(Replay {
            outcome: outcome.clone(),
            ..replay(10)
        });
        store
            .checkpoint(&lease, &code, &result, &Value::Null)
            .await
            .unwrap();
    }
    store
        .checkpoint(
            &lease,
            &code,
            &Err(program_engine::Error::HostMemory),
            &Value::Null,
        )
        .await
        .unwrap();
    code.limits.fuel = 200;
    store
        .checkpoint(
            &lease,
            &code,
            &Err(program_engine::Error::InvalidJson),
            &Value::Null,
        )
        .await
        .unwrap();
    let history = store.history(&lease).await.unwrap();
    assert_eq!((history.steps, history.fuel), (2_000_000_230, 200));
    assert_eq!(history.replays.len(), 3);
    for (saved, expected) in history.replays.iter().zip(outcomes) {
        assert_eq!(saved.replay.outcome, expected);
    }
    assert_private(&row(&store, &lease.id).await);
}

#[test]
fn outside_the_engine_domain_service_text_survives_verbatim() {
    let deep = format!("{}0{}", "[".repeat(65), "]".repeat(65));
    for text in [
        r#" {"n":1,"n":2} "#,
        "9007199254740992",
        "-9007199254740992",
        &deep,
        " invalid\n",
    ] {
        assert_eq!(service_value(text), data(json!(text)));
    }
    assert_eq!(service_value("  1.0 ").as_str(), "1");
}

#[tokio::test]
async fn a_repeated_success_preserves_the_compact_value() {
    #[derive(Serialize)]
    struct Success {
        value: Data,
        repeated: bool,
    }
    let (one, _) = servers().await;
    let store = Store::new(&one);
    let lease = mark(&store).await;
    let value = service_value(r#"{"z":-0,"b":1e-7,"a":true}"#);
    store
        .settle_answered(&lease, 1, &Ok(value.clone()))
        .await
        .unwrap();
    store
        .finish(
            &lease,
            RunState::Done,
            &Success {
                value: value.clone(),
                repeated: false,
            },
        )
        .await
        .unwrap();
    let Selection::Repeated(answer) = store
        .admit_or_select(&caller(&store), &invocation(), Selector::Latest)
        .await
        .unwrap()
    else {
        panic!("expected cached value")
    };
    assert_eq!(answer["value"].as_str(), value.as_str());
    assert_eq!(answer["repeated"].as_str(), "true");
}

#[tokio::test]
async fn expired_wait_after_change_repeats_with_or_without_a_sweep() {
    for (effect, sweep) in [
        (Effect::Read, false),
        (Effect::Read, true),
        (Effect::Change, false),
        (Effect::Change, true),
    ] {
        let (one, two) = servers().await;
        let (a, b) = (Store::new(&one), Store::new(&two));
        let lease = mark(&a).await;
        a.settle_answered(&lease, 1, &Ok(data(Value::Null)))
            .await
            .unwrap();
        let mut second = request(effect);
        second.operation = "second-operation".into();
        a.record_prepared(&lease, 2, &second).await.unwrap();
        if effect == Effect::Change {
            a.mark_dispatching(&lease, 2, 1).await.unwrap();
        }
        a.record_waiting(&lease, 2, &decision(), deadline())
            .await
            .unwrap();
        let end = row(&a, &lease.id).await.expires_at;
        set(&a, &lease.id, doc! {"wait_expires_at":"$$NOW"}).await;
        if sweep {
            assert_eq!(b.sweep().await.unwrap(), 1);
        }
        for selector in [Selector::Latest, selected(&lease.id)] {
            let Selection::Repeated(value) = b
                .admit_or_select(&caller(&a), &invocation(), selector)
                .await
                .unwrap()
            else {
                panic!("expected cached expiry")
            };
            assert_eq!(value["error"].as_str(), r#""expired""#);
            assert_eq!(value["changes"].as_str(), "1");
        }
        assert_eq!(row(&a, &lease.id).await.expires_at, end);
        assert_eq!(a.sweep().await.unwrap(), 0);
    }
}

#[tokio::test]
async fn run_deadline_preserves_the_entire_change_repeat_window() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    for completed in [true, false] {
        let lease = mark(&a).await;
        a.settle_answered(&lease, 1, &Ok(data(Value::Null)))
            .await
            .unwrap();
        if completed {
            a.finish(&lease, RunState::Done, &json!({"run":lease.id}))
                .await
                .unwrap();
        }
        set(&a, &lease.id, doc! {"expires_at":"$$NOW"}).await;
        for selector in [selected(&lease.id), Selector::Latest] {
            let Selection::Repeated(value) = a
                .admit_or_select(&caller(&a), &invocation(), selector)
                .await
                .unwrap()
            else {
                panic!("expected cached result")
            };
            assert_eq!(value["run"].as_str(), json!(lease.id).to_string());
        }
    }
}

async fn overdue_proposal(store: &Store<'_>, state: Option<&str>) -> (Invocation, Lease) {
    overdue_for(store, &caller(store), request(Effect::Change), state).await
}

async fn overdue_for(
    store: &Store<'_>,
    who: &Caller,
    change: Request,
    state: Option<&str>,
) -> (Invocation, Lease) {
    let mut input = invocation();
    input.authority["key"] = json!("bound-key");
    let lease = acquired(
        store
            .admit_or_select(who, &input, Selector::New)
            .await
            .unwrap(),
    );
    store.record_prepared(&lease, 1, &change).await.unwrap();
    store.mark_dispatching(&lease, 1, 1).await.unwrap();
    let pending = nyxid_programs::Pending {
        background: true,
        assistant_proposal: false,
        reason: nyxid_programs::Reason::ApprovalRequired,
        expires_ms: deadline().timestamp_millis() as u64,
        reference: lease.id.clone(),
    };
    let d = Decision {
        reference: serde_json::to_string(&(pending, false)).unwrap(),
        background: true,
        ..decision()
    };
    store
        .record_waiting(&lease, 1, &d, deadline())
        .await
        .unwrap();
    set(store, &lease.id, doc! {"wait_expires_at":"$$NOW"}).await;
    if let Some(state) = state {
        proposal_row(store, &lease.id, state).await;
    }
    (input, lease)
}

async fn proposal_row(store: &Store<'_>, id: &str, state: &str) {
    store
        .db
        .collection::<Document>("approval_requests")
        .insert_one(doc! {
            "_id":id,"user_id":"owner","status":"approved",
            "execution_proposal":{"version":2,"v2":{"key_id":"bound-key","state":state,"http_status":200}}
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn newer_proposal_stays_pending_with_backoff_until_understood() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let (_, lease) = overdue_proposal(&a, Some("completed")).await;
    let proposals = a.db.collection::<Document>("approval_requests");
    proposals
        .update_one(
            doc! {"_id":&lease.id},
            doc! {"$set":{"execution_proposal.version":6_i64}},
        )
        .await
        .unwrap();
    for delay in [30_000, 60_000] {
        set(&a, &lease.id, doc! {"next_reconcile_at":"$$NOW"}).await;
        assert_eq!(a.sweep().await.unwrap(), 0);
        assert_eq!(
            a.db.collection::<Document>(RUNS)
                .count_documents(doc! {
                    "_id":&lease.id,"state":"waiting","operation_digest":{"$type":"string"},
                    "reconcile_delay_ms":delay,"journal.0.payload":{"$type":"object"}
                })
                .await
                .unwrap(),
            1
        );
    }
    proposals
        .update_one(
            doc! {"_id":&lease.id},
            doc! {"$set":{"execution_proposal.version":2,"execution_proposal.v2.key_id":"wrong"}},
        )
        .await
        .unwrap();
    set(&a, &lease.id, doc! {"next_reconcile_at":"$$NOW"}).await;
    assert_eq!(a.sweep().await.unwrap(), 1);
    assert!(row(&a, &lease.id).await.journal[0].payload.is_none());
}

#[tokio::test]
async fn expired_background_wait_preserves_completed_receipt_before_and_after_sweep() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    for sweep in [false, true] {
        let (input, lease) = overdue_proposal(&a, Some("completed")).await;
        if sweep {
            assert_eq!(a.sweep().await.unwrap(), 0);
        }
        let c = caller(&a);
        let Selection::Waiting(wait) = a
            .admit_or_select(&c, &input, selected(&lease.id))
            .await
            .unwrap()
        else {
            panic!("completed receipt was discarded")
        };
        let (first, second) =
            tokio::join!(a.resume(&c, &input, &wait), b.resume(&c, &input, &wait));
        let winner = match (first, second) {
            (Ok(l), Err(Error::RunBusy)) | (Err(Error::RunBusy), Ok(l)) => l,
            _ => panic!("a resume contender lost the run"),
        };
        a.settle_answered(&winner, 1, &Ok(data(json!(7))))
            .await
            .unwrap();
        a.finish(&winner, RunState::Done, &json!({"status":"done","value":7}))
            .await
            .unwrap();
        assert_eq!(row(&b, &winner.id).await.changes, 1);
    }
}

#[tokio::test]
async fn authoritative_receipts_reconcile_on_poll_sweep_and_conflict() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let c = caller(&a);
    let digest = a.change_digest(&c, &request(Effect::Change));
    for via in ["poll", "sweep", "conflict"] {
        let (input, lease) = overdue_proposal(&a, Some("dispatched")).await;
        set(&a, &lease.id, doc! {"expires_at":"$$NOW"}).await;
        assert_eq!(a.sweep().await.unwrap(), 1);
        assert!(a.unresolved_change(&c, &digest).await.unwrap());
        assert_eq!(row(&a, &lease.id).await.state, RunState::Unknown);
        a.db.collection::<Document>("approval_requests")
            .update_one(
                doc! {"_id":&lease.id},
                doc! {"$set":{"execution_proposal.v2.state":"completed"}},
            )
            .await
            .unwrap();
        set(&a, &lease.id, doc! {"next_reconcile_at":"$$NOW"}).await;
        match via {
            "poll" => {
                a.admit_or_select(&c, &input, selected(&lease.id))
                    .await
                    .unwrap();
            }
            "sweep" => {
                a.sweep().await.unwrap();
            }
            _ => assert!(!a.unresolved_change(&c, &digest).await.unwrap()),
        }
        let updated = row(&a, &lease.id).await;
        assert!(updated.operation_digest.is_none() && updated.journal[0].payload.is_none());
    }
    for status in ["expired", "not_sent", "denied"] {
        let (_, lease) = overdue_proposal(&a, Some(status)).await;
        assert_eq!(a.sweep().await.unwrap(), 1);
        let row = row(&a, &lease.id).await;
        assert!(row.operation_digest.is_none());
        assert_eq!(row.changes, 0);
    }
}

#[tokio::test]
async fn closed_read_cannot_veto_fresh_work_but_repeat_still_checks_access() {
    let (one, _) = servers().await;
    let mut a = Store::new(&one);
    let c = caller(&a);
    let lease = new_run(&a).await;
    a.record_prepared(&lease, 1, &request(Effect::Read))
        .await
        .unwrap();
    a.settle_answered(&lease, 1, &Ok(data(json!(1))))
        .await
        .unwrap();
    a.finish(&lease, RunState::Done, &json!({})).await.unwrap();
    a.bind_access(&c, std::iter::empty());
    let next = acquired(
        a.admit_or_select(&c, &invocation(), Selector::Latest)
            .await
            .unwrap(),
    );
    assert_ne!(next.id, lease.id);
    a.finish(&next, RunState::Done, &json!({})).await.unwrap();
    a.visible = None;
    let change = mark(&a).await;
    a.settle_answered(&change, 1, &Ok(data(json!(1))))
        .await
        .unwrap();
    a.finish(&change, RunState::Done, &json!({})).await.unwrap();
    a.bind_access(&c, std::iter::empty());
    assert!(matches!(
        a.admit_or_select(&c, &invocation(), Selector::Latest).await,
        Err(Error::AccessChanged)
    ));
}

#[tokio::test]
async fn expired_pre_send_wait_releases_the_marker() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let lease = mark(&a).await;
    let result = a
        .record_waiting(&lease, 1, &decision(), DateTime::from_millis(0))
        .await;
    let run = row(&a, &lease.id).await;
    assert_eq!(run.state, RunState::Expired);
    assert_eq!(run.changes, 0);
    assert!(run.operation_digest.is_none());
    assert_eq!(result, Err(Error::RunClosed));
    mark(&a).await;
}

#[tokio::test]
async fn receipt_timeout_can_close_only_the_just_answered_read() {
    use nyxid_programs::{
        Failure,
        answer::{Counts, failure},
        limits::DEFAULT,
    };

    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let c = caller(&a);
    let input = invocation();
    for advance in [false, true] {
        let lease = new_run(&a).await;
        a.checkpoint(&lease, &code_id(), &Ok(replay(1)), &Value::Null)
            .await
            .unwrap();
        for n in 1..=2 {
            a.record_prepared(&lease, n, &request(Effect::Read))
                .await
                .unwrap();
        }
        let decision = Decision {
            background: true,
            ..decision()
        };
        let wait = a
            .park(&lease, 1, &decision, deadline(), None)
            .await
            .unwrap();
        let lease = b.resume(&c, &input, &wait).await.unwrap();
        let answer = Ok(data(json!(87)));
        b.settle_answered(&lease, 1, &answer).await.unwrap();
        let timeout = failure(
            &DEFAULT,
            &lease.id,
            Counts {
                calls: 2,
                ..Default::default()
            },
            Failure("time_limit"),
            Some(1),
        );
        if advance {
            b.checkpoint(&lease, &code_id(), &Ok(replay(2)), &Value::Null)
                .await
                .unwrap();
            assert_eq!(
                b.finish_read_timeout(&lease, 1, &timeout).await,
                Err(Error::InvalidTransition)
            );
            assert_eq!(
                a.history(&lease).await.unwrap().entries[2],
                Entry::Answer(1, answer)
            );
            continue;
        }
        b.finish_read_timeout(&lease, 1, &timeout).await.unwrap();
        let run = row(&a, &lease.id).await;
        assert_eq!(run.journal[0].state, PositionState::Answered);
        assert_eq!(run.changes, 0);
        let Selection::Repeated(out) = a
            .admit_or_select(&c, &input, selected(&lease.id))
            .await
            .unwrap()
        else {
            panic!("expected a retained timeout");
        };
        assert_eq!(out["error"].to_json(), "time_limit");
        assert_eq!(out["call"].to_json(), 1);
        assert_eq!(out["repeated"].to_json(), true);
    }
}

#[tokio::test]
async fn reverse_read_arrival_survives_an_approval_wait() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let lease = new_run(&a).await;
    for n in 1..=2 {
        a.record_prepared(&lease, n, &request(Effect::Read))
            .await
            .unwrap();
    }
    a.settle_answered(&lease, 2, &Ok(data(json!(2))))
        .await
        .unwrap();
    a.record_waiting(&lease, 1, &decision(), deadline())
        .await
        .unwrap();
    let wait = poll(&b, Selector::Latest).await;
    let lease = b.resume(&caller(&b), &invocation(), &wait).await.unwrap();
    let h = b.history(&lease).await.unwrap();
    assert_eq!(h.journal[1].state, PositionState::Answered);
    assert_eq!(h.entries.len(), 2);
    b.settle_answered(&lease, 1, &Ok(data(json!(1))))
        .await
        .unwrap();
    let h = b.history(&lease).await.unwrap();
    assert_eq!(&h.entries[2..], &[Entry::Answer(1, Ok(data(json!(1))))]);
}

#[tokio::test]
async fn reverse_read_arrival_charges_the_cumulative_limit_in_request_order() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let lease = prepare_change(&a).await;
    for n in 2..=5 {
        a.record_prepared(&lease, n, &request(Effect::Read))
            .await
            .unwrap();
    }
    a.mark_dispatching(&lease, 1, 1).await.unwrap();
    let full = Ok(data(json!("x".repeat(1_048_574))));
    for n in [1, 2, 3, 5, 4] {
        a.settle_answered(&lease, n, &full).await.unwrap();
    }
    let run = row(&a, &lease.id).await;
    assert_eq!(run.state, RunState::Running);
    assert_eq!(run.journal[4].bytes, 1_048_576);
    let h = a.history(&lease).await.unwrap();
    assert_eq!(h.buffered, [(5, full.clone())]);
    assert_eq!(
        a.settle_answered(&lease, 5, &full).await,
        Err(Error::AnswersTooLarge)
    );
    let Selection::Repeated(answer) = a
        .admit_or_select(&caller(&a), &invocation(), selected(&lease.id))
        .await
        .unwrap()
    else {
        panic!("missing error")
    };
    assert_eq!(answer["call"].as_str(), "5");
    assert_eq!(answer["error"].as_str(), r#""answers_too_large""#);
}

#[tokio::test]
async fn raw_value_key_is_data_in_arguments_and_a_settled_change() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let object = service_value(r#"{"$serde_json::private::RawValue":"7"}"#);
    let change = Request {
        arguments: object.clone(),
        ..request(Effect::Change)
    };
    let scalar = Request {
        arguments: service_value("7"),
        ..change.clone()
    };
    assert_ne!(
        a.change_digest(&caller(&a), &change),
        a.change_digest(&caller(&a), &scalar)
    );
    let lease = new_run(&a).await;
    a.record_prepared(&lease, 1, &change).await.unwrap();
    a.mark_dispatching(&lease, 1, 1).await.unwrap();
    a.settle_answered(&lease, 1, &Ok(object.clone()))
        .await
        .unwrap();
    let h = b.history(&lease).await.unwrap();
    assert_eq!(h.journal[0].request.arguments, object);
    assert_eq!(h.entries[1], Entry::Answer(1, Ok(object.clone())));
    let result = BTreeMap::from([("value", object.clone())]);
    b.finish(&lease, RunState::Done, &result).await.unwrap();
    let Selection::Repeated(answer) = a
        .admit_or_select(&caller(&a), &invocation(), selected(&lease.id))
        .await
        .unwrap()
    else {
        panic!("missing answer")
    };
    assert_eq!(answer["value"].as_str(), object.as_str());
}

#[tokio::test]
async fn checkpoint_and_position_recover_a_partial_read_group_without_duplicate_values() {
    use nyxid_programs::{Journal, Progress, Reply, Stop, answer::Audience};
    let (one, two) = servers().await;
    let journal = |state| {
        let store = Store::new(state);
        RunJournal {
            caller: caller(&store),
            store,
            authority: invocation().authority,
            audience: Audience::External,
        }
    };
    let (a, b) = (journal(&one), journal(&two));
    let input = invocation();
    let lease = new_run(&a.store).await;
    let mut progress = Progress {
        reads: vec![(1, 1), (2, 1)],
        ..Default::default()
    };
    a.checkpoint(&lease, &code_id(), &Ok(replay(100)), &progress)
        .await
        .unwrap();
    for n in 1..=2 {
        a.store
            .record_prepared(&lease, n, &request(Effect::Read))
            .await
            .unwrap();
    }
    let answer = Ok(service_value(r#"{"$serde_json::private::RawValue":"7"}"#));
    progress.ready.push((2, Reply::Known(answer.clone())));
    a.progress(&lease, &progress).await.unwrap();
    let persisted = b.store.load_history::<Progress>(&lease).await.unwrap();
    assert!(persisted.checkpoint.unwrap().ready.is_empty());
    assert_eq!(persisted.buffered, [(2, answer.clone())]);
    assert_eq!(persisted.entries.len(), 2);
    set(&a.store, &lease.id, doc! {"lease_expires_at":"$$NOW"}).await;
    let lease = acquired(
        b.store
            .admit_or_select(&b.caller, &input, selected(&lease.id))
            .await
            .unwrap(),
    );
    let mut updated = input.program.clone();
    updated.prelude.push_str("// updated");
    let h = b.history(&lease, &updated, &input.input).await.unwrap();
    assert_eq!(h.prelude.as_ref(), Some(&input.program.prelude));
    updated.bindings = service_value("[]");
    assert!(matches!(
        b.history(&lease, &updated, &input.input).await,
        Err(nyxid_programs::Failure("replay_mismatch"))
    ));
    assert!(matches!(h.progress.ready.as_slice(), [(2,Reply::Known(value))] if value==&answer));
    progress.ready = vec![
        (1, Reply::Known(answer.clone())),
        (2, Reply::Stopped(Stop::AnswersTooLarge)),
    ];
    b.progress(&lease, &progress).await.unwrap();
    let h = b
        .history(&lease, &input.program, &input.input)
        .await
        .unwrap();
    assert_eq!(h.progress.ready.len(), 2);
    assert!(
        h.progress
            .ready
            .iter()
            .any(|(n, r)| *n == 2 && matches!(r, Reply::Stopped(Stop::AnswersTooLarge)))
    );
    assert_eq!(h.entries.len(), 2);
}

#[tokio::test]
async fn owner_slots_span_keys_and_replicas_and_refuse_before_a_marker() {
    let (one, two) = servers().await;
    let stores = [Store::new(&one), Store::new(&two)];
    let mut live = vec![];
    for i in 0..9 {
        let store = &stores[i % 2];
        let key = store.caller("owner", "tenant", "actor", "principal", &format!("key-{i}"));
        let result = store
            .admit_or_select(&key, &invocation(), Selector::New)
            .await;
        if i == 8 {
            assert!(matches!(result, Err(Error::OwnerRunningLimit)));
        } else {
            live.push(acquired(result.unwrap()));
        }
    }
    let store = &stores[0];
    assert_eq!(
        store
            .db
            .collection::<Document>(RUNS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        8
    );
    for i in 0..20 {
        let lease = if let Some(lease) = live.pop() {
            lease
        } else {
            let key = store.caller(
                "owner",
                "tenant",
                "actor",
                "principal",
                &format!("other-{i}"),
            );
            acquired(
                store
                    .admit_or_select(&key, &invocation(), Selector::New)
                    .await
                    .unwrap(),
            )
        };
        store
            .record_prepared(&lease, 1, &request(Effect::Read))
            .await
            .unwrap();
        store
            .record_waiting(&lease, 1, &decision(), deadline())
            .await
            .unwrap();
    }
    let blocked = prepare_change(store).await;
    let before = row(store, &blocked.id).await;
    assert_eq!(
        store.mark_dispatching(&blocked, 1, 1).await,
        Err(Error::OwnerWaitingLimit)
    );
    assert_eq!(
        bson::to_vec(&before).unwrap(),
        bson::to_vec(&row(store, &blocked.id).await).unwrap()
    );
}

pub(crate) async fn assert_access_change(before: Value, after: Value) {
    assert_ne!(before, after, "live authority must reject this transition");
    let (one, two) = servers().await;
    let mut a = Store::new(&one);
    let mut b = Store::new(&two);
    a.access = before;
    b.access = after;
    let key = caller(&a);
    for store in [&mut a, &mut b] {
        store.bind_access(&key, std::iter::once(request(Effect::Read).generations));
    }
    let lease = new_run(&a).await;
    a.record_prepared(&lease, 1, &request(Effect::Read))
        .await
        .unwrap();
    a.record_waiting(&lease, 1, &decision(), deadline())
        .await
        .unwrap();
    assert!(matches!(
        a.admit_or_select(&key, &invocation(), Selector::Latest)
            .await,
        Ok(Selection::Waiting(_))
    ));
    for selector in [Selector::Latest, selected(&lease.id)] {
        assert!(matches!(
            b.admit_or_select(&key, &invocation(), selector).await,
            Err(Error::AccessChanged)
        ));
    }
    assert_eq!(b.delivery(&key, &lease.id).await, Err(Error::AccessChanged));
}

#[tokio::test]
async fn parallel_read_cards_retry_the_same_run_and_audit_connected_waits() {
    use nyxid_programs::{self as runner, Journal, Progress, answer::Audience};
    let (one, _) = servers().await;
    let store = Store::new(&one);
    let journal = RunJournal {
        caller: caller(&store),
        store,
        authority: invocation().authority,
        audience: Audience::External,
    };
    let lease = new_run(&journal.store).await;
    let progress = Progress {
        reads: vec![(1, 1), (2, 1)],
        ..Default::default()
    };
    journal
        .checkpoint(&lease, &code_id(), &Ok(replay(100)), &progress)
        .await
        .unwrap();
    for n in 1..=2 {
        journal
            .store
            .record_prepared(&lease, n, &request(Effect::Read))
            .await
            .unwrap();
    }
    journal.progress(&lease, &progress).await.unwrap();
    let card = |n: u32| {
        let state = &one;
        let lease = &lease;
        async move {
            let actor = super::super::audit_service::AuditActor {
                user_id: "owner".into(),
                ip_address: Some("127.0.0.1".into()),
                user_agent: Some("program-test".into()),
                api_key_name: Some("two reads".into()),
                api_key_id: Some("key".into()),
            };
            let p = runner::Prepared {
                request: program_engine::Request {
                    n,
                    name: "private-tool".into(),
                    args: data(json!({})),
                },
                binding: runner::Binding {
                    connection: "test".into(),
                    destination: "test".into(),
                    operation: "test".into(),
                    read: true,
                    generations: Value::Null,
                },
                attempt: 1,
                continuation: None,
            };
            let ((), limit) = dispatch(
                state,
                lease,
                &p,
                runner::ActiveTime::default(),
                actor,
                async {
                    if n == 1 {
                        assert!(connected_wait().await.unwrap().is_some());
                    }
                    transaction::run(&state.db, async |tx| {
                        bind_card(
                            tx,
                            runner::Reason::AcknowledgementRequired,
                            &format!("card-{n}"),
                            deadline().to_chrono(),
                            false,
                        )
                        .await
                        .map_err(|e| match e {
                            AppError::DatabaseError(source) => source,
                            _ => panic!("non-retryable card error {e}"),
                        })
                    })
                    .await
                    .unwrap();
                },
            )
            .await;
            assert!(!limit);
        }
    };
    tokio::join!(card(1), card(2));
    let run = row(&journal.store, &lease.id).await;
    for i in 0..2 {
        let saved = journal
            .store
            .payload(&run, i)
            .await
            .unwrap()
            .decision
            .unwrap();
        assert_eq!(
            adapter::pending(&saved).unwrap().0.reference,
            format!("card-{}", i + 1)
        );
    }
    assert_eq!(one.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
        .count_documents(doc!{"event_type":"mcp_program_waiting","user_agent":"program-test","api_key_name":"two reads"}).await.unwrap(),1);
}

#[tokio::test]
async fn program_accepted_sweep_requires_complete_response() {
    for accepted in [false, true] {
        let (one, _) = servers().await;
        let a = Store::new(&one);
        let c = caller(&a);
        let digest = a.change_digest(&c, &request(Effect::Change));
        let (_, lease) = overdue_proposal(&a, None).await;
        let mut proposal = doc! {"key_id":"bound-key","state":"unknown","http_status":202,
        "failure_code":"provider_completion_pending","program":true};
        if accepted {
            proposal.insert("program_accepted", true);
        }
        a.db.collection::<Document>("approval_requests")
            .insert_one(doc! {
                "_id":&lease.id,"user_id":"owner","status":"approved","activity_outcome":"pending",
                "execution_proposal":{"version":1,"v1":proposal}
            })
            .await
            .unwrap();
        // Fully expire the run. Before then a completed receipt stays
        // available to its original program.
        set(&a, &lease.id, doc! {"expires_at":"$$NOW"}).await;
        a.sweep().await.unwrap();
        assert_eq!(a.unresolved_change(&c, &digest).await.unwrap(), !accepted);
    }
}

#[tokio::test]
async fn program_unconfirmed_write_sweep_preserves_claim() {
    for (status, code) in [
        (200, "provider_application_rejected"),
        (403, "provider_http_rejected"),
    ] {
        let (one, _) = servers().await;
        let a = Store::new(&one);
        let c = caller(&a);
        let digest = a.change_digest(&c, &request(Effect::Change));
        let (_, lease) = overdue_proposal(&a, None).await;
        a.db.collection::<Document>("approval_requests")
            .insert_one(doc! {
                "_id":&lease.id,"user_id":"owner","status":"approved","activity_outcome":"failed",
                "execution_proposal":{"version":5,"v4":{"key_id":"bound-key","state":"completed",
                    "http_status":status,"failure_code":code,"program":true}}
            })
            .await
            .unwrap();
        a.sweep().await.unwrap();
        assert_eq!(row(&a, &lease.id).await.state, RunState::Unknown);
        assert!(a.unresolved_change(&c, &digest).await.unwrap());
        let other = prepare_change(&a).await;
        assert_eq!(
            a.mark_dispatching(&other, 1, 1).await,
            Err(Error::OutcomeUnknown)
        );
    }
}

#[tokio::test]
async fn uncertain_completed_proposals_stay_claimed_on_poll_sweep_and_conflict() {
    for status in [408, 504] {
        for arm in ["v1", "v2", "v3", "v4"] {
            let (one, _) = servers().await;
            let a = Store::new(&one);
            let c = caller(&a);
            let digest = a.change_digest(&c, &request(Effect::Change));
            let (input, lease) = overdue_proposal(&a, None).await;
            let mut envelope = doc! {"version": arm[1..].parse::<i32>().unwrap()};
            envelope.insert(
                arm,
                doc! {"key_id":"bound-key","state":"completed","http_status":status},
            );
            a.db.collection::<Document>("approval_requests").insert_one(doc! {
                "_id":&lease.id,"user_id":"owner","status":"approved","execution_proposal":envelope
            }).await.unwrap();
            assert_eq!(a.sweep().await.unwrap(), 1, "{arm} {status}");
            assert_eq!(row(&a, &lease.id).await.state, RunState::Unknown);
            a.admit_or_select(&c, &input, selected(&lease.id))
                .await
                .unwrap();
            a.sweep().await.unwrap();
            assert!(a.unresolved_change(&c, &digest).await.unwrap());
            let other = prepare_change(&a).await;
            assert_eq!(
                a.mark_dispatching(&other, 1, 1).await,
                Err(Error::OutcomeUnknown)
            );
        }
    }
}

#[tokio::test]
async fn sweep_skips_unreadable_receipt_and_repairs_next_lease() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let (_, bad) = overdue_proposal(&a, None).await;
    let good = new_run(&a).await;
    a.db.collection::<Document>(RUNS).update_one(doc!{"_id":&bad.id},
        doc!{"$inc":{"journal.0.payload.revision":1},"$set":{"updated_at":DateTime::from_millis(0)}})
        .await.unwrap();
    set(&a, &good.id, doc! {"lease_expires_at":"$$NOW"}).await;
    assert_eq!(a.sweep().await.unwrap(), 1);
    assert!(row(&a, &bad.id).await.operation_digest.is_some());
    assert_eq!(row(&a, &good.id).await.state, RunState::Interrupted);
}

#[test]
fn second_approval_uses_remaining_header_and_its_own_timeout() {
    use super::super::approval_service::{
        CONNECTED_WAIT_BUDGET, WaitBudget, connected_budget_deadline,
    };
    let received_at = chrono::Utc::now();
    let after = |seconds| received_at + chrono::Duration::seconds(seconds);
    CONNECTED_WAIT_BUDGET.sync_scope(
        WaitBudget {
            received_at,
            seconds: 300,
        },
        || {
            let allowance = nyxid_programs::limits::DEFAULT.active_ms
                - nyxid_programs::limits::DEFAULT.wait_reserve_ms();
            let second = adapter::call_wait_budget(after(80), allowance);
            CONNECTED_WAIT_BUDGET.sync_scope(second, || {
                assert_eq!(connected_budget_deadline(60), Some(after(140)));
                assert_eq!(connected_budget_deadline(300), Some(after(165)));
            });
            let last = adapter::call_wait_budget(after(264), allowance);
            CONNECTED_WAIT_BUDGET.sync_scope(last, || {
                assert_eq!(connected_budget_deadline(80), Some(after(300)));
            });
        },
    );
}

pub(crate) async fn shared_quota_access(
    f: &crate::services::org_agent_tests::Fixture,
) -> std::sync::Arc<crate::services::org_agent_service::RequestAccess> {
    use crate::services::shared_agent_tests::{publish, shared_service_chat};
    let agent = publish(f, false).await;
    shared_service_chat(f, &agent)
        .await
        .0
        .org_agent_access
        .unwrap()
}

#[tokio::test]
async fn overdue_background_waits_keep_caller_and_owner_slots_until_delivery() {
    use nyxid_programs::{Failure, answer::Output};
    let (one, two) = servers().await;
    let a = Store::new(&one);
    let b = Store::new(&two);
    let keys = ["a", "b", "c"].map(|key| a.caller("owner", "tenant", "actor", "principal", key));
    let mut held = Vec::new();
    for who in &keys[..2] {
        let mut ids = Vec::new();
        for i in 0..10 {
            let mut change = request(Effect::Change);
            change.arguments = data(json!({"n":i}));
            let (input, lease) = overdue_for(&a, who, change, Some("completed")).await;
            ids.push(lease.id.clone());
            held.push((input, lease));
        }
        assert_eq!(b.sweep().await.unwrap(), 0);
        let extra = acquired(
            b.admit_or_select(who, &invocation(), Selector::New)
                .await
                .unwrap(),
        );
        b.record_prepared(&extra, 1, &request(Effect::Change))
            .await
            .unwrap();
        let err = b.mark_dispatching(&extra, 1, 1).await.unwrap_err();
        assert_eq!(err, Error::WaitingLimit);
        let out = b
            .waiting_details(who, Output::error(Failure::from(err).0))
            .await
            .unwrap();
        let body: Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(body["waiting_runs"], json!(ids));
        b.finish(&extra, RunState::Error, &json!({})).await.unwrap();
    }
    let other = acquired(
        b.admit_or_select(&keys[2], &invocation(), Selector::New)
            .await
            .unwrap(),
    );
    b.record_prepared(&other, 1, &request(Effect::Change))
        .await
        .unwrap();
    let err = b.mark_dispatching(&other, 1, 1).await.unwrap_err();
    assert_eq!(err, Error::OwnerWaitingLimit);
    let out = b
        .waiting_details(&keys[2], Output::error(Failure::from(err).0))
        .await
        .unwrap();
    let body: Value = serde_json::from_str(&out.text).unwrap();
    assert_eq!(body["error"], "waiting_limit");
    assert!(body.get("waiting_runs").is_none());

    for (n, who) in keys[..2].iter().enumerate() {
        let (input, lease) = &held[n * 10];
        let Selection::Waiting(wait) = a
            .admit_or_select(who, input, selected(&lease.id))
            .await
            .unwrap()
        else {
            panic!("lost receipt")
        };
        let live = b.resume(who, input, &wait).await.unwrap();
        b.settle_answered(&live, 1, &Ok(data(json!(7))))
            .await
            .unwrap();
        b.finish(&live, RunState::Done, &json!({"status":"done","value":7}))
            .await
            .unwrap();
        let out = b
            .waiting_details(who, Output::error("waiting_limit"))
            .await
            .unwrap();
        let body: Value = serde_json::from_str(&out.text).unwrap();
        assert_eq!(body["waiting_runs"].as_array().unwrap().len(), 9);
        if n == 0 {
            // A new caller can now use the owner's freed place.
            a.mark_dispatching(&other, 1, 1).await.unwrap();
        } else {
            let next = acquired(
                a.admit_or_select(who, &invocation(), Selector::New)
                    .await
                    .unwrap(),
            );
            a.record_prepared(&next, 1, &request(Effect::Change))
                .await
                .unwrap();
            a.mark_dispatching(&next, 1, 1).await.unwrap();
        }
    }
}

#[tokio::test]
async fn bounded_cleanup_of_settled_records() {
    for state in [None, Some("unknown"), Some("dispatched")] {
        let (one, _) = servers().await;
        let a = Store::new(&one);
        let c = caller(&a);
        let digest = a.change_digest(&c, &request(Effect::Change));
        let (_, lease) = overdue_proposal(&a, state).await;
        let proposals = a.db.collection::<Document>("approval_requests");
        if state == Some("dispatched") {
            proposals
                .update_one(
                    doc! {"_id":&lease.id},
                    doc! {"$set":{"execution_proposal.v2.key_id":"other"}},
                )
                .await
                .unwrap();
        }
        assert_eq!(a.sweep().await.unwrap(), 1);
        let settled = row(&a, &lease.id).await;
        assert_eq!(settled.state, RunState::Unknown);
        assert!(settled.journal[0].payload.is_none());
        proposals.delete_one(doc! {"_id":&lease.id}).await.unwrap();
        proposal_row(&a, &lease.id, "completed").await;
        assert_eq!(a.sweep().await.unwrap(), 0);
        assert_eq!(settled.updated_at, row(&a, &lease.id).await.updated_at);
        assert!(a.unresolved_change(&c, &digest).await.unwrap());
        let other = prepare_change(&a).await;
        assert_eq!(
            a.mark_dispatching(&other, 1, 1).await,
            Err(Error::OutcomeUnknown)
        );
    }
}

#[tokio::test]
async fn bounded_cleanup_of_settled_records_batches() {
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let (_, lease) = overdue_proposal(&a, Some("dispatched")).await;
    let mut run = row(&a, &lease.id).await;
    let link = a.receipt(&run, 0).await.unwrap().unwrap();
    a.unknown(&mut run).await.unwrap();
    run.final_answer = None;
    run.finished_at = Some(DateTime::now());
    run.updated_at = DateTime::from_millis(0);
    let mut records = Vec::new();
    for i in 0..150 {
        run.id = Uuid::new_v4().to_string();
        run.caller = format!("completed-{i}");
        run.operation_digest = Some(format!("digest-{i}"));
        run.journal[0].payload = Some(a.seal(&run, "journal", 1, 1, &link).await.unwrap());
        records.push(bson::to_document(&run).unwrap());
    }
    let runs = a.db.collection::<Document>(RUNS);
    runs.insert_many(records).await.unwrap();
    let expired = new_run(&a).await;
    set(&a, &expired.id, doc! {"lease_expires_at":"$$NOW"}).await;
    assert_eq!(a.sweep().await.unwrap(), 1);
    assert_eq!(row(&a, &expired.id).await.state, RunState::Interrupted);
    let count = |delay| runs.count_documents(doc! {"state":"unknown","reconcile_delay_ms":delay});
    assert_eq!(count(30_000).await.unwrap(), 100);
    assert_eq!(
        a.db.collection::<Document>(CALLERS)
            .count_documents(doc! {"_id":{"$regex":"^completed-"}})
            .await
            .unwrap(),
        0
    );
    runs.update_many(
        doc! {"state":"unknown","next_reconcile_at":{"$type":"date"}},
        vec![doc! {"$set":{"next_reconcile_at":"$$NOW"}}],
    )
    .await
    .unwrap();
    a.sweep().await.unwrap();
    assert_eq!(count(60_000).await.unwrap(), 50);
    assert_eq!(count(30_000).await.unwrap(), 100);
    runs.update_many(
        doc! {"state":"unknown"},
        vec![doc! {"$set":{"reconcile_delay_ms":3_000_000,"next_reconcile_at":"$$NOW"}}],
    )
    .await
    .unwrap();
    a.sweep().await.unwrap();
    assert_eq!(count(3_600_000).await.unwrap(), 100);
}

#[tokio::test]
async fn bounded_cleanup_of_settled_records_retries() {
    for state in [RunState::Running, RunState::Waiting, RunState::Interrupted] {
        let (one, _) = servers().await;
        let a = Store::new(&one);
        let runs = a.db.collection::<Document>(RUNS);
        let good = if state == RunState::Interrupted {
            let lease = new_run(&a).await;
            set(&a, &lease.id, doc! {"lease_expires_at":"$$NOW"}).await;
            assert_eq!(a.sweep().await.unwrap(), 1);
            lease
        } else {
            mark(&a).await
        };
        if state == RunState::Waiting {
            a.record_waiting(&good, 1, &decision(), deadline())
                .await
                .unwrap();
        }
        let mut sample = row(&a, &good.id).await;
        let earlier = DateTime::from_millis(1);
        sample.updated_at = earlier;
        match state {
            RunState::Running => sample.lease_expires_at = Some(earlier),
            RunState::Waiting => {
                sample.wait_expires_at = Some(earlier);
                sample.expires_at = earlier;
            }
            _ => sample.expires_at = earlier,
        }
        // Sealed values are bound to their original run ID.
        let mut records = Vec::new();
        for i in 0..=sweep::BATCH_SIZE {
            sample.id = Uuid::new_v4().to_string();
            if sample.operation_digest.is_some() {
                sample.operation_digest = Some(format!("claim-{i}"));
            }
            let mut record = bson::to_document(&sample).unwrap();
            if state == RunState::Waiting {
                record.insert("next_reconcile_at", deadline());
            }
            records.push(record);
        }
        runs.insert_many(records).await.unwrap();
        let later = match state {
            RunState::Running => doc! {"lease_expires_at":"$$NOW"},
            RunState::Waiting => {
                doc! {"expires_at":"$$NOW","wait_expires_at":"$$NOW","next_reconcile_at":deadline()}
            }
            _ => doc! {"expires_at":"$$NOW"},
        };
        set(&a, &good.id, later).await;
        assert_eq!(a.sweep().await.unwrap(), 0, "{state:?}");
        assert_eq!(a.sweep().await.unwrap(), 1, "{state:?}");
        let expected = if state == RunState::Running {
            RunState::Unknown
        } else {
            RunState::Expired
        };
        assert_eq!(row(&a, &good.id).await.state, expected);
        let saved = row(&a, &sample.id).await;
        assert_eq!(saved.state, state);
        assert_eq!(saved.operation_digest, sample.operation_digest);
        assert_eq!(saved.lease_expires_at, sample.lease_expires_at);
        assert_eq!(saved.expires_at, sample.expires_at);
        let now = a.sweep_time().await.unwrap();
        for range in sweep::Batch::Expiry.ranges(now) {
            assert_eq!(runs.count_documents(range).await.unwrap(), 0, "{state:?}");
        }
        // The same record becomes eligible again at the retry boundary.
        let retry = runs
            .find_one(doc! {"_id":&sample.id})
            .await
            .unwrap()
            .unwrap();
        let at = *retry.get_datetime("expiry_retry_at").unwrap();
        assert_eq!(*retry.get_datetime("next_reconcile_at").unwrap(), at);
        let mut matches = 0;
        for mut range in sweep::Batch::Expiry.ranges(at) {
            range.insert("_id", &sample.id);
            matches += runs.count_documents(range).await.unwrap();
        }
        assert_eq!(matches, 1);
    }
}

#[tokio::test]
async fn bounded_cleanup_of_settled_records_ranges() {
    use sweep::Batch;
    let (one, _) = servers().await;
    let a = Store::new(&one);
    let now = a.sweep_time().await.unwrap();
    let later = DateTime::from_millis(now.timestamp_millis() + DAY_MS);
    let mut rows = Vec::new();
    for _ in 0..512 {
        rows.extend([
            doc! {"state":"running","expires_at":later,"lease_expires_at":later},
            doc! {"state":"waiting","expires_at":later,"wait_expires_at":later},
            doc! {"state":"waiting","expires_at":later,"wait_expires_at":now,"next_reconcile_at":later},
            doc! {"state":"interrupted","expires_at":later},
            doc! {"state":"running","expires_at":later,"lease_expires_at":now,"next_reconcile_at":later,"expiry_retry_at":later},
            doc! {"state":"running","expires_at":now,"lease_expires_at":now,"next_reconcile_at":later,"expiry_retry_at":later},
            doc! {"state":"waiting","expires_at":now,"wait_expires_at":now,"next_reconcile_at":later,"expiry_retry_at":later},
            doc! {"state":"interrupted","expires_at":now,"next_reconcile_at":later,"expiry_retry_at":later},
            doc! {"state":"unknown","finished_at":now,"journal":[{"payload":{}}],"next_reconcile_at":later},
            doc! {"state":"done","answer_expires_at":later},
        ]);
    }
    a.db.collection::<Document>(RUNS)
        .insert_many(rows)
        .await
        .unwrap();
    let mut queries = Vec::new();
    for batch in [Batch::Expiry, Batch::Receipts] {
        for range in batch.ranges(now) {
            let mut query = doc! {"find":RUNS,"filter":range,
            "projection":sweep::projection(),"limit":sweep::BATCH_SIZE as i64};
            if matches!(batch, Batch::Receipts) {
                query.insert("hint", batch.order());
                query.insert("sort", batch.order());
            }
            queries.push(query);
        }
    }
    for range in [sweep::expired_answers(now), sweep::past_retention(now)] {
        queries.push(doc! {"find":RUNS,"filter":range});
    }
    for query in queries {
        let explain =
            a.db.run_command(doc! {"explain":&query,"verbosity":"executionStats"})
                .await
                .unwrap();
        let stats = explain.get_document("executionStats").unwrap();
        let count = |field| {
            stats
                .get_i64(field)
                .unwrap_or_else(|_| i64::from(stats.get_i32(field).unwrap()))
        };
        let (docs, keys) = (count("totalDocsExamined"), count("totalKeysExamined"));
        eprintln!("bounded clean-up of settled records {docs} documents, {keys} keys");
        assert_eq!(count("nReturned"), 0);
        assert!(docs == 0 && keys <= 4, "{query} {stats}");
        let plan = explain
            .get_document("queryPlanner")
            .unwrap()
            .get_document("winningPlan")
            .unwrap();
        let json = serde_json::to_string(plan).unwrap();
        assert!(
            json.contains("IXSCAN") && !json.contains("\"SORT\"") && !json.contains("COLLSCAN"),
            "{plan}"
        );
    }
}

#[tokio::test]
async fn bounded_cleanup_of_settled_records_two_servers() {
    let (one, two) = servers().await;
    let (a, b) = (Store::new(&one), Store::new(&two));
    let mut expected = Vec::new();
    let interrupted = new_run(&a).await;
    set(&a, &interrupted.id, doc! {"lease_expires_at":"$$NOW"}).await;
    for op in ["first", "scheduled"] {
        let mut change = request(Effect::Change);
        change.operation = op.into();
        let (_, lease) = overdue_for(&a, &caller(&a), change, Some("dispatched")).await;
        set(&a, &lease.id, doc! {"expires_at":"$$NOW"}).await;
        expected.push((lease.id, RunState::Error));
    }
    assert_eq!(a.sweep().await.unwrap(), 3);
    assert_eq!(row(&a, &interrupted.id).await.state, RunState::Interrupted);
    for (id, _) in &expected {
        assert_eq!(row(&a, id).await.state, RunState::Unknown);
        a.db.collection::<Document>("approval_requests")
            .update_one(
                doc! {"_id":id},
                doc! {"$set":{"execution_proposal.v2.state":"completed"}},
            )
            .await
            .unwrap();
    }
    a.db.collection::<Document>(RUNS)
        .update_one(
            doc! {"_id":&expected[0].0},
            doc! {"$unset":{"next_reconcile_at":""}},
        )
        .await
        .unwrap();
    set(&a, &expected[1].0, doc! {"next_reconcile_at":"$$NOW"}).await;
    set(&a, &interrupted.id, doc! {"expires_at":"$$NOW"}).await;
    expected.push((interrupted.id, RunState::Expired));

    // A run deadline wins over a later scheduled check or live lease.
    for fields in [
        doc! {"wait_expires_at":"$$NOW"},
        doc! {"wait_expires_at":"$$NOW","next_reconcile_at":"$$NOW"},
        doc! {"expires_at":"$$NOW","next_reconcile_at":deadline()},
        doc! {"wait_expires_at":"$$NOW","expires_at":"$$NOW"},
    ] {
        let lease = new_run(&a).await;
        a.record_prepared(&lease, 1, &request(Effect::Read))
            .await
            .unwrap();
        a.record_waiting(&lease, 1, &decision(), deadline())
            .await
            .unwrap();
        set(&a, &lease.id, fields).await;
        expected.push((lease.id, RunState::Expired));
    }
    let run = new_run(&a).await;
    set(&a, &run.id, doc! {"expires_at":"$$NOW"}).await;
    expected.push((run.id, RunState::Expired));
    let stale = new_run(&a).await;
    set(&a, &stale.id, doc! {"lease_expires_at":"$$NOW"}).await;
    expected.push((stale.id, RunState::Interrupted));

    let now = a.sweep_time().await.unwrap();
    let runs = a.db.collection::<Document>(RUNS);
    let mut ids = std::collections::HashSet::new();
    for batch in [sweep::Batch::Expiry, sweep::Batch::Receipts] {
        for range in batch.ranges(now) {
            let mut cursor = runs
                .find(range)
                .projection(sweep::projection())
                .await
                .unwrap();
            while cursor.advance().await.unwrap() {
                let candidate = cursor.deserialize_current().unwrap();
                assert_eq!(candidate.len(), 4);
                assert!(ids.insert(candidate.get_str("_id").unwrap().to_owned()));
            }
        }
    }
    assert_eq!(ids.len(), expected.len());
    let (left, right) = tokio::join!(a.sweep(), b.sweep());
    assert_eq!(left.unwrap() + right.unwrap(), expected.len());
    for (id, state) in expected {
        assert!(ids.contains(&id));
        let run = row(&b, &id).await;
        assert_eq!(run.state, state);
        assert!(run.operation_digest.is_none());
    }
    assert_eq!(a.sweep().await.unwrap(), 0);
}

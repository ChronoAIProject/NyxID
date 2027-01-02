//! A wait is a live claim between turns. Keep the ordinary MongoDB lease
//! and the confirmed remote fence. A dead process needs no special recovery.
use super::*;
use futures::future::BoxFuture;
use remote::{Renewal, Session};
use std::collections::{HashMap, VecDeque};
use tokio::time::{Instant, Interval};

pub(super) fn waiting(row: &Run) -> bool {
    row.phase == "settled"
        && row.reason.is_none()
        && (row.has_children
            || (row.owner_kind.is_person() && row.finish_attempt > 0 && !values::pending(row)))
}

type Key = (String, i64);

pub(super) struct Wait {
    key: Key,
    lease: Document,
    session: Option<Session>,
    sweep: u64,
    checked_draft: bool,
    ignored: Vec<String>,
    corrected: bool,
    heartbeat_only: bool,
    retry: bool,
}

impl Wait {
    pub fn new(row: &Run, session: Option<Session>) -> Self {
        let retry = session.is_some()
            && row
                .synthesis_wait
                .as_ref()
                .is_some_and(|w| w.epoch == row.epoch);
        Self {
            ignored: vec![],
            corrected: false,
            heartbeat_only: false,
            key: (row.id.clone(), row.epoch),
            lease: store::lease(row),
            session,
            sweep: 0,
            checked_draft: false,
            retry,
        }
    }

    fn due(&self) -> Instant {
        self.session
            .as_ref()
            .map_or_else(Instant::now, |s| s.next.min(s.cutoff))
    }

    #[cfg(test)]
    pub(super) async fn check(&mut self, state: &AppState, db: &Database) -> AppResult<Step> {
        self.inspect(state, db, 1).await
    }

    // A transient publication change or withdrawn correction can make
    // a queued parent ineligible again. Do not block newer offers.
    async fn unqueue(db: &Database, row: &Run) -> AppResult<Step> {
        if row.synthesis_wait.is_some() {
            let mut filter = store::local(row);
            filter.extend(doc! {"phase":"settled","round":row.round});
            jobs(db)
                .update_one(filter, doc! {"$unset":{"synthesis_wait":1}})
                .await?;
        }
        Ok(Step::Sleep)
    }

    async fn inspect(&mut self, state: &AppState, db: &Database, sweep: u64) -> AppResult<Step> {
        let Some(row) = jobs(db).find_one(self.lease.clone()).await? else {
            return Ok(Step::Done);
        };
        // A lost admission reply can leave the new turn already running.
        // Hand that case back to the ordinary interrupted-turn recovery.
        if row.phase != "settled" {
            defer(db, &row, Duration::ZERO).await?;
            return Ok(Step::Done);
        }
        if store::revoked(db, &row).await? {
            turn::lost(db, &row).await?;
            return Ok(Step::Done);
        }
        if self.session.is_none() {
            self.session = Session::resume(state, db, &row).await?;
        }
        let Some(session) = &mut self.session else {
            return Ok(Step::Done);
        };
        if Instant::now() >= session.cutoff {
            return Err(invalid());
        }
        if Instant::now() >= session.next {
            match tokio::time::timeout_at(session.cutoff, Session::beat(state, db, &row)).await {
                Ok(Ok(Renewal::Active(new))) => *session = *new,
                Ok(Ok(Renewal::Retry(delay))) => session.next = Instant::now() + delay,
                Ok(Ok(Renewal::Lost)) => {
                    turn::lost(db, &row).await?;
                    return Ok(Step::Done);
                }
                _ => return Err(invalid()),
            }
        }
        if Instant::now() >= session.cutoff {
            return Err(invalid());
        }
        // A timer for W9 alone never polls child, message or share state.
        // A concurrent wake requests a full visit after this one.
        if std::mem::take(&mut self.heartbeat_only)
            && row.stop_check.is_none()
            && row.reason.is_none()
            && expired(&row).is_none()
            && self.sweep == sweep
        {
            return Ok(Step::Sleep);
        }
        if row.has_children && (row.stop_check.is_some() || self.sweep != sweep) {
            self.sweep = sweep;
            if stopped(db, &row, session).await? {
                remote::stop(state, db, &row).await?;
                return Ok(Step::Done);
            }
        }
        let reason = if let Some(reason) = row.reason.as_deref().or_else(|| expired(&row)) {
            Some(reason)
        } else if let Some(share) = store::observed(db, &row).await? {
            if share.status != guild_share::Status::Active {
                return Self::unqueue(db, &row).await;
            }
            None
        } else if store::pending(db, &row).await?
            || store::owned(db, &row).await?.generation != row.generation
        {
            return Self::unqueue(db, &row).await;
        } else {
            Some("access_lost")
        };
        if reason.is_some() {
            remote::settle(state, db, &row, reason).await?;
            return Ok(Step::Done);
        }
        if row.response_started.is_some() {
            input::acknowledge(db, &row, session).await?;
        }
        if row.has_children {
            if row.round >= limits::SYNTHESIS_ROUNDS {
                // A restart arrived during the last round. The existing
                // interruption guard allows only a person to start again.
                remote::settle(state, db, &row, Some(recovery::LIMIT)).await?;
                return Ok(Step::Done);
            }
            // The settled reply cannot change between turns.
            if !self.checked_draft && recovery::lost_reply(db, &row).await? {
                remote::settle(state, db, &row, Some("turn_lost")).await?;
                return Ok(Step::Done);
            }
            self.checked_draft = true;
            if !self.corrected {
                self.corrected = input::correction(db, &row, session, &mut self.ignored)
                    .await?
                    .is_some();
            }
            match requester::actionable(db, &row, self.corrected).await {
                Ok(false) => return Self::unqueue(db, &row).await,
                Err(AppError::AssistantTurnRequired) => {
                    remote::settle(state, db, &row, Some("child_unavailable")).await?;
                    return Ok(Step::Done);
                }
                Err(e) => return Err(e),
                Ok(true) => {}
            }
            if !remote::start_allowed(db, &row, &session.directory).await? {
                return Self::unqueue(db, &row).await;
            }
            if !store::synthesis_turn(db, &row).await? {
                return Ok(Step::Sleep);
            }
        } else if !remote::children_closed(db, &row, session).await? {
            return Ok(Step::Sleep);
        }
        Ok(Step::Start(Box::new(row)))
    }
}

async fn stopped(db: &Database, row: &Run, session: &Session) -> AppResult<bool> {
    if session
        .directory
        .stopped(&session.held.workspace_id)
        .await
        .map_err(|_| invalid())?
    {
        return Ok(true);
    }
    if let Some(event) = &row.stop_check {
        let mut filter = store::local(row);
        filter.insert("stop_check", event);
        jobs(db)
            .update_one(filter, doc! {"$unset":{"stop_check":1}})
            .await?;
    }
    Ok(false)
}

pub(super) enum Step {
    Sleep,
    Start(Box<Run>),
    Done,
}

// Keep in-flight operations in the keeper across cancellation of next().
// Local renewal is independent of slow remote calls and of worker capacity.
pub(super) struct Keeper<'a> {
    state: &'a AppState,
    db: &'a Database,
    work: Option<crate::services::shutdown::Work>,
    leases: HashMap<Key, Document>,
    todo: VecDeque<Wait>,
    asleep: Vec<Wait>,
    ready: VecDeque<(Wait, Box<Run>)>,
    checks: FuturesUnordered<BoxFuture<'a, (Wait, Step, u64)>>,
    tick: Interval,
    next_beat: Option<Instant>,
    renewal: FuturesUnordered<BoxFuture<'a, ()>>,
    version: u64,
    sweep: u64,
}

impl<'a> Keeper<'a> {
    pub fn new(state: &'a AppState, db: &'a Database) -> Self {
        let mut tick = tokio::time::interval(Duration::from_secs(limits::LOCAL_RENEW_SECONDS));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        Self {
            state,
            db,
            work: None,
            leases: HashMap::new(),
            todo: VecDeque::new(),
            asleep: vec![],
            ready: VecDeque::new(),
            checks: FuturesUnordered::new(),
            tick,
            next_beat: None,
            renewal: FuturesUnordered::new(),
            version: 0,
            sweep: 1,
        }
    }

    pub fn has_ready(&self) -> bool {
        self.ready
            .front()
            .is_some_and(|(w, _)| w.due() > Instant::now())
    }

    fn schedule_beat(&mut self, wait: &Wait) {
        let due = wait.due();
        self.next_beat = Some(self.next_beat.map_or(due, |old| old.min(due)));
    }

    pub fn push(&mut self, wait: Wait) {
        self.work.get_or_insert_with(|| self.state.shutdown.work());
        self.leases.insert(wait.key.clone(), wait.lease.clone());
        if wait.retry {
            self.schedule_beat(&wait);
            self.asleep.push(wait)
        } else {
            self.todo.push_back(wait)
        }
    }

    pub fn sweep(&mut self) {
        self.sweep = self.sweep.wrapping_add(1);
        self.wake();
    }

    pub fn wake(&mut self) {
        self.next_beat = None;
        self.version = self.version.wrapping_add(1);
        for wait in &mut self.todo {
            wait.heartbeat_only = false;
        }
        self.todo.extend(self.asleep.drain(..));
        self.todo.extend(self.ready.drain(..).map(|(wait, _)| wait));
    }

    pub async fn next(&mut self, room: bool) -> (Run, Session) {
        let (state, db) = (self.state, self.db);
        loop {
            if self.leases.is_empty() {
                self.work = None;
            }
            let now = Instant::now();
            while let Some((mut wait, row)) = self.ready.pop_front() {
                if wait.due() <= now {
                    self.todo.push_back(wait);
                } else if room {
                    self.leases.remove(&wait.key);
                    return (*row, wait.session.take().expect("confirmed parent"));
                } else {
                    self.ready.push_front((wait, row));
                    break;
                }
            }
            while self.checks.len() < limits::MAX_WORKERS
                && let Some(mut wait) = self.todo.pop_front()
            {
                let version = self.version;
                let sweep = self.sweep;
                self.checks.push(Box::pin(async move {
                    let step = match Box::pin(wait.inspect(state, db, sweep)).await {
                        Ok(step) => step,
                        Err(_) => {
                            release(db, vec![wait.lease.clone()], 5000).await;
                            Step::Done
                        }
                    };
                    (wait, step, version)
                }));
            }
            let next = self.next_beat;
            tokio::select! {
                _=self.tick.tick(),if self.renewal.is_empty()&&!self.leases.is_empty()=>{
                    self.renewal.push(Box::pin(renew(db,self.leases.values().cloned().collect())));
                }
                Some(())=self.renewal.next(),if !self.renewal.is_empty()=>{}
                Some((wait,step,version))=self.checks.next(),if !self.checks.is_empty()=>match step{
                    Step::Sleep if self.version!=version=>self.todo.push_back(wait),
                    Step::Start(_) if !room && self.version!=version=>self.todo.push_back(wait),
                    Step::Sleep=>{self.schedule_beat(&wait);self.asleep.push(wait)},
                    Step::Start(row)=>{self.schedule_beat(&wait);self.ready.push_back((wait,row))},
                    Step::Done=>{self.leases.remove(&wait.key);}
                },
                ()=async{if let Some(at)=next{tokio::time::sleep_until(at).await}},if next.is_some()=>{
                    let now=Instant::now();
                    for mut wait in self.asleep.extract_if(..,|w|w.due()<=now){
                        wait.heartbeat_only=true;
                        self.todo.push_back(wait);
                    }
                    for _ in 0..self.ready.len(){
                        if let Some((wait,row))=self.ready.pop_front(){
                            if wait.due()<=now{self.todo.push_back(wait)}
                            else{self.ready.push_back((wait,row))}
                        }
                    }
                    self.next_beat=self.asleep.iter().chain(self.ready.iter().map(|r| &r.0)).map(Wait::due).min();
                }
                else=>std::future::pending::<()>().await,
            }
        }
    }

    pub async fn drain(&mut self) {
        self.checks.clear();
        self.renewal.clear();
        release(
            self.db,
            self.leases.drain().map(|(_, lease)| lease).collect(),
            0,
        )
        .await;
        self.work = None;
    }
}

async fn renew(db: &Database, leases: Vec<Document>) {
    let next = doc! {"$add":["$$NOW",limits::LOCAL_LEASE_MS]};
    for chunk in leases.chunks(100) {
        if jobs(db)
            .update_many(
                doc! {"phase":"settled","$or":chunk.to_vec()},
                vec![
                    doc! {"$set":{"lease_until":&next,"due_at":&next}},
                    schedule(),
                ],
            )
            .await
            .is_err()
        {
            tracing::warn!("Workspace parent lease renewal deferred");
        }
    }
}

async fn release(db: &Database, leases: Vec<Document>, delay: i64) {
    for chunk in leases.chunks(100) {
        if jobs(db)
            .update_many(
                doc! {"phase":"settled","$or":chunk.to_vec()},
                vec![
                    doc! {"$set":{"lease_until":null,"due_at":{"$add":["$$NOW",delay]}}},
                    schedule(),
                ],
            )
            .await
            .is_err()
        {
            tracing::warn!("Workspace parent handoff deferred");
        }
    }
}

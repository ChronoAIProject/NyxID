use super::journal::bounded;
use super::*;
use futures::TryStreamExt;
use mongodb::options::ReturnDocument;

const MAX_RUNNING: usize = 4;
const MAX_WAITING: usize = 10;

impl Store<'_> {
    pub(super) async fn slots(
        &self,
        caller: &Caller,
        tx: &mut ClientSession,
    ) -> Result<McpCodeCaller> {
        let mut slots = self
            .db
            .collection::<McpCodeCaller>(CALLERS)
            .find_one_and_update(
                doc! {"_id": &caller.key},
                vec![doc! {"$set":{
                    "owner_id":{"$literal":&caller.owner_id},
                    "sequence":{"$ifNull":["$sequence",0_i64]},
                    "revision":{"$add":[{"$ifNull":["$revision",0_i64]},1_i64]},
                    "running":{"$ifNull":["$running",[]]}, "waiting":{"$ifNull":["$waiting",[]]},
                    "updated_at":"$$NOW"
                }}],
            )
            .upsert(true)
            .return_document(ReturnDocument::After)
            .session(&mut *tx)
            .await?
            .ok_or(Error::StorageUnavailable)?;
        // Empty quota rows expire sooner than terminal runs.
        if slots.revision == 1
            && let Some(last) = self
                .db
                .collection::<Document>(RUNS)
                .find_one(doc! {"caller":&caller.key,"sequence":{"$exists":true}})
                .sort(doc! {"sequence":-1})
                .projection(doc! {"sequence":1})
                .session(&mut *tx)
                .await?
        {
            slots.sequence = last
                .get_i64("sequence")
                .map_err(|_| Error::StorageUnavailable)?;
        }
        if slots.running.len() >= MAX_RUNNING || slots.waiting.len() >= MAX_WAITING {
            let ids = slots
                .running
                .iter()
                .chain(&slots.waiting)
                .map(String::as_str)
                .collect::<Vec<_>>();
            let mut cursor = self
                .db
                .collection::<Document>(RUNS)
                .find(doc! {"_id":{"$in":ids},"caller":&caller.key,
                "expires_at":{"$gt":slots.updated_at},"$or":[
                    {"state":"running","lease_expires_at":{"$gt":slots.updated_at}},
                    {"state":"waiting","wait_expires_at":{"$gt":slots.updated_at}}
                ]})
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await?;
            let live: Vec<Document> = cursor.stream(tx).try_collect().await?;
            let occupied = |id: &String| {
                live.iter()
                    .any(|r| r.get_str("_id").ok() == Some(id.as_str()))
            };
            slots.running.retain(occupied);
            slots.waiting.retain(occupied);
        }
        Ok(slots)
    }

    pub(super) async fn assign(
        &self,
        slots: &mut McpCodeCaller,
        run: &McpCodeRun,
        tx: &mut ClientSession,
    ) -> Result<()> {
        slots.running.retain(|id| id != &run.id);
        slots.waiting.retain(|id| id != &run.id);
        match run.state {
            RunState::Running if slots.running.len() >= MAX_RUNNING => {
                return Err(Error::RunningLimit);
            }
            RunState::Running => slots.running.push(run.id.clone()),
            RunState::Waiting if slots.waiting.len() >= MAX_WAITING => {
                return Err(Error::WaitingLimit);
            }
            RunState::Waiting => slots.waiting.push(run.id.clone()),
            _ => {}
        }
        slots.purge_at = (slots.running.is_empty() && slots.waiting.is_empty())
            .then(|| DateTime::from_millis(slots.updated_at.timestamp_millis() + DAY_MS));
        let result = self
            .db
            .collection::<McpCodeCaller>(CALLERS)
            .replace_one(doc! {"_id":&slots.id,"revision":slots.revision}, &*slots)
            .session(tx)
            .await?;
        if result.matched_count != 1 {
            return Err(Error::Retry);
        }
        Ok(())
    }

    pub(super) async fn select(
        &self,
        caller: &Caller,
        fingerprint: &str,
        selector: Selector,
        now: DateTime,
        tx: &mut ClientSession,
    ) -> Result<Option<McpCodeRun>> {
        let mut filter = doc! {"caller":&caller.key,"owner_id":&caller.owner_id,"fingerprint":fingerprint,
        "expires_at":{"$gt":now}, "$or":[{"wait_expires_at":null},{"wait_expires_at":{"$gt":now}}]};
        let runs = self.db.collection::<McpCodeRun>(RUNS);
        match selector {
            Selector::New => return Ok(None),
            Selector::Id(id) => {
                filter.insert("_id", id.to_string());
                return runs
                    .find_one(filter)
                    .session(tx)
                    .await?
                    .map(Some)
                    .ok_or(Error::RunNotFound);
            }
            Selector::Latest => {}
        }
        for state in [
            doc! {"state":"waiting"},
            doc! {"state":{"$in":["running","interrupted"]}},
            doc! {"finished_at":{"$type":"date"}},
        ] {
            let mut query = filter.clone();
            query.extend(state);
            if let Some(run) = runs
                .find_one(query)
                .sort(doc! {"sequence":-1})
                .session(&mut *tx)
                .await?
            {
                return Ok(Some(run));
            }
        }
        Ok(None)
    }

    pub(super) fn fingerprint(&self, caller: &Caller, invocation: &Invocation) -> String {
        self.digest(
            b"mcp-code-request",
            json!([
                caller.key,
                invocation.authority,
                invocation.intent,
                invocation.program.source,
                invocation.input.as_str()
            ]),
        )
    }

    pub async fn admit_or_select(
        &self,
        caller: &Caller,
        invocation: &Invocation,
        selector: Selector,
    ) -> Result<Selection> {
        self.transact(
            caller,
            (caller, invocation, selector),
            |store, tx, &(caller, invocation, selector)| {
                Box::pin(async move {
                    let mut slots = store.slots(caller, tx).await?;
                    store
                        .choose(caller, invocation, selector, &mut slots, tx)
                        .await
                })
            },
        )
        .await
    }

    pub(super) async fn choose(
        &self,
        caller: &Caller,
        invocation: &Invocation,
        selector: Selector,
        slots: &mut McpCodeCaller,
        tx: &mut ClientSession,
    ) -> Result<Selection> {
        let fingerprint = self.fingerprint(caller, invocation);
        let now = slots.updated_at;
        if let Some(mut run) = self.select(caller, &fingerprint, selector, now, tx).await? {
            match run.state {
                RunState::Waiting => {
                    return self.wait(&run).await.map(Selection::Waiting);
                }
                RunState::Running if run.lease_expires_at.is_some_and(|end| end > now) => {
                    return Err(Error::RunBusy);
                }
                RunState::Running | RunState::Interrupted => {
                    if run.operation_digest.is_some() {
                        self.unknown(&mut run).await?;
                        self.assign(slots, &run, tx).await?;
                        let expired = doc! {
                            "_id": &run.id, "generation": run.generation, "state": "running",
                            "$expr": {"$lte":["$lease_expires_at","$$NOW"]}
                        };
                        self.write(expired, &run, tx).await?;
                        return unknown_selection(&run);
                    }
                    return self
                        .claim(caller, slots, &mut run, tx)
                        .await
                        .map(Selection::Acquired);
                }
                _ if repeatable(&run, now) => {
                    let mut answer: BTreeMap<String, Box<RawValue>> = self
                        .open(&run, "final_answer", 0, run.final_answer.as_ref())
                        .await?;
                    answer.insert(
                        "repeated".to_owned(),
                        to_raw_value(&true).map_err(|_| Error::StorageUnavailable)?,
                    );
                    return Ok(Selection::Repeated(answer));
                }
                RunState::Unknown => return unknown_selection(&run),
                _ if matches!(selector, Selector::Id(_)) => {
                    return Err(Error::RunClosed);
                }
                _ => {}
            }
        }
        if slots.running.len() >= MAX_RUNNING {
            return Err(Error::RunningLimit);
        }
        slots.sequence += 1;
        let mut run = McpCodeRun {
            id: Uuid::new_v4().to_string(),
            owner_id: caller.owner_id.clone(),
            caller: caller.key.clone(),
            fingerprint,
            sequence: slots.sequence,
            state: RunState::Running,
            lease_token: None,
            lease_expires_at: None,
            generation: 0,
            created_at: now,
            updated_at: now,
            expires_at: DateTime::from_millis(now.timestamp_millis() + DAY_MS),
            wait_expires_at: None,
            finished_at: None,
            answer_expires_at: None,
            purge_at: None,
            calls: 0,
            changes: 0,
            steps: 0,
            engine: String::new(),
            fuel: 0,
            program: None,
            input: None,
            checkpoint: None,
            journal: vec![],
            history: vec![],
            replays: vec![],
            final_answer: None,
            operation_digest: None,
        };
        let original = (
            &invocation.program,
            &invocation.authority,
            &invocation.intent,
        );
        run.program = Some(self.seal(&run, "program", 0, 1, &original).await?);
        run.input = Some(self.seal(&run, "input", 0, 1, &invocation.input).await?);
        self.claim(caller, slots, &mut run, tx)
            .await
            .map(Selection::Acquired)
    }

    pub(super) async fn claim(
        &self,
        caller: &Caller,
        slots: &mut McpCodeCaller,
        run: &mut McpCodeRun,
        tx: &mut ClientSession,
    ) -> Result<Lease> {
        let token = Uuid::new_v4().to_string();
        let mut filter = doc! {"_id":&run.id,"generation":run.generation,
        "$expr":{"$gt":["$expires_at","$$NOW"]}};
        if run.state == RunState::Running {
            filter.insert("state", "running");
            filter.insert("lease_expires_at", doc! {"$lte":slots.updated_at});
        } else if run.state == RunState::Waiting {
            filter.insert("state", "waiting");
            filter.insert("$expr", doc! {"$and":[{"$gt":["$expires_at","$$NOW"]},{"$gt":["$wait_expires_at","$$NOW"]}]});
        }
        run.generation += 1;
        run.lease_token = Some(token.clone());
        run.lease_expires_at = Some(DateTime::from_millis(
            slots.updated_at.timestamp_millis() + LEASE_MS,
        ));
        run.wait_expires_at = None;
        run.state = RunState::Running;
        self.assign(slots, run, tx).await?;
        if run.generation == 1 {
            bounded(run)?;
            self.db
                .collection::<McpCodeRun>(RUNS)
                .insert_one(&*run)
                .session(tx)
                .await?;
        } else {
            self.write(filter, run, tx).await?;
        }
        Ok(Lease {
            id: run.id.clone(),
            caller: caller.clone(),
            fingerprint: run.fingerprint.clone(),
            token,
            generation: run.generation,
        })
    }

    pub async fn refresh(&self, lease: &Lease) -> Result<()> {
        self.transact(&lease.caller, lease, |store, tx, &lease| {
            Box::pin(async move {
                let update = doc! {"$set":{
                    "lease_expires_at":{"$add":["$$NOW",LEASE_MS]},
                    "updated_at":"$$NOW"
                }};
                let result = store
                    .db
                    .collection::<McpCodeRun>(RUNS)
                    .update_one(lease.filter(), vec![update])
                    .session(tx)
                    .await?;
                if result.matched_count == 1 {
                    Ok(())
                } else {
                    Err(Error::LeaseLost)
                }
            })
        })
        .await
    }

    pub async fn keep_alive(&self, lease: &Lease) -> Result<()> {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            self.refresh(lease).await?;
        }
    }
}

fn unknown_selection(run: &McpCodeRun) -> Result<Selection> {
    let i = run
        .journal
        .iter()
        .position(|p| p.state == PositionState::Unknown)
        .ok_or(Error::StorageUnavailable)?;
    Ok(Selection::Unknown {
        id: run.id.clone(),
        position: i as i32 + 1,
        calls: run.calls,
        changes: run.changes,
        fuel: run.fuel,
    })
}

fn repeatable(run: &McpCodeRun, now: DateTime) -> bool {
    run.changes > 0
        && run.finished_at.is_some_and(|end| {
            (0..REPEAT_MS).contains(&(now.timestamp_millis() - end.timestamp_millis()))
        })
        && run.answer_expires_at.is_some_and(|end| now < end)
}

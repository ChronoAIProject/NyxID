use super::journal::bounded;
use super::*;
use futures::TryStreamExt;
use mongodb::options::ReturnDocument;
use nyxid_programs::limits::DEFAULT;

const MAX_RUNNING: usize = DEFAULT.running;
pub(super) const MAX_WAITING: usize = DEFAULT.waiting;

impl Store<'_> {
    pub(super) async fn slots(
        &self,
        caller: &Caller,
        tx: &mut ClientSession,
    ) -> Result<McpProgramCaller> {
        self.load_slots(&caller.key, &caller.owner_id, false, tx)
            .await
    }

    async fn load_slots(
        &self,
        id: &str,
        owner: &str,
        aggregate: bool,
        tx: &mut ClientSession,
    ) -> Result<McpProgramCaller> {
        let mut slots = self
            .db
            .collection::<McpProgramCaller>(CALLERS)
            .find_one_and_update(
                doc! {"_id": id},
                vec![doc! {"$set":{
                    "owner_id":{"$literal":owner},
                    "sequence":{"$ifNull":["$sequence",0_i64]},
                    "revision":{"$add":[{"$ifNull":["$revision",0_i64]},1_i64]},
                    "running":{"$ifNull":["$running",[]]}, "waiting":{"$ifNull":["$waiting",[]]},
                    // Selection can commit without assigning a run.
                    "purge_at":{"$cond":[{"$eq":[{"$type":"$revision"},"missing"]},
                        {"$add":["$$NOW",DAY_MS]},"$purge_at"]},
                    "updated_at":"$$NOW"
                }}],
            )
            .upsert(true)
            .return_document(ReturnDocument::After)
            .session(&mut *tx)
            .await?
            .ok_or(Error::StorageUnavailable)?;
        // Empty quota rows expire sooner than terminal runs.
        if !aggregate && let Some(tenant) = &self.quota_owner {
            if slots
                .quota_owner_id
                .as_ref()
                .is_some_and(|saved| saved != tenant)
            {
                return Err(Error::AccessChanged);
            }
            slots.quota_owner_id = Some(tenant.clone());
        }
        if !aggregate
            && slots.revision == 1
            && let Some(last) = self
                .db
                .collection::<Document>(RUNS)
                .find_one(doc! {"caller":id,"sequence":{"$exists":true}})
                .sort(doc! {"sequence":-1})
                .projection(doc! {"sequence":1})
                .session(&mut *tx)
                .await?
        {
            slots.sequence = last
                .get_i64("sequence")
                .map_err(|_| Error::StorageUnavailable)?;
        }
        let (running, waiting) = if aggregate {
            (DEFAULT.owner_running, DEFAULT.owner_waiting)
        } else {
            (MAX_RUNNING, MAX_WAITING)
        };
        if slots.running.len() >= running || slots.waiting.len() >= waiting {
            let ids = slots
                .running
                .iter()
                .chain(&slots.waiting)
                .map(String::as_str)
                .collect::<Vec<_>>();
            let mut cursor = self
                .db
                .collection::<Document>(RUNS)
                .find(
                    doc! {"_id":{"$in":ids}, "expires_at":{"$gt":slots.updated_at},
                    "$or":[{"state":"waiting"},
                        {"state":"running","lease_expires_at":{"$gt":slots.updated_at}}]},
                )
                .projection(doc! {"_id":1,"state":1})
                .session(&mut *tx)
                .await?;
            let live: Vec<Document> = cursor.stream(tx).try_collect().await?;
            let occupied = |id: &String, state: &str| {
                live.iter().any(|row| {
                    row.get_str("_id").ok() == Some(id.as_str())
                        && row.get_str("state").ok() == Some(state)
                })
            };
            // A question can expire long before the background operation
            // settles. Only a closed run gives up its waiting place.
            slots.running.retain(|id| occupied(id, "running"));
            slots
                .waiting
                .retain(|id| occupied(id, "waiting") || slots.running.contains(id));
        }
        Ok(slots)
    }

    /// Only expose live waits for this exact caller on a caller-limit
    /// response. An active reservation cannot yet be polled. Project IDs
    /// after authority refresh so a repeat never carries stale guidance.
    pub async fn waiting_details(
        &self,
        caller: &Caller,
        mut out: nyxid_programs::answer::Output,
    ) -> Result<nyxid_programs::answer::Output> {
        if !out.error {
            return Ok(out);
        }
        let mut body: Value =
            serde_json::from_str(&out.text).map_err(|_| Error::StorageUnavailable)?;
        if body["error"] != "waiting_limit" || !body["waiting_runs"].is_array() {
            return Ok(out);
        }
        let mut rows = self
            .db
            .collection::<Document>(RUNS)
            .find(
                doc! {"caller":&caller.key,"owner_id":&caller.owner_id,"state":"waiting",
                "$expr":{"$gt":["$expires_at","$$NOW"]}},
            )
            .sort(doc! {"sequence":1})
            .projection(doc! {"_id":1, "journal.access_digest":1})
            .limit(MAX_WAITING as i64)
            .await?;
        let mut ids = Vec::new();
        while let Some(row) = rows.try_next().await? {
            if let Some(allowed) = &self.visible
                && !row.get_array("journal").is_ok_and(|entries| {
                    entries.iter().all(|entry| {
                        entry
                            .as_document()
                            .and_then(|p| p.get_str("access_digest").ok())
                            .is_some_and(|d| allowed.contains(d))
                    })
                })
            {
                continue;
            }
            let id = row.get_str("_id").map_err(|_| Error::StorageUnavailable)?;
            ids.push(
                Uuid::parse_str(id)
                    .map_err(|_| Error::StorageUnavailable)?
                    .to_string(),
            );
        }
        body["waiting_runs"] = json!(ids);
        out.text = body.to_string();
        Ok(out)
    }

    pub(super) async fn assign(
        &self,
        slots: &mut McpProgramCaller,
        run: &McpProgramRun,
        tx: &mut ClientSession,
    ) -> Result<()> {
        self.assign_reserved(slots, run, tx, false).await
    }

    pub(super) async fn assign_reserved(
        &self,
        slots: &mut McpProgramCaller,
        run: &McpProgramRun,
        tx: &mut ClientSession,
        reserve: bool,
    ) -> Result<()> {
        self.update_slots(slots, run, tx, reserve, false).await?;
        let owner = slots.quota_owner_id.as_ref().unwrap_or(&slots.owner_id);
        let key = self.digest(b"mcp-program-owner", json!(owner));
        let mut group = self.load_slots(&key, owner, true, tx).await?;
        self.update_slots(&mut group, run, tx, reserve, true).await
    }

    async fn update_slots(
        &self,
        slots: &mut McpProgramCaller,
        run: &McpProgramRun,
        tx: &mut ClientSession,
        reserve: bool,
        aggregate: bool,
    ) -> Result<()> {
        let (running, waiting) = if aggregate {
            (DEFAULT.owner_running, DEFAULT.owner_waiting)
        } else {
            (MAX_RUNNING, MAX_WAITING)
        };
        slots.running.retain(|id| id != &run.id);
        slots.waiting.retain(|id| id != &run.id);
        if run.state == RunState::Running {
            if slots.running.len() >= running {
                return Err(if aggregate {
                    Error::OwnerRunningLimit
                } else {
                    Error::RunningLimit
                });
            }
            slots.running.push(run.id.clone());
        }
        if run.state == RunState::Waiting || (reserve && run.state == RunState::Running) {
            if slots.waiting.len() >= waiting {
                return Err(if aggregate {
                    Error::OwnerWaitingLimit
                } else {
                    Error::WaitingLimit
                });
            }
            slots.waiting.push(run.id.clone());
        }
        // Even if erasure removes one member's run, an owner row cannot
        // outlive its last possible occupant indefinitely.
        slots.purge_at = (aggregate || (slots.running.is_empty() && slots.waiting.is_empty()))
            .then(|| DateTime::from_millis(slots.updated_at.timestamp_millis() + DAY_MS));
        let result = self
            .db
            .collection::<McpProgramCaller>(CALLERS)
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
    ) -> Result<Option<McpProgramRun>> {
        // Expired live rows still require settlement. A retained answer has
        // its own delivery window, even after the original run deadline.
        let mut filter = doc! {"caller":&caller.key,"owner_id":&caller.owner_id,
        "fingerprint":fingerprint, "$or":[
            {"state":{"$in":["running","waiting","interrupted"]}},
            {"expires_at":{"$gt":now}},
            {"$or":[{"changes":{"$gt":0}},{"final_answer":{"$type":"object"}}],
             "finished_at":{"$type":"date"},
             "$expr":{"$gt":[{"$add":["$finished_at",REPEAT_MS]},now]}}
        ]};
        let runs = self.db.collection::<McpProgramRun>(RUNS);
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
            b"mcp-program-request",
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
                    // Selection can close an expired wait. Commit that transition
                    // even when an explicit identifier has no repeatable answer.
                    match store
                        .choose(caller, invocation, selector, &mut slots, tx)
                        .await
                    {
                        Ok(selection) => Ok(Ok(selection)),
                        Err(e @ (Error::RunClosed | Error::RunNotFound)) => Ok(Err(e)),
                        Err(e) => Err(e),
                    }
                })
            },
        )
        .await?
    }

    pub(super) async fn choose(
        &self,
        caller: &Caller,
        invocation: &Invocation,
        selector: Selector,
        slots: &mut McpProgramCaller,
        tx: &mut ClientSession,
    ) -> Result<Selection> {
        let fingerprint = self.fingerprint(caller, invocation);
        let now = slots.updated_at;
        while let Some(mut run) = self.select(caller, &fingerprint, selector, now, tx).await? {
            if matches!(
                run.state,
                RunState::Done | RunState::Expired | RunState::Error
            ) && !repeatable(&run, now)
            {
                if matches!(selector, Selector::Id(_)) {
                    return Err(Error::RunClosed);
                }
                break;
            }
            self.check_access(&run)?;
            if run.state == RunState::Unknown && self.reconcile(&run, tx, false).await? {
                run.state = RunState::Error;
            }
            if run.state == RunState::Waiting && run.expires_at > now {
                let wait = self.wait(&run).await?;
                if wait.decision.background || wait.expires_at > now {
                    return Ok(Selection::Waiting(wait));
                }
            }
            if matches!(
                run.state,
                RunState::Waiting | RunState::Running | RunState::Interrupted
            ) && (run.expires_at <= now || run.wait_expires_at.is_some_and(|end| end <= now))
            {
                let filter = doc! {"_id":&run.id, "caller":&caller.key, "generation":run.generation,
                "state":bson::to_bson(&run.state).map_err(|_|Error::InvalidTransition)?};
                match self.expired_receipt(&run, tx).await? {
                    Some(v @ (Verdict::Denied | Verdict::Expired)) => {
                        self.unsent_receipt(&mut run, v).await?
                    }
                    Some(Verdict::Completed) => {
                        if run.operation_digest.take().is_some() {
                            run.changes += 1;
                        }
                        self.expire(&mut run).await?;
                    }
                    Some(Verdict::Unknown) if run.operation_digest.is_some() => {
                        self.final_unknown(&mut run).await?
                    }
                    _ => self.expire(&mut run).await?,
                }
                self.assign(slots, &run, tx).await?;
                self.write(filter, &run, tx).await?;
                // The database supplies finished_at and answer_expires_at in write().
                if run.changes > 0 {
                    return self.repeat(&run).await;
                }
                if matches!(selector, Selector::Latest) {
                    // An expired read must not hide another matching wait.
                    continue;
                }
                if run.expires_at <= now {
                    return Err(Error::RunNotFound);
                }
            }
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
                        .claim(caller, slots, &mut run, false, tx)
                        .await
                        .map(Selection::Acquired);
                }
                _ if repeatable(&run, now) => return self.repeat(&run).await,
                RunState::Unknown => return unknown_selection(&run),
                _ if matches!(selector, Selector::Id(_)) => {
                    return Err(Error::RunClosed);
                }
                _ => break,
            }
        }
        if slots.running.len() >= MAX_RUNNING {
            return Err(Error::RunningLimit);
        }
        slots.sequence += 1;
        let mut run = McpProgramRun {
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
        // Audit metadata is sealed with the source, outside the selection fingerprint.
        let mut authority = invocation.authority.clone();
        if !self.access.is_null() {
            authority["_access"] = self.access.clone();
        }
        if let Some(actor) = &self.actor {
            authority["_audit"] = json!({"ip":actor.ip_address, "client":actor.user_agent, "name":actor.api_key_name});
        }
        let original = (&invocation.program, &authority, &invocation.intent);
        run.program = Some(self.seal(&run, "program", 0, 1, &original).await?);
        run.input = Some(self.seal(&run, "input", 0, 1, &invocation.input).await?);
        self.claim(caller, slots, &mut run, false, tx)
            .await
            .map(Selection::Acquired)
    }

    async fn repeat(&self, run: &McpProgramRun) -> Result<Selection> {
        let mut answer: BTreeMap<String, Data> = self
            .open(run, "final_answer", 0, run.final_answer.as_ref())
            .await?;
        answer.insert(
            "repeated".to_owned(),
            Data::parse(b"true").map_err(|_| Error::StorageUnavailable)?,
        );
        Ok(Selection::Repeated(answer))
    }

    pub(super) async fn claim(
        &self,
        caller: &Caller,
        slots: &mut McpProgramCaller,
        run: &mut McpProgramRun,
        receipt: bool,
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
            if !receipt {
                filter.insert("$expr", doc! {"$and":[{"$gt":["$expires_at","$$NOW"]},{"$gt":["$wait_expires_at","$$NOW"]}]});
            }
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
                .collection::<McpProgramRun>(RUNS)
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
                    .collection::<McpProgramRun>(RUNS)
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

fn unknown_selection(run: &McpProgramRun) -> Result<Selection> {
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

fn repeatable(run: &McpProgramRun, now: DateTime) -> bool {
    (run.changes > 0 || run.final_answer.is_some())
        && run.finished_at.is_some_and(|end| {
            (0..REPEAT_MS).contains(&(now.timestamp_millis() - end.timestamp_millis()))
        })
}

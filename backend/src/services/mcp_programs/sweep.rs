use super::*;
use crate::services::job_health::mongo::DbJob;
use futures::TryStreamExt;
use mongodb::options::Hint;

pub(super) const BATCH_SIZE: usize = 100;

#[derive(Deserialize)]
struct Candidate {
    #[serde(rename = "_id")]
    id: String,
    owner_id: String,
    caller: String,
    updated_at: DateTime,
}

pub(super) fn projection() -> Document {
    doc! {"_id":1,"owner_id":1,"caller":1,"updated_at":1}
}

pub fn spawn_sweep(state: crate::AppState) {
    state
        .shutdown
        .clone()
        .spawn_recurring(DbJob::McpSessions, async move {
            let mut tick = tokio::time::interval(Duration::from_secs(30));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            while let Some(_work) = state.shutdown.tick(&mut tick).await {
                if Store::new(&state).sweep().await.is_err() {
                    tracing::warn!("MCP program run cleanup will retry");
                }
            }
        });
}

#[derive(Clone, Copy)]
pub(super) enum Batch {
    Expiry,
    Receipts,
}

impl Batch {
    fn scope(self) -> Document {
        match self {
            Self::Expiry => doc! {"state":{"$in":["running","waiting","interrupted"]}},
            Self::Receipts => doc! {"state":"unknown","journal.payload":{"$type":"object"}},
        }
    }

    // Bounded clean-up of settled records. Each state gets its own query.
    // MongoDB can use a different deadline index for each arm of an OR,
    // and returns a run once even if both its deadlines have passed.
    pub(super) fn ranges(self, now: DateTime) -> Vec<Document> {
        let due = doc! {"$lte":now};
        match self {
            Self::Expiry => [
                ("running", Some("lease_expires_at")),
                ("waiting", Some("wait_expires_at")),
                ("interrupted", None),
            ]
            .into_iter()
            .map(|(state, deadline)| {
                // A regular approval check can never postpone the run deadline.
                // Only an unreadable record has a retry time for expiry itself.
                let mut arms = vec![
                    doc! {"state":state,"expiry_retry_at":null,"expires_at":&due},
                    doc! {"state":state,"expiry_retry_at":&due,"expires_at":&due},
                ];
                if let Some(field) = deadline {
                    arms.push(doc! {"state":state,"next_reconcile_at":null,field:&due});
                    arms.push(doc! {"state":state,"next_reconcile_at":&due,field:&due});
                }
                doc! {"$or":arms}
            })
            .collect(),
            Self::Receipts => {
                // Null also matches a missing schedule. The date range only
                // matches dates, so older receipts go first and occur once.
                let mut first = self.scope();
                first.insert("next_reconcile_at", bson::Bson::Null);
                let mut scheduled = self.scope();
                scheduled.insert("next_reconcile_at", due);
                vec![first, scheduled]
            }
        }
    }

    fn current(self) -> Document {
        let mut filter = self.scope();
        // The candidate list is advisory. Recheck the deadline on the
        // current row with the transaction's database clock.
        let due = doc! {"$lte":[{"$ifNull":["$next_reconcile_at", "$$NOW"]}, "$$NOW"]};
        match self {
            Self::Expiry => filter.insert("$expr", doc! {"$or":[
                {"$and":[{"$lte":["$expires_at","$$NOW"]},
                    {"$lte":[{"$ifNull":["$expiry_retry_at","$$NOW"]},"$$NOW"]}]},
                {"$and":[{"$eq":["$state","running"]},{"$lte":["$lease_expires_at","$$NOW"]},&due]},
                {"$and":[{"$eq":["$state","waiting"]},{"$lte":["$wait_expires_at","$$NOW"]},due]}
            ]}),
            Self::Receipts => filter.insert("$expr", due),
        };
        filter
    }

    pub(super) fn order(self) -> Document {
        match self {
            Self::Expiry => doc! {"updated_at":1,"_id":1},
            Self::Receipts => doc! {"next_reconcile_at":1,"_id":1},
        }
    }

    pub(super) fn index(self) -> IndexModel {
        IndexModel::builder()
            .keys(self.order())
            .options(
                IndexOptions::builder()
                    .partial_filter_expression(self.scope())
                    .build(),
            )
            .build()
    }
}

pub(super) fn expired_answers(now: DateTime) -> Document {
    doc! {"answer_expires_at":{"$lte":now}}
}

pub(super) fn past_retention(now: DateTime) -> Document {
    let cutoff = DateTime::from_millis(now.timestamp_millis() - RETENTION_MS);
    doc! {"state":"unknown","finished_at":{"$lte":cutoff}}
}

pub(super) fn schedule() -> Vec<Document> {
    vec![
        doc! {"$set":{"updated_at":"$$NOW","reconcile_delay_ms":{"$min":[3_600_000,
        {"$multiply":[2,{"$ifNull":["$reconcile_delay_ms",15_000]}]}]}}},
        doc! {"$set":{"next_reconcile_at":{"$add":["$$NOW","$reconcile_delay_ms"]}}},
    ]
}

impl Store<'_> {
    pub(super) async fn unsent_receipt(
        &self,
        run: &mut McpProgramRun,
        verdict: Verdict,
    ) -> Result<()> {
        run.operation_digest = None;
        let code = if verdict == Verdict::Denied {
            "denied"
        } else {
            "expired"
        };
        let position = self.wait(run).await?.position;
        self.terminal(run, RunState::Error, &json!({"status":"error","run":run.id,"error":code,
            "calls":run.calls,"changes":run.changes,"call":position,"fuel":run.fuel,"repeated":false})).await
    }

    pub(super) async fn expire(&self, run: &mut McpProgramRun) -> Result<()> {
        if run.operation_digest.is_some() {
            return self.unknown(run).await;
        }
        let mut answer = json!({"status":"error","run":run.id,"error":"expired",
            "calls":run.calls,"changes":run.changes,"fuel":run.fuel,"repeated":false});
        if let Some(i) = run
            .journal
            .iter()
            .position(|p| p.state == PositionState::Waiting)
        {
            answer["call"] = json!(i + 1);
        }
        self.terminal(run, RunState::Expired, &answer).await
    }

    async fn defer_wait(
        &self,
        mut filter: Document,
        tx: &mut ClientSession,
        completed: bool,
    ) -> Result<bool> {
        // Completion remains available until the run deadline. Pending
        // decisions can change earlier. Never extend either deadline.
        filter.insert("$expr", doc! {"$gt":["$expires_at","$$NOW"]});
        let update = if completed {
            vec![doc! {"$set":{"updated_at":"$$NOW","next_reconcile_at":"$expires_at"}}]
        } else {
            schedule()
        };
        Ok(self
            .db
            .collection::<Document>(RUNS)
            .update_one(filter, update)
            .session(tx)
            .await?
            .matched_count
            == 1)
    }

    pub(super) async fn sweep_time(&self) -> Result<DateTime> {
        self.db
            .run_command(doc! {"hello":1})
            .await?
            .get_datetime("localTime")
            .copied()
            .map_err(|_| Error::StorageUnavailable)
    }

    pub(super) async fn sweep(&self) -> Result<usize> {
        let now = self.sweep_time().await?;
        let runs = self.db.collection::<Document>(RUNS);
        runs.update_many(
            expired_answers(now),
            doc! {"$unset":{"final_answer":"","answer_expires_at":""}},
        )
        .await?;
        runs.update_many(
            past_retention(now),
            vec![doc! {"$project":{"owner_id":1,"caller":1,"operation_digest":1,"state":1}}],
        )
        .await?;
        let expired = self.sweep_batch(Batch::Expiry, now).await?;
        Ok(expired + self.sweep_batch(Batch::Receipts, now).await?)
    }

    async fn sweep_batch(&self, batch: Batch, now: DateTime) -> Result<usize> {
        let runs = self.db.collection::<Candidate>(RUNS);
        let mut candidates = Vec::new();
        for range in batch.ranges(now) {
            let query = runs.find(range).projection(projection());
            let query = match batch {
                Batch::Expiry => query.limit(BATCH_SIZE as i64),
                Batch::Receipts if candidates.len() == BATCH_SIZE => break,
                Batch::Receipts => query
                    .sort(batch.order())
                    .hint(Hint::Keys(batch.order()))
                    .limit((BATCH_SIZE - candidates.len()) as i64),
            };
            candidates.extend(query.await?.try_collect::<Vec<_>>().await?);
        }
        if matches!(batch, Batch::Expiry) {
            // Share the settlement budget across states, retaining the
            // oldest updates first. A concurrent state change can overlap.
            candidates.sort_by(|a, b| (a.updated_at, &a.id).cmp(&(b.updated_at, &b.id)));
            let mut seen = std::collections::HashSet::new();
            candidates.retain(|row| seen.insert(row.id.clone()));
            candidates.truncate(BATCH_SIZE);
        }
        let mut repaired = 0;
        for row in candidates {
            let caller = Caller {
                owner_id: row.owner_id,
                key: row.caller,
            };
            let id = row.id.as_str();
            let result = self
                .transact(&caller, (&caller, id), |store, tx, &(caller, id)| {
                    Box::pin(async move {
                        let mut filter = batch.current();
                        filter.insert("_id", id);
                        filter.insert("caller", &caller.key);
                        let Some(mut run) = store
                            .db
                            .collection::<McpProgramRun>(RUNS)
                            .find_one(filter.clone())
                            .session(&mut *tx)
                            .await?
                        else {
                            return Ok(false);
                        };
                        filter.insert("generation", run.generation);
                        if run.state == RunState::Unknown {
                            return store.reconcile(&run, tx, true).await;
                        }
                        let receipt = store.expired_receipt(&run, tx).await?;
                        if let Some(v @ (Verdict::Pending | Verdict::Completed)) = receipt
                            && store
                                .defer_wait(filter.clone(), tx, v == Verdict::Completed)
                                .await?
                        {
                            return Ok(false);
                        }
                        let mut slots = if run.state == RunState::Interrupted {
                            None
                        } else {
                            Some(store.slots(caller, tx).await?)
                        };
                        match receipt {
                            Some(v @ (Verdict::Denied | Verdict::Expired)) => {
                                store.unsent_receipt(&mut run, v).await?
                            }
                            Some(Verdict::Completed) => {
                                if run.operation_digest.take().is_some() {
                                    run.changes += 1;
                                }
                                store.expire(&mut run).await?;
                            }
                            Some(Verdict::Unknown) if run.operation_digest.is_some() => {
                                store.final_unknown(&mut run).await?;
                            }
                            None if run.state == RunState::Running
                                && run.operation_digest.is_none()
                                && slots
                                    .as_ref()
                                    .is_some_and(|s| run.expires_at > s.updated_at) =>
                            {
                                run.state = RunState::Interrupted;
                                run.lease_token = None;
                                run.lease_expires_at = None;
                            }
                            _ => store.expire(&mut run).await?,
                        }
                        if let Some(slots) = &mut slots {
                            store.assign(slots, &run, tx).await?;
                        }
                        store.write(filter, &run, tx).await?;
                        Ok(true)
                    })
                })
                .await;
            match result {
                Ok(changed) => repaired += usize::from(changed),
                Err(Error::UnreadableRecord) => {
                    tracing::warn!(run_id = id, "Skipping unreadable program run");
                    // Rotate this candidate without changing its claim, lease or deadline.
                    let mut filter = batch.current();
                    filter.insert("_id", id);
                    let mut update = schedule();
                    if matches!(batch, Batch::Expiry) {
                        filter.insert("updated_at", row.updated_at);
                        update.push(doc! {"$set":{"expiry_retry_at":"$next_reconcile_at"}});
                    }
                    runs.update_one(filter, update).await?;
                }
                Err(_)
                    if erasure_admission::is_erasure_accepted(self.db, &caller.owner_id)
                        .await? => {}
                Err(e) => return Err(e),
            }
        }
        Ok(repaired)
    }
}

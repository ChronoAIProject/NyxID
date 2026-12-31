use super::*;
use crate::services::job_health::mongo::DbJob;
use futures::TryStreamExt;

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

fn expired() -> Document {
    doc! {"$or":[
        {"state":"unknown","journal":{"$elemMatch":{"state":"unknown","payload":{"$type":"object"}}}},
        {"state":"running","$expr":{"$lte":["$lease_expires_at","$$NOW"]}},
        {"state":"waiting","$expr":{"$lte":["$wait_expires_at","$$NOW"]}},
        {"state":{"$in":["running","waiting","interrupted"]},"$expr":{"$lte":["$expires_at","$$NOW"]}}
    ]}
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

    async fn defer(&self, filter: Document, tx: &mut ClientSession) -> Result<()> {
        // Rotate pending receipts behind other expired rows without extending a deadline.
        self.db
            .collection::<Document>(RUNS)
            .update_one(filter, doc! {"$currentDate":{"updated_at":true}})
            .session(tx)
            .await?;
        Ok(())
    }

    pub(super) async fn sweep(&self) -> Result<usize> {
        let runs = self.db.collection::<Document>(RUNS);
        runs.update_many(doc! {"answer_expires_at":{"$type":"date"},"$expr":{"$lte":["$answer_expires_at","$$NOW"]}},
            doc! {"$unset":{"final_answer":"","answer_expires_at":""}}).await?;
        runs.update_many(doc! {"state":"unknown","finished_at":{"$type":"date"},"$expr":{"$lte":[{"$add":["$finished_at",RETENTION_MS]},"$$NOW"]}},
            vec![doc! {"$project":{"owner_id":1,"caller":1,"operation_digest":1,"state":1}}]).await?;
        let candidates: Vec<Document> = runs
            .find(expired())
            .projection(doc! {"owner_id":1,"caller":1})
            .sort(doc! {"updated_at":1})
            .limit(100)
            .await?
            .try_collect()
            .await?;
        let mut repaired = 0;
        for row in candidates {
            let caller = Caller {
                owner_id: row
                    .get_str("owner_id")
                    .map_err(|_| Error::StorageUnavailable)?
                    .to_owned(),
                key: row
                    .get_str("caller")
                    .map_err(|_| Error::StorageUnavailable)?
                    .to_owned(),
            };
            let id = row.get_str("_id").map_err(|_| Error::StorageUnavailable)?;
            let result = self
                .transact(&caller, (&caller, id), |store, tx, &(caller, id)| {
                    Box::pin(async move {
                        let mut filter = expired();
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
                        let mut slots = store.slots(caller, tx).await?;
                        if run.state == RunState::Unknown {
                            if store.reconcile(&run, tx).await? {
                                return Ok(true);
                            }
                            store.defer(filter, tx).await?;
                            return Ok(false);
                        }
                        if let Some(v) = store.expired_receipt(&run, tx).await? {
                            match v {
                                Verdict::Denied | Verdict::Expired => {
                                    store.unsent_receipt(&mut run, v).await?
                                }
                                Verdict::Completed | Verdict::Pending
                                    if run.expires_at > slots.updated_at =>
                                {
                                    store.defer(filter, tx).await?;
                                    return Ok(false);
                                }
                                Verdict::Completed => {
                                    if run.operation_digest.take().is_some() {
                                        run.changes += 1;
                                    }
                                    store.expire(&mut run).await?;
                                }
                                _ => store.expire(&mut run).await?,
                            }
                        } else if run.operation_digest.is_some()
                            || run.expires_at <= slots.updated_at
                            || run.state == RunState::Waiting
                        {
                            store.expire(&mut run).await?;
                        } else {
                            run.state = RunState::Interrupted;
                            run.lease_token = None;
                            run.lease_expires_at = None;
                        }
                        store.assign(&mut slots, &run, tx).await?;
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
                    let mut filter = expired();
                    filter.insert("_id", id);
                    runs.update_one(filter, doc! {"$currentDate":{"updated_at":true}})
                        .await?;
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

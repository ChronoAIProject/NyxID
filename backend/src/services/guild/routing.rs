//! Project verified events in the receipt transaction. The remote item/run
//! references also cover pushes which beat the response binding that run.
use crate::{
    errors::AppResult,
    models::{
        guild_event::{Receipt, Route},
        guild_run,
        guild_share::{self, Share},
    },
    services::erasure_admission,
};
use guild_client::contract::{
    common::Party,
    event::{EventBody, WaitKind, WorkState},
    lifecycle::Cause,
    runtime::AgentState,
    work::RunState,
};
use mongodb::{
    ClientSession, Database,
    bson::{self, doc},
};

#[derive(Default)]
pub(super) struct Effect {
    pub refresh: bool,
    check_stop: bool,
    pub route: Option<Route>,
    pub comment_item: Option<String>,
    offer: Option<(i64, String, Vec<String>)>,
    pub ask: Option<guild_client::contract::event::AskChanged>,
    invalidate_wait: bool,
    keep_holder: Option<(String, String)>,
    archived: Option<(String, String)>,
}

// The creating link will match these digests. Never persist user-supplied
// creator references or actor identities in shared receipts.
pub(super) fn digest(value: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(value.as_bytes()))
}

fn work(w: &WorkState) -> Route {
    Route {
        item: w.id.to_string(),
        creator_hash: w.creator_ref.as_deref().map(digest),
        revision: i64::try_from(w.revision.0).ok(),
        // Route stores an optional string. Keep unknown open and unknown
        // closed events distinct without inventing a successful outcome.
        status: if w.is_over() && !w.status.is_terminal() {
            Some("closed".into())
        } else {
            serde_json::to_value(w.status)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
        },
        ..Default::default()
    }
}

impl Effect {
    pub fn new(body: &EventBody, refresh: bool) -> Self {
        use EventBody::*;
        let mut effect = Self {
            refresh,
            ..Default::default()
        };
        effect.route = match body {
            WorkspaceUpdated(e) => {
                effect.check_stop = e.change.fields.iter().any(|field| field == "stopped");
                // A stop changes neither consent nor membership.
                if effect.check_stop && e.change.fields.len() == 1 {
                    effect.refresh = false;
                }
                None
            }
            AgentUpdated(e) => {
                let changed = |field| e.change.fields.iter().any(|f| f == field);
                if changed("removed") || (e.state == AgentState::Archived && changed("state")) {
                    effect.archived = Some((e.runtime_id.to_string(), e.external_id.clone()));
                }
                None
            }
            CommentCreated(e) => {
                effect.comment_item = Some(e.work_item_id.to_string());
                None
            }
            WorkItemOffered(e) => {
                let candidates = e
                    .candidates
                    .iter()
                    .filter_map(|p| match p {
                        Party::Agent(a) => Some(a.to_string()),
                        Party::Member(_) => None,
                    })
                    .collect();
                effect.offer = i64::try_from(e.offer)
                    .ok()
                    .map(|number| (number, e.work_item.root_id.to_string(), candidates));
                Some(work(&e.work_item))
            }
            WorkItemMoved(e) => {
                effect.invalidate_wait = !matches!(e.cause, Cause::Resume | Cause::Pause);
                if e.cause == Cause::Claim
                    && let Some(run) = &e.run
                    && let (Party::Agent(agent), Some(runtime)) = (&run.holder, &run.runtime_id)
                {
                    effect.keep_holder = Some((agent.to_string(), runtime.to_string()));
                }
                let mut r = work(&e.work_item);
                if let Some(run) = &e.run {
                    r.run = Some(run.id.to_string());
                    r.fence = i64::try_from(run.fence.0).ok();
                    r.lost = matches!(run.state, RunState::Revoked | RunState::Expired);
                    r.authorization_pause = e.cause == Cause::Pause
                        && run.state == RunState::Paused
                        && e.waiting_for == Some(WaitKind::Authorization);
                }
                Some(r)
            }
            WorkItemUpdated(e) => Some(Route {
                assignee_changed: e.fields.iter().any(|field| field == "assignee"),
                ..work(&e.work_item)
            }),
            GuidanceSent(e) => {
                let recipient = match super::recipient(&e.recipient, &e.to) {
                    Some(Party::Member(_)) => return effect,
                    Some(Party::Agent(id)) => Some(id),
                    None => None,
                };
                Some(Route {
                    item: e.work_item_id.to_string(),
                    run: e.run_id.as_ref().map(ToString::to_string),
                    guidance: Some(e.id.to_string()),
                    requester: recipient.is_some(),
                    creator_hash: e.creator_ref.as_deref().map(digest),
                    recipient_hash: recipient.as_ref().map(|a| digest(a.as_str())),
                    ..Default::default()
                })
            }
            AskCreated(e) | AskAnswered(e) | AskEscalated(e) | AskCanceled(e) => {
                effect.ask = Some(e.clone());
                e.work_item_id.as_ref().map(|item| Route {
                    item: item.to_string(),
                    ask: Some(e.id.to_string()),
                    revision: i64::try_from(e.revision.0).ok(),
                    ..Default::default()
                })
            }
            _ => None,
        };
        effect
    }

    pub async fn project(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        row: &Receipt,
    ) -> AppResult<()> {
        if let Some((runtime, agent)) = &self.archived
            && runtime == &row.identity.runtime_id
        {
            super::sync::agent_archived(db, tx, runtime, &row.identity.workspace_id, agent).await?;
        }
        if self.check_stop {
            // Fence admission in the same transaction as the signed receipt.
            // Even an out-of-order notice asks for a fresh read, never a
            // change of authority based on the event body.
            let id = &row.identity;
            let scope = doc! {"runtime_id":&id.runtime_id,"workspace_id":&id.workspace_id};
            let mut active = scope.clone();
            active.insert("$or", vec![doc!{"active":true},
                doc!{"phase":"waiting","reason":super::worker::authorization::WAIT,"service_jobs.0":{"$exists":true}}]);
            db.collection::<bson::Document>(guild_run::COLLECTION_NAME)
                .update_many(active, doc! {"$set":{"stop_check":&id.event_id}})
                .session(&mut *tx)
                .await?;
            let mut waiting = scope.clone();
            waiting.extend(doc!{"phase":"waiting","$or":[{"answered":true},{"credit_wait":true}],"resume_sent":{"$ne":true},"lease_until":null});
            db.collection::<bson::Document>(guild_run::COLLECTION_NAME)
                .update_many(waiting, doc! {"$currentDate":{"due_at":true}})
                .session(&mut *tx)
                .await?;
            let mut answers = scope.clone();
            answers.insert("phase", doc! {"$ne":"ended"});
            db.collection::<bson::Document>(crate::models::guild_answer::COLLECTION_NAME)
                .update_many(answers, vec![doc! {"$set":{
                    "stop_check":&id.event_id,
                    "due_at":{"$cond":[{"$eq":[{"$ifNull":["$lease_until",null]},null]},"$$NOW","$due_at"]}
                }}]).session(&mut *tx).await?;
            let mut retry = scope;
            retry.extend(doc! {"status":"retrying","lease_id":null});
            db.collection::<Share>(guild_share::COLLECTION_NAME)
                .update_many(retry, doc! {"$currentDate":{"due_at":true}})
                .session(&mut *tx)
                .await?;
        }
        if let Some(ask) = &self.ask {
            super::requester::answers::signal(db, tx, &row.identity, ask).await?;
            super::asks::project(db, tx, row, ask).await?;
            if matches!(ask.to, Party::Agent(_)) {
                return Ok(());
            }
        }
        let Some(route) = &row.route else {
            return Ok(());
        };
        let id = &row.identity;
        super::requester::signal(db, tx, id, route, self.ask.as_ref()).await?;
        let runs = db.collection::<bson::Document>(guild_run::COLLECTION_NAME);
        if self.invalidate_wait || route.assignee_changed {
            let mut filter = doc! {
                "runtime_id":&id.runtime_id, "workspace_id":&id.workspace_id,
                "item":&route.item, "sequence":{"$lt":id.sequence}
            };
            if let Some((agent, runtime)) = &self.keep_holder
                && runtime == &id.runtime_id
            {
                filter.insert("remote_id", doc! {"$ne":agent});
            }
            super::worker::authorization::invalidate(db, tx, filter).await?;
        }
        if route.lost {
            runs.update_one(
                doc! {"workspace_id":&id.workspace_id,"runtime_id":&id.runtime_id,
                "item":&route.item,"run_id":&route.run,"fence":&route.fence,"active":true},
                doc! {"$set":{"revoked":true}},
            )
            .session(&mut *tx)
            .await?;
        }
        let Some((offer, root, candidates)) = &self.offer else {
            return Ok(());
        };
        if candidates.is_empty() {
            return Ok(());
        }
        let mut shares = db
            .collection::<Share>(guild_share::COLLECTION_NAME)
            .find(doc! {
                "workspace_id":&id.workspace_id,"runtime_id":&id.runtime_id,"desired":true,
                "remote_id":{"$in":candidates}
            })
            .session(&mut *tx)
            .await?;
        while let Some(share) = shares.next(&mut *tx).await.transpose()? {
            let kind = share.owner_kind();
            let Some(remote) = share.remote_id else {
                continue;
            };
            let key = doc! {"workspace_id":&id.workspace_id,"item":&route.item,"offer":offer,"remote_id":&remote};
            if runs
                .find_one(key.clone())
                .session(&mut *tx)
                .await?
                .is_some()
            {
                continue;
            }
            match erasure_admission::fence_in_session(db, &share.user_id, tx).await {
                Err(crate::errors::AppError::Conflict(_)) => continue,
                result => result?,
            }
            let mut fields = doc! {
                "_id":uuid::Uuid::new_v4().to_string(),"user_id":&share.user_id,"agent_id":&share.agent_id,
                "runtime_id":&id.runtime_id,"generation":share.generation,"event_id":&id.event_id,
                "sequence":id.sequence,"root":root,"epoch":0_i64,"phase":"offered","active":false,
                "created_at":bson::DateTime::from_chrono(row.received_at),"due_at":bson::DateTime::now(),
            };
            if !kind.is_person() {
                fields.insert("owner_kind", "organization");
            }
            runs.update_one(key, doc! {"$setOnInsert":fields})
                .upsert(true)
                .session(&mut *tx)
                .await?;
        }
        Ok(())
    }
}

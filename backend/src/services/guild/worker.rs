//! A push creates a durable candidate. MongoDB leases serialize recovery,
//! while only a confirmed Guild lease can authorize a model turn.
pub(crate) mod authorization;
pub(super) mod comments;
mod input;
mod parents;
pub(super) mod question;
mod recovery;
mod remote;
pub(crate) mod service_jobs;
mod store;
#[cfg(test)]
pub(super) mod tests;
mod turn;
mod usage;
pub(super) mod values;

use super::{directory::Directory, limits, registration, requester};
use crate::services::job_health::mongo::DbJob;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::{self, AssistantConversation},
        guild_event,
        guild_run::{COLLECTION_NAME, CommentHead, Run},
        guild_share::{self, Share},
        guild_turn::Execution,
    },
    services::{assistant_nyxagent as engine, transaction_service},
};
use chrono::Utc;
pub(crate) use comments::{Review, check_result};
use futures::{StreamExt, stream::FuturesUnordered};
use guild_client::{
    Client, Held,
    contract::{
        common::{Fence, Party, Usage},
        ids::{AgentId, RunId, WorkItemId, WorkspaceId},
        work::*,
    },
};
pub(crate) use input::ClaimInput;
pub(super) use input::{Continuation, Correction, creator_hash};
use mongodb::{
    Database,
    bson::{self, DateTime, Document, doc},
};
pub(super) use remote::{ends as denied, failure_text, held, start_allowed};
use std::{sync::Arc, time::Duration};
use store::{change, defer, end, jobs};
pub(crate) use store::{ensure_indexes, slots_raised, wake_after_settlement};
pub(super) use store::{leads, live, schedule, share};
use tokio::sync::broadcast;
pub(crate) use turn::{
    admit, authorize, bind_model, bind_organization_route, check_turn, response_started, settled,
    watch,
};
pub(super) use turn::{execution_share, lost};
pub(super) use usage::answer_usage;

#[async_trait::async_trait]
pub(crate) trait Engine: Send + Sync {
    async fn question(
        &self,
        state: &AppState,
        thread: &AssistantConversation,
        origin: &assistant_conversation::ChannelOrigin,
        text: &str,
        receipt: &str,
    );
    async fn deliver(
        &self,
        state: &AppState,
        link: &crate::models::guild_link::Link,
        admission: requester::Admission,
        text: String,
    ) -> AppResult<bool>;
    async fn guide(
        &self,
        state: &AppState,
        link: &crate::models::guild_link::Link,
        turn: &str,
        admission: crate::services::guild::requester::Admission,
        text: String,
    ) -> AppResult<bool>;
    async fn start(
        &self,
        state: &AppState,
        row: &Run,
        claim: ClaimInput,
        text: String,
    ) -> AppResult<bool>;
    async fn steer(
        &self,
        state: &AppState,
        row: &Run,
        input: crate::models::guild_turn::Input,
        text: String,
    ) -> AppResult<bool>;
}

fn invalid() -> AppError {
    AppError::AssistantTurnRequired
}

type Wake = broadcast::Sender<()>;

/// Only watch metadata. Subscriptions are hints; no cursor or in-memory
/// message is needed to reconstruct the work after a process exits.
pub(super) async fn listen(
    db: &Database,
    wake: &Wake,
    capacity: &broadcast::Sender<String>,
) -> AppResult<()> {
    let mut stream=db.watch().pipeline([
        doc!{"$match":{"$or":[
            {"ns.coll":guild_event::COLLECTION_NAME,"operationType":"insert","fullDocument.event_type":"workspace.updated"},
            {"ns.coll":guild_event::COLLECTION_NAME,"operationType":"insert","fullDocument.route":{"$exists":true}},
            {"ns.coll":crate::models::guild_answer::COLLECTION_NAME,"operationType":"insert"},
            {"ns.coll":crate::models::guild_answer::COLLECTION_NAME,"updateDescription.updatedFields.phase":{"$in":["sending","ended"]}},
            {"ns.coll":crate::models::guild_answer::COLLECTION_NAME,"updateDescription.updatedFields.slot_wait":false},
            {"ns.coll":{"$in":[COLLECTION_NAME,crate::models::guild_answer::COLLECTION_NAME]},
                "updateDescription.updatedFields.wait_signal":{"$type":"string"}},
            {"ns.coll":COLLECTION_NAME,"operationType":"insert"},
            {"ns.coll":crate::models::guild_link::COLLECTION_NAME,"operationType":"insert"},
            {"ns.coll":crate::models::guild_link::COLLECTION_NAME,"updateDescription.updatedFields.terminal":true},
            {"ns.coll":crate::models::guild_link::COLLECTION_NAME,"updateDescription.updatedFields.in_flight":{"$exists":true}},
            {"ns.coll":crate::models::guild_link::COLLECTION_NAME,"updateDescription.updatedFields.phase":{"$type":"string"}},
            {"ns.coll":COLLECTION_NAME,"updateDescription.updatedFields.reason":{"$type":"string"}},
            {"ns.coll":COLLECTION_NAME,"updateDescription.updatedFields.phase":{"$in":["settled","ended"]}},
            {"ns.coll":crate::models::assistant_settings::COLLECTION_NAME,"updateDescription.updatedFields.max_concurrent_subagent_turns":{"$exists":true}},
            {"ns.coll":COLLECTION_NAME,"updateDescription.removedFields":"capacity_wait"},
            {"ns.coll":COLLECTION_NAME,"updateDescription.updatedFields.answered":true},
            {"ns.coll":COLLECTION_NAME,"updateDescription.updatedFields.revoked":true},
            {"ns.coll":guild_share::COLLECTION_NAME,"updateDescription.updatedFields.status":{"$exists":true}},
            {"ns.coll":COLLECTION_NAME,"updateDescription.updatedFields.response_started":{"$type":"date"}}
        ]}},
        doc!{"$project":{"ns":1,"operationType":1,"documentKey":{
            "_id":"$documentKey._id",
            "signal":"$updateDescription.updatedFields.wait_signal",
            "phase":"$updateDescription.updatedFields.phase",
            "slot":"$updateDescription.updatedFields.slot_wait"
        }}}
    ]).await?;
    while let Some(event) = stream.next().await {
        if let Some(change) = event?.document_key
            && let Ok(signal) = change.get_str("signal")
        {
            let workspace = signal.split('/').next().unwrap_or_default();
            let _ = capacity.send(workspace.to_owned());
            // A capacity hint alone does not make any worker due.
            if !matches!(change.get_bool("slot"), Ok(false))
                && !signal.contains("/jobs")
                && !matches!(change.get_str("phase"), Ok("sending" | "ended"))
            {
                continue;
            }
        }
        let _ = wake.send(());
    }
    Ok(())
}

pub(super) fn spawn(state: AppState, engine: Arc<dyn Engine>) {
    let Some(config) = &state.guild else { return };
    let runtime = config.runtime_id.clone();
    let db = transaction_service::durable_database(&state.db);
    let wake = config.wake.clone();
    super::credit::spawn(&state, db.clone(), wake.clone());
    super::asks::spawn(state.clone(), runtime.clone(), wake.subscribe());
    let listener = wake.clone();
    let capacity = config.capacity.clone();
    // Keep the cross-replica change stream alive until the last admitted
    // worker exits, including while the local HTTP listener is draining.
    let (done, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let watch_db = db.clone();
    let shutdown = state.shutdown.clone();
    shutdown.spawn_recurring(DbJob::WorkspaceListener, async move {
        loop {
            tokio::select! {
                _=&mut stopped=>return,
                _=listen(&watch_db,&listener,&capacity)=>tracing::warn!("Guild work listener restarting"),
            }
            tokio::select! {
                _=&mut stopped=>return,
                ()=tokio::time::sleep(Duration::from_secs(5))=>{}
            }
        }
    });
    state.shutdown.clone().spawn_recurring(DbJob::WorkspaceWork, async move {
        let _done = done;
        let mut receiver = wake.subscribe();
        let mut sweep = tokio::time::interval(limits::SYNC_SWEEP);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut workers=FuturesUnordered::new();
        let mut parents=parents::Keeper::new(&state,&db);
        let mut more=false;
        let mut returns=FuturesUnordered::new();
        let mut pending=false;
        // Taking a row commits its local lease in the database. Neither call
        // may be dropped halfway: the row would then wait, with no worker,
        // until that lease expires. Poll them to the end, one of each.
        let mut taking=FuturesUnordered::new();
        let mut collecting=FuturesUnordered::new();
        // A push can precede response.created. Retry only due local work
        // after activity. The regular sweep also covers a missed change.
        let mut retry=None;
        loop {
            // Clear the flag before the call, so that a wake during the call
            // asks for another one.
            if more && taking.is_empty() && (workers.len()>=limits::MAX_WORKERS || !parents.has_ready()) {
                more=false;
                taking.push(store::take(&db,&runtime,workers.len()>=limits::MAX_WORKERS));
            }
            if pending && collecting.is_empty() && returns.len()<limits::MAX_WORKERS {
                pending=false;
                collecting.push(requester::acquire(&db,&runtime));
            }
            let room=workers.len()+taking.len()<limits::MAX_WORKERS;
            tokio::select! {
                biased;
                ()=state.shutdown.intake_stopped()=>break,
                Some(wait)=workers.next(), if !workers.is_empty()=>{
                    if let Some(wait)=wait { parents.push(wait); }
                    more=true;
                }
                (row,session)=parents.next(room)=>{
                    workers.push(Box::pin(process(&state,&db,row,engine.as_ref(),wake.subscribe(),Some(session))));
                }
                Some(_)=returns.next(), if !returns.is_empty()=>{
                    pending=true;
                    retry.get_or_insert_with(||tokio::time::Instant::now()+limits::RETURN_RETRY);
                }
                ()=async {if let Some(when)=retry {tokio::time::sleep_until(when).await}}, if retry.is_some()=>{
                    pending=true;
                    retry=None;
                }
                _=receiver.recv()=>{more=true;pending=true;parents.wake();},
                _=sweep.tick()=>{more=true;pending=true;parents.sweep();},
                Some(result)=collecting.next(), if !collecting.is_empty()=>{
                    match result {
                        Ok(Some(link))=>{
                            pending=true;
                            returns.push(Box::pin(requester::drive(&state,&db,link,engine.as_ref())));
                        }
                        Ok(None)=>{}
                        Err(_)=>tracing::warn!("Workspace delivery acquisition deferred"),
                    }
                }
                Some(result)=taking.next(), if !taking.is_empty()=>{
                    match result {
                        Ok(Some(row))=>{
                            more=true;
                            if parents::waiting(&row) {
                                parents.push(parents::Wait::new(&row,None));
                            } else {
                                workers.push(Box::pin(process(&state,&db,row,engine.as_ref(),wake.subscribe(),None)));
                            }
                        }
                        Ok(None)=>{}
                        Err(_)=>tracing::warn!("Guild work acquisition deferred"),
                    }
                }
            }
        }
        // Hand back a row taken as the drain began, for another replica.
        if let Some(Ok(Some(row)))=taking.next().await {
            let _=defer(&db,&row,Duration::ZERO).await;
        }
        if let Some(Ok(Some(link)))=collecting.next().await {
            let _=requester::release(&db,&link,Some(Duration::ZERO)).await;
        }
        parents.drain().await;
        while let Some(wait)=workers.next().await {
            if let Some(wait)=wait { parents.push(wait); }
        }
        parents.drain().await;
        while returns.next().await.is_some(){}
    });
}

fn process<'a>(
    state: &'a AppState,
    db: &'a Database,
    row: Run,
    engine: &'a dyn Engine,
    mut wake: broadcast::Receiver<()>,
    session: Option<remote::Session>,
) -> impl Future<Output = Option<parents::Wait>> + 'a {
    // Count admission immediately, even before this future is first polled.
    let work = state.shutdown.work();
    async move {
        let _work = work;
        if row.phase == "ended" {
            if authorization::resume_lost(state, db, &row).await.is_err() {
                tracing::warn!("Workspace approval cleanup deferred");
            }
            return None;
        }
        let renewal = async {
            loop {
                tokio::time::sleep(Duration::from_secs(limits::LOCAL_RENEW_SECONDS)).await;
                if !matches!(
                    tokio::time::timeout(
                        Duration::from_secs(limits::LOCAL_RENEW_SECONDS),
                        store::renew(db, &row)
                    )
                    .await,
                    Ok(Ok(()))
                ) {
                    return;
                }
            }
        };
        let run = async {
            if let Some(session) = session {
                return Box::pin(supervise(
                    state,
                    db,
                    row.clone(),
                    engine,
                    &mut wake,
                    session,
                ))
                .await;
            }
            Box::pin(drive(state, db, row.clone(), engine, &mut wake)).await
        };
        tokio::select! {
            biased;
            ()=renewal=>{tracing::warn!("Guild worker lease lost");None},
            result=Box::pin(run)=>match result {
                Ok(wait)=>wait,
                Err(_)=>{
                    tracing::warn!("Guild operation deferred");
                    let _=defer(db,&row,Duration::from_secs(5)).await;
                    None
                }
            }
        }
    }
}

async fn drive(
    state: &AppState,
    db: &Database,
    mut row: Run,
    engine: &dyn Engine,
    wake: &mut broadcast::Receiver<()>,
) -> AppResult<Option<parents::Wait>> {
    if row.phase == "waiting" {
        return Box::pin(authorization::resume(state, db, &row))
            .await
            .map(|()| None);
    }
    if row.phase == "finishing" {
        return remote::finish(state, db, &row).await.map(|()| None);
    }
    if row.run_id.is_none() {
        if state.shutdown.is_draining() {
            return defer(db, &row, Duration::ZERO).await.map(|()| None);
        }
        if row.phase == "offered" && store::superseded(db, &row).await? {
            return end(db, &row, "superseded").await.map(|()| None);
        }
        if store::refreshing(db, &row).await? {
            return defer(db, &row, limits::SYNC_SWEEP).await.map(|()| None);
        }
        if !state.encryption_keys.contextual_record_writes()
            || store::share(db, &row).await?.is_none()
        {
            if store::pending(db, &row).await? {
                return defer(db, &row, limits::SYNC_SWEEP).await.map(|()| None);
            }
            return end(db, &row, "ineligible").await.map(|()| None);
        }
        if !registration::capability_ready(db, super::MODES_READINESS).await? {
            return defer(db, &row, limits::SYNC_SWEEP).await.map(|()| None);
        }
        // Ask the service about an offer only when it is its turn.
        if row.phase == "offered" && store::keeps_waiting(db, &row).await? {
            return Ok(None);
        }
        let directory = Directory::connect(state).await.map_err(|_| invalid())?;
        let (eligible, fits) = remote::eligible_offer(db, &row, &directory).await?;
        if !matches!(eligible, remote::Eligibility::Ready) {
            if store::share(db, &row).await?.is_none() && store::pending(db, &row).await? {
                return defer(db, &row, limits::SYNC_SWEEP).await.map(|()| None);
            }
            return end(db, &row, "ineligible").await.map(|()| None);
        }
        if row.phase == "offered" {
            if !fits {
                return defer(db, &row, limits::SYNC_SWEEP).await.map(|()| None);
            }
            let Some(reserved) = store::reserve(db, &row).await? else {
                return Ok(None);
            };
            row = reserved;
        }
        if state.shutdown.is_draining() {
            return defer(db, &row, Duration::ZERO).await.map(|()| None);
        }
        let Some(claim) = remote::claim(state, db, &row, &directory).await? else {
            return Ok(None);
        };
        row = claim;
    }
    // Re-establish W9 after every acquisition, including a fresh repeat.
    if store::revoked(db, &row).await? {
        return turn::lost(db, &row).await.map(|()| None);
    }
    if row.phase == "held" && row.reason.is_none() {
        if state.shutdown.is_draining() {
            return remote::settle(state, db, &row, Some("shutdown"))
                .await
                .map(|()| None);
        }
        row = recovery::prepare(db, &row).await?;
    }
    let Some(session) = remote::Session::resume(state, db, &row).await? else {
        return Ok(None);
    };
    Box::pin(supervise(state, db, row, engine, wake, session)).await
}

async fn supervise(
    state: &AppState,
    db: &Database,
    row: Run,
    engine: &dyn Engine,
    wake: &mut broadcast::Receiver<()>,
    session: remote::Session,
) -> AppResult<Option<parents::Wait>> {
    let (renew, session) = tokio::sync::watch::channel(session);
    tokio::select! {
        biased;
        result=Box::pin(remote::Session::maintain(state,db,&row,renew))=>result.map(|()|None),
        result=Box::pin(execute(state,db,row.clone(),engine,wake,session))=>result,
    }
}

fn completed_organization_turn(row: &Run) -> bool {
    !row.owner_kind.is_person()
        && row.phase == "settled"
        && !row.has_children
        && !values::pending(row)
}

fn delivery_limit_reached(row: &Run) -> bool {
    row.delivery_deadline
        .is_some_and(|at| at <= DateTime::now())
}

fn delivery_expired(row: &Run) -> bool {
    delivery_limit_reached(row)
        || row
            .delivery_wait_at
            .is_some_and(|at| Utc::now() - at.to_chrono() >= chrono::TimeDelta::hours(24))
}

// Keep the lease and parent-return checks in step with expired(). Both
// callers already require a run with no stop reason.
pub(super) fn before_deadline() -> Document {
    doc! {"$and":[
    {"$or":[{"$not":["$delivery_deadline"]},{"$gt":["$delivery_deadline","$$NOW"]}]},
    {"$gt":[{"$cond":[{"$and":[{"$eq":["$phase","settled"]},"$has_children","$deadline"]},
    {"$max":["$deadline",{"$add":["$sent_at",limits::CHILD_WAIT.num_milliseconds()]}]},
    "$deadline"]},"$$NOW"]}]}
}

fn expired(row: &Run) -> Option<&'static str> {
    if completed_organization_turn(row) {
        return delivery_expired(row).then_some("delivery_timeout");
    }
    if delivery_limit_reached(row) {
        return Some("delivery_timeout");
    }
    let Some(at) = row.deadline else {
        return Some("timeout");
    };
    let deadline = at.to_chrono();
    let deadline = if row.phase == "settled" && row.has_children && row.reason.is_none() {
        // A parent settled before rollout still has its first round's deadline.
        row.sent_at.map_or(deadline, |at| {
            deadline.max(at.to_chrono() + limits::CHILD_WAIT)
        })
    } else {
        deadline
    };
    (Utc::now() >= deadline).then_some("timeout")
}

async fn execute(
    state: &AppState,
    db: &Database,
    mut row: Run,
    engine: &dyn Engine,
    wake: &mut broadcast::Receiver<()>,
    current: tokio::sync::watch::Receiver<remote::Session>,
) -> AppResult<Option<parents::Wait>> {
    let mut abandoned = row.phase == "running";
    if row.phase == "held" && row.repeats > 0 && row.reason.is_none() {
        let session = current.borrow().clone();
        tokio::select! {
            biased;
            ()=state.shutdown.intake_stopped()=>return remote::settle(state,db,&row,Some("shutdown")).await.map(|()|None),
            result=Box::pin(input::restore(state,db,&row,&session))=>result?,
        }
    }
    let mut cutoff = false;
    let mut boundary = tokio::time::interval(limits::SYNC_SWEEP);
    boundary.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        row = store::owned(db, &row).await?;
        let session = current.borrow().clone();
        if store::revoked(db, &row).await? {
            return turn::lost(db, &row).await.map(|()| None);
        }
        if row.stop_check.is_some()
            || row.phase == "held"
            || (row.phase == "settled" && row.has_children)
            || values::pending(&row)
        {
            let stopped = session.directory.stopped(&session.held.workspace_id).await;
            if !matches!(stopped, Ok(false)) {
                // A completed result still counts. Do not try to acknowledge
                // guidance or start another round while stopped.
                if row.phase == "settled"
                    && !row.has_children
                    && !values::pending(&row)
                    && row.reason.is_none()
                    && row.finish_attempt == 0
                    && !recovery::lost_reply(db, &row).await?
                {
                    let reason = expired(&row);
                    return remote::settle(state, db, &row, reason).await.map(|()| None);
                }
                if stopped.is_err() {
                    return turn::freeze(db, &row).await.map(|()| None);
                }
                return remote::stop(state, db, &row).await.map(|()| None);
            }
            if let Some(event) = &row.stop_check {
                let mut filter = store::local(&row);
                filter.insert("stop_check", event);
                if jobs(db)
                    .update_one(filter, doc! {"$unset":{"stop_check":1}})
                    .await?
                    .matched_count
                    == 0
                {
                    continue;
                }
            }
        }
        let elapsed = Utc::now() - row.sent_at.ok_or_else(invalid)?.to_chrono();
        if row.phase == "running"
            && row.reason.as_deref() == Some(authorization::WAIT)
            && !abandoned
            && !cutoff
            && let Some(left) = row.card_at.and_then(|at| {
                (at.to_chrono() + chrono::TimeDelta::seconds(limits::CARD_SETTLE_SECONDS)
                    - Utc::now())
                .to_std()
                .ok()
            })
        {
            tokio::select! {
                _=wake.recv()=>{},
                _=tokio::time::sleep(left)=>{},
                ()=state.shutdown.turn_offer_due()=>cutoff=true,
            }
            continue;
        }
        let mut revision = None;
        let reason = if row.reason.is_some() {
            row.reason.as_deref()
        } else if let Some(reason) = expired(&row) {
            Some(reason)
        } else if (state.shutdown.is_draining() && row.phase == "held")
            || (cutoff && row.phase == "running")
        {
            Some("shutdown")
        } else if row.phase == "held"
            && elapsed >= chrono::TimeDelta::seconds(limits::CAPACITY_WAIT_SECONDS)
        {
            Some("capacity")
        } else if let Some(share) = store::observed(db, &row).await? {
            if share.status != guild_share::Status::Active {
                if completed_organization_turn(&row) {
                    return store::wait_to_deliver(db, &row).await.map(|()| None);
                }
                // Keep the same worker epoch and independent heartbeat.
                if row.phase == "settled" && state.shutdown.is_draining() {
                    return defer(db, &row, Duration::ZERO).await.map(|()| None);
                }
                if parents::waiting(&row) {
                    return Ok(Some(parents::Wait::new(&row, Some(session))));
                }
                tokio::select! {
                    _=wake.recv()=>{},
                    _=boundary.tick()=>{},
                    ()=state.shutdown.intake_stopped(), if row.phase!="running"=>{},
                    ()=state.shutdown.turn_offer_due(), if row.phase=="running"=>cutoff=true,
                }
                continue;
            }
            revision = Some(share.sync_revision);
            if abandoned || (row.phase == "settled" && recovery::lost_reply(db, &row).await?) {
                Some("turn_lost")
            } else {
                None
            }
        } else if store::pending(db, &row).await? {
            if completed_organization_turn(&row) {
                return store::wait_to_deliver(db, &row).await.map(|()| None);
            }
            if row.phase == "settled" {
                return defer(db, &row, limits::SYNC_SWEEP).await.map(|()| None);
            }
            if row.phase == "running" {
                turn::pause_publication(db, &row).await?;
                continue;
            }
            Some("capacity")
        } else if store::owned(db, &row).await?.generation != row.generation {
            // A compatible save raced the share read. Repeat all checks.
            continue;
        } else {
            Some("access_lost")
        };
        if reason.is_none() && row.phase == "settled" && row.response_started.is_some() {
            input::acknowledge(db, &row, &session).await?;
        }
        if reason.is_none()
            && row.phase == "settled"
            && state.shutdown.is_draining()
            && (row.has_children || row.finish_attempt > 0 || values::pending(&row))
        {
            // Between rounds there is no running model to interrupt. Let a
            // new replica heartbeat the same run and continue the wait.
            return defer(db, &row, Duration::ZERO).await.map(|()| None);
        }
        if reason.is_none() && row.phase == "settled" && row.has_children {
            if row
                .synthesis_wait
                .as_ref()
                .is_none_or(|w| w.epoch != row.epoch)
            {
                return Ok(Some(parents::Wait::new(&row, Some(session))));
            }
            let correction = input::correction(db, &row, &session, &mut vec![]).await?;
            match Box::pin(requester::resume(state, db, &row, engine, correction)).await {
                Ok(true) => {
                    abandoned = false;
                    continue;
                }
                Err(AppError::AssistantTurnRequired) => {
                    if store::owned(db, &row).await?.stop_check.is_some()
                        || store::share(db, &row).await?.map(|s| s.sync_revision) != revision
                    {
                        continue;
                    }
                    turn::latch(db, &row, "child_unavailable").await?;
                    continue;
                }
                _ => return Ok(Some(parents::Wait::new(&row, Some(session)))),
            }
        } else if reason.is_some()
            || (row.phase == "settled"
                && !values::pending(&row)
                && (row.finish_attempt == 0 || remote::children_closed(db, &row, &session).await?))
        {
            return remote::settle(state, db, &row, reason).await.map(|()| None);
        } else if completed_organization_turn(&row) {
            // A refused submission can expose children created elsewhere.
            // The result is complete, but delivery is still waiting.
            return store::wait_to_deliver(db, &row).await.map(|()| None);
        }
        if parents::waiting(&row) {
            return Ok(Some(parents::Wait::new(&row, Some(session))));
        }
        let step = async {
            if values::pending(&row) {
                return Box::pin(values::start(state, db, &row, &session, engine)).await;
            }
            if row.phase == "held" {
                if !input::start(state, db, &row, &session, engine).await? {
                    return Ok(false);
                }
            } else if row.phase == "running" {
                input::deliver(state, db, &row, &session, engine).await?;
            }
            Ok::<_, AppError>(true)
        };
        let outcome = tokio::select! {
            biased;
            ()=state.shutdown.turn_offer_due(), if row.phase=="running"=>{
                cutoff=true;
                continue;
            }
            result=Box::pin(step)=>result,
        };
        match outcome {
            Err(error @ (AppError::AssistantTurnRequired | AppError::NotFound(_))) => {
                // A fast reply or revocation can win between reading the
                // worker and opening the execution thread. Engine reads
                // deliberately hide a thread that no longer has authority.
                let latest = store::owned(db, &row).await?;
                if latest.phase != row.phase
                    || latest.has_children != row.has_children
                    || latest.reason.is_some()
                    || latest.stop_check.is_some()
                    || store::revoked(db, &latest).await?
                    || store::share(db, &latest).await?.map(|s| s.sync_revision) != revision
                {
                    continue;
                }
                if matches!(error, AppError::NotFound(_)) {
                    return Err(error);
                }
                turn::latch(db, &row, "input_unavailable").await?;
                continue;
            }
            Err(AppError::Internal(_)) => {
                tokio::select! {
                    ()=tokio::time::sleep(Duration::from_secs(2))=>{},
                    ()=state.shutdown.intake_stopped(), if row.phase=="held"=>{},
                    ()=state.shutdown.turn_offer_due(), if row.phase=="running"=>cutoff=true,
                }
                continue;
            }
            Err(e) => return Err(e),
            Ok(true) if row.phase == "held" || values::pending(&row) => {
                abandoned = false;
                continue;
            }
            _ => {}
        }
        tokio::select! {
            _=wake.recv()=>{},
            _=boundary.tick()=>{},
            ()=state.shutdown.intake_stopped(), if row.phase!="running"=>{},
            ()=state.shutdown.turn_offer_due(), if row.phase=="running"=>cutoff=true,
        }
    }
}

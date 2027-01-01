//! Answer an agent's open ask. No claim, owner chat, tool or key authority.
mod context;
mod remote;
mod store;
#[cfg(test)]
mod tests;
mod turn;

use super::{ANSWERS_READINESS, directory::Directory, limits, registration, worker};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        guild_answer::{ApprovalIssue, Job},
        guild_share::{self, Share},
    },
    services::transaction_service,
};
use chrono::Utc;
use futures::{StreamExt, stream::FuturesUnordered};
use guild_client::{
    Client,
    contract::{
        ask::{Answer, Ask, AskBody, AskState, PassReason, Verdict},
        common::{Assignee, PageQuery, Party, Usage},
        ids::{AgentId, AskId, WorkspaceId},
        runtime::AgentState,
    },
};
use mongodb::{
    Database,
    bson::{self, DateTime, Document, doc},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::sync::{Notify, broadcast};

pub(super) use store::{ORG_ANSWER, ensure_indexes, project, share};

const MAX_ROUTING_RETRIES: usize = 2;

fn invalid() -> AppError {
    AppError::AssistantTurnRequired
}

#[derive(Serialize, Deserialize, Copy, Clone, Debug, PartialEq, Eq)]
enum Reason {
    Timeout,
    Limit,
    Stopped,
    // Keep the sealed representation readable during a rolling upgrade.
    #[serde(rename = "Interrupted")]
    Other,
    NoCredit,
    NoModel,
    CannotJudge,
    #[serde(skip)]
    ReviewTooLarge,
    #[serde(skip)]
    InvalidApproval(ApprovalIssue),
    NoCandidate,
    NeedsApproval,
}

fn attempts(row: &Job) -> usize {
    row.turns.len().saturating_sub(row.unfunded_turns.len())
}

#[derive(Serialize, Deserialize)]
struct Reply {
    decision: Result<Answer, Reason>,
    usage: Option<Usage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

impl Reply {
    fn new(decision: Result<Answer, Reason>, usage: Option<Usage>) -> Self {
        let (decision, note) = match decision {
            Err(Reason::ReviewTooLarge) => (
                Err(Reason::CannotJudge),
                Some("The review material was too large to assess in full.".into()),
            ),
            Err(Reason::InvalidApproval(_)) => (Err(Reason::CannotJudge), None),
            _ => (decision, None),
        };
        Self {
            decision,
            usage,
            note,
        }
    }
}

struct Access {
    directory: Directory,
    client: Client,
    agent: AgentId,
    workspace: WorkspaceId,
    id: AskId,
}

impl Access {
    async fn connect(state: &AppState, row: &Job) -> AppResult<Self> {
        let directory = Directory::connect(state).await.map_err(|_| invalid())?;
        let agent = AgentId::try_from(row.remote_id.clone()).map_err(|_| invalid())?;
        let workspace = WorkspaceId::try_from(row.workspace_id.clone()).map_err(|_| invalid())?;
        let id = AskId::try_from(row.ask.clone()).map_err(|_| invalid())?;
        Ok(Self {
            client: directory.client.as_agent(&agent),
            directory,
            agent,
            workspace,
            id,
        })
    }

    fn error(&self, e: guild_client::Error) -> AppError {
        self.directory.rejected(&e);
        invalid()
    }

    async fn stopped(&self) -> AppResult<bool> {
        self.directory
            .stopped(&self.workspace)
            .await
            .map_err(|_| invalid())
    }

    async fn open(&self, row: &Job) -> AppResult<Option<Ask>> {
        self.read_open(row, false).await
    }

    async fn read_open(&self, row: &Job, finishing: bool) -> AppResult<Option<Ask>> {
        let ask = match self.client.get_ask(&self.workspace, &self.id).await {
            Ok(ask) => ask,
            Err(e) if worker::denied(&e) => return Ok(None),
            Err(e) => return Err(self.error(e)),
        };
        let revision = i64::try_from(ask.revision.0).ok();
        let addressed =
            ask.to == Party::Agent(self.agent.clone()) && revision == Some(row.revision);
        // Only publication may follow a switch-off. Never take a new turn
        // or submit a pass for the person who now holds the question.
        let begun = finishing
            && !row.turns.is_empty()
            && matches!(ask.to, Party::Member(_))
            && ask.pass_reason == Some(PassReason::AgentStopped)
            && ask.escalated_from == Some(Party::Agent(self.agent.clone()))
            && revision.is_some_and(|n| n - 1 == row.revision);
        Ok((ask.id == self.id
            && ask.state == AskState::Open
            && (addressed || begun)
            && ask.work_item_id.as_ref().map(|id| id.as_str()) == row.item.as_deref())
        .then_some(ask))
    }

    async fn profile(
        &self,
        db: &Database,
        row: &Job,
        finishing: bool,
    ) -> AppResult<Option<(guild_client::contract::runtime::Agent, String)>> {
        let mut filter = store::share(row);
        if finishing && !row.turns.is_empty() {
            // Sync can record the switch before the original reply is sent.
            // Only an answer that was already underway may still count.
            filter.insert(
                "status",
                doc! {"$in":["active","pending","retrying","disabled"]},
            );
            filter.insert("ended_generation", doc! {"$ne":row.generation});
        }
        let Some(share) = db
            .collection::<Share>(guild_share::COLLECTION_NAME)
            .find_one(filter)
            .await?
            .filter(Share::continues_registration)
        else {
            if !row.owner_kind.is_person()
                && super::organization::pending(db, store::share(row)).await?
            {
                return Err(invalid());
            }
            return Ok(None);
        };
        if share.organization.is_none()
            && matches!(
                share.status,
                guild_share::Status::Pending | guild_share::Status::Retrying
            )
        {
            return Err(invalid());
        }
        if !super::organization::eligible(db, &share).await? {
            if !row.owner_kind.is_person()
                && super::organization::pending(db, store::share(row)).await?
            {
                return Err(invalid());
            }
            return Ok(None);
        }
        let Some(binding) = self
            .directory
            .binding(self.workspace.clone(), &row.user_id, row.owner_kind)
            .await
            .map_err(|_| invalid())?
            .filter(|b| b.publish && b.matches(&share))
        else {
            return Ok(None);
        };
        let agent = self
            .directory
            .client
            .get_agent(&self.workspace, &self.agent, &Default::default())
            .await
            .map_err(|e| self.error(e))?;
        Ok((agent.id == self.agent
            && ((agent.enabled && agent.state == AgentState::Active)
                || (finishing && matches!(agent.state, AgentState::Active | AgentState::Paused)))
            && agent.owner == binding.owner
            && agent.access == super::assignment::remote(share.access)
            && agent.external_id == row.agent_id
            && agent.runtime_id.as_str() == row.runtime_id
            && limits::accepts_open_goals(agent.max_concurrent_runs))
        .then_some((agent, binding.info.name)))
    }
}

pub(super) fn spawn(state: AppState, runtime: String, mut wake: broadcast::Receiver<()>) {
    let db = transaction_service::durable_database(&state.db);
    state.shutdown.clone().spawn_worker(async move {
        let mut sweep = tokio::time::interval(limits::SYNC_SWEEP);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut jobs = FuturesUnordered::new();
        let mut reset: Option<tokio::time::Instant> = None;
        let mut taking = FuturesUnordered::new();
        let mut more = false;
        loop {
            if more && jobs.len() < limits::MAX_WORKERS && taking.is_empty() {
                more=false;
                taking.push(store::acquire(&db, &runtime));
            }
            tokio::select! {
                () = state.shutdown.intake_stopped() => break,
                _ = wake.recv() => more=true,
                _ = sweep.tick() => more=true,
                () = tokio::time::sleep_until(reset.unwrap_or_else(tokio::time::Instant::now)), if reset.is_some() => {
                    reset=None;
                    more=true;
                }
                Some(next) = jobs.next(), if !jobs.is_empty() => {
                    more=true;
                    if let Some(next)=next { reset=Some(reset.map_or(next,|t|t.min(next))); }
                }
                Some(result) = taking.next(), if !taking.is_empty() => {
                    match result {
                        Ok(Some(row))=>{
                            let work=state.shutdown.work();
                            let pass=process(&state,&db,row,wake.resubscribe());
                            jobs.push(Box::pin(async move {let _work=work;pass.await}));
                            more=true;
                        }
                        Ok(None)=>{}
                        Err(_)=>tracing::warn!("Workspace answer acquisition deferred"),
                    }
                }
            }
        }
        if let Some(Ok(Some(row))) = taking.next().await {
            let _ = store::defer(&db,&row,DateTime::now()).await;
        }
        while jobs.next().await.is_some(){}
    });
}

async fn process(
    state: &AppState,
    db: &Database,
    row: Job,
    mut wake: broadcast::Receiver<()>,
) -> Option<tokio::time::Instant> {
    let watch = async {
        let mut renew = tokio::time::interval(Duration::from_secs(limits::LOCAL_RENEW_SECONDS));
        renew.tick().await;
        let mut checked = row.stop_check.clone();
        loop {
            let result = tokio::select! {
                _=renew.tick()=>store::renew(db,&row).await,
                _=wake.recv()=>store::check(db,&row).await,
            };
            let Ok(latest) = result else { break };
            if latest.stop_check != checked {
                let Ok(access) = Access::connect(state, &row).await else {
                    break;
                };
                if !matches!(access.stopped().await, Ok(false)) {
                    break;
                }
                checked = latest.stop_check;
            }
        }
    };
    // Only the side-effect-free model call is cancelable. A lease,
    // admission or conditional write in flight always runs to completion.
    let lost = Notify::new();
    let mut attempt = Box::pin(drive(state, db, &row, &lost));
    let outcome = tokio::select! {
        () = watch => {
            lost.notify_one();
            attempt.await
        }
        result = &mut attempt => result,
    };
    let at = match outcome {
        Ok(at) => at?,
        Err(_) if !row.owner_kind.is_person() => {
            let attempt = row.provider_attempt.unwrap_or(0).saturating_add(1);
            let delay = super::credit::delay(Some(attempt));
            let at = DateTime::from_chrono(Utc::now() + chrono::TimeDelta::from_std(delay).ok()?);
            store::defer_publication(db, &row, at, attempt).await.ok()?;
            at
        }
        Err(_) => {
            tracing::warn!(stage = "answer", "Workspace answer deferred");
            let at = DateTime::from_chrono(Utc::now() + chrono::TimeDelta::seconds(3));
            let _ = store::defer(db, &row, at).await;
            at
        }
    };
    Some(tokio::time::Instant::now() + (at.to_chrono() - Utc::now()).to_std().unwrap_or_default())
}

async fn drive(
    state: &AppState,
    db: &Database,
    row: &Job,
    lost: &Notify,
) -> AppResult<Option<DateTime>> {
    if !state.encryption_keys.contextual_record_writes()
        || !registration::capability_ready(db, ANSWERS_READINESS).await?
        || state.shutdown.is_draining()
    {
        let at = if state.shutdown.is_draining() {
            DateTime::now()
        } else {
            DateTime::from_chrono(Utc::now() + chrono::TimeDelta::seconds(15))
        };
        store::defer(db, row, at).await?;
        return Ok(None);
    }
    if let Some(next) = store::still_waiting(db, row).await? {
        return Ok(Some(next));
    }
    let access = Access::connect(state, row).await?;
    let Some(ask) = access.read_open(row, row.phase == "sending").await? else {
        store::end(db, row).await?;
        return Ok(None);
    };
    if access.stopped().await? {
        return store::wait_for_resume(db, row).await;
    }
    if row.phase == "sending" {
        return publish(state, db, row, &access, ask.spend_reporter.is_some()).await;
    }
    if matches!(ask.body, AskBody::Unknown) {
        // W22. Pass on the exact revision without a model, slot or meter.
        let stored = store::save(state, db, row, &Reply::new(Err(Reason::Other), None)).await?;
        return publish(state, db, &stored, &access, false).await;
    }
    let Some(at) = ask.escalates_at else {
        return Err(invalid());
    };
    let mut deadline =
        DateTime::from_millis(at.0.as_millisecond() - limits::SAFETY_SECONDS as i64 * 1000);
    if !row.refused_routes.is_empty()
        && let Some(original) = row.deadline
    {
        deadline = original.min(deadline);
    }
    let mut current = row.clone();
    let profile = access.profile(db, row, false).await?;
    let retry = row.credit_wait && row.credit_reason.as_deref() == Some("provider_retry");
    if retry && deadline <= DateTime::now() {
        // Let the service own escalation. An outage is never an answer or a pass.
        store::end(db, row).await?;
        return Ok(None);
    }
    let plan = match profile {
        None => Err(Reason::Stopped),
        Some(_) if row.credit_wait && deadline <= DateTime::now() => Err(Reason::NoCredit),
        Some(_) if deadline <= DateTime::now() => Err(Reason::Timeout),
        Some(_) if row.credit_wait && !store::funded(&state.billing, db, row).await? => {
            if let Some(at) = store::wait_for_credit(db, row, deadline).await? {
                return Ok(Some(at));
            }
            Err(Reason::NoCredit)
        }
        Some(_) if attempts(row) >= limits::ANSWER_ATTEMPTS && row.refused_routes.is_empty() => {
            Err(Reason::Other)
        }
        Some((profile, workspace)) => {
            context::load(db, row, &access, &ask, &profile, &workspace, deadline).await
        }
    };
    let decision = match plan {
        Ok(context::Plan::Direct(agent)) => {
            // Direct choices skip admission, which normally saves the deadline.
            current.deadline = Some(deadline);
            Ok(Answer::Routing {
                assignee: Assignee::Agent(agent),
                note: String::new(),
            })
        }
        // A fresh roster can still yield a direct answer without another paid turn.
        Ok(context::Plan::Turn(_)) if attempts(row) >= limits::ANSWER_ATTEMPTS => {
            Err(Reason::CannotJudge)
        }
        Ok(context::Plan::Turn(input)) => {
            if access.open(row).await?.is_none() {
                store::end(db, row).await?;
                return Ok(None);
            }
            if access.stopped().await? {
                return store::wait_for_resume(db, row).await;
            }
            match store::admit(db, row, input.root.as_deref(), deadline).await? {
                store::Admission::Admitted(admitted) => {
                    current = *admitted;
                    if access.stopped().await? {
                        return store::wait_for_resume(db, &current).await;
                    }
                    store::unchanged(db, &current).await?;
                    let payer = match super::organization::Payer::question(db, &current).await {
                        Ok(proof) => proof,
                        Err(_) => return store::retry_admission(db, &current).await,
                    };
                    // Evidence collection and admission can outlive a reassignment.
                    // Check the exact ask and the agent together at the turn boundary.
                    let (open, active) = match tokio::try_join!(
                        access.open(&current),
                        access.profile(db, &current, false)
                    ) {
                        Err(_) if !current.owner_kind.is_person() => {
                            return store::retry_admission(db, &current).await;
                        }
                        result => result?,
                    };
                    if open.is_none() {
                        store::end(db, &current).await?;
                        return Ok(None);
                    }
                    if active.is_none() {
                        Err(Reason::Stopped)
                    } else {
                        store::unchanged(db, &current).await?;
                        tokio::select! {
                            biased;
                            () = lost.notified() => return store::wait_for_resume(db,&current).await,
                            result = Box::pin(turn::decide(state, &current, &input,payer)) => result,
                        }
                    }
                }
                store::Admission::Wait(next) => return Ok(Some(next)),
                store::Admission::Pass(reason) => Err(reason),
            }
        }
        Err(reason) => Err(reason),
    };
    if let Err(Reason::InvalidApproval(issue)) = decision
        && attempts(&current) < limits::ANSWER_ATTEMPTS
    {
        current.approval_issue = Some(issue);
        return store::requeue(db, &current, DateTime::now()).await;
    }
    let mut decision = decision;
    if current.phase == store::ORG_ANSWER && decision.is_err() {
        current = store::check(db, &current).await?;
        if current.credit_wait {
            if let Some(at) = store::wait_for_credit(db, &current, deadline).await? {
                return Ok(Some(at));
            }
            decision = Err(Reason::NoCredit);
        }
    }
    // Persist the generated decision before collecting usage. A meter
    // outage must retry publication without starting another model call.
    let external = ask.spend_reporter.is_some();
    let stored = if current.phase == store::ORG_ANSWER {
        let reply = Reply::new(decision, None);
        let mut retries = 0;
        loop {
            match store::seal(state, db, &current, &reply, true).await {
                Ok(row) => break row,
                Err(_) if retries < 2 => {
                    retries += 1;
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(e) => return Err(e),
            }
        }
    } else {
        let usage = worker::answer_usage(db, &current, external).await?;
        store::save(state, db, &current, &Reply::new(decision, usage)).await?
    };
    publish(state, db, &stored, &access, external).await
}

async fn publish(
    state: &AppState,
    db: &Database,
    row: &Job,
    access: &Access,
    external: bool,
) -> AppResult<Option<DateTime>> {
    let mut reply = store::open(state, row).await?;
    let invalid_approval = matches!(&reply.decision,
        Ok(Answer::Review { verdict: Verdict::Approve, feedback })
            if turn::approval_issue(feedback).is_some());
    if invalid_approval {
        reply = Reply::new(Err(Reason::CannotJudge), reply.usage);
    }
    if row.pending_meter {
        reply.usage = worker::answer_usage(db, row, external).await?;
    }
    if row.pending_meter || invalid_approval {
        store::save(state, db, row, &reply).await?;
    }
    // A pass has its own key. Commit it before dispatch, so losing access or
    // a definitive refusal can never revive the old answer on recovery.
    loop {
        let profile = if reply.decision.is_ok() {
            access.profile(db, row, true).await?
        } else {
            None
        };
        let Some(ask) = access.read_open(row, reply.decision.is_ok()).await? else {
            break;
        };
        let moved = matches!(ask.to, Party::Member(_));
        let allowed = reply.decision.is_err()
            || profile.is_some_and(|(agent, _)| {
                moved || (agent.enabled && agent.state == AgentState::Active)
            });
        if !allowed && moved {
            break;
        }
        // An older worker would ignore the exclusions and reuse the original key.
        let reroute = match (&ask.body, &reply.decision) {
            (AskBody::Routing { .. }, Ok(Answer::Routing { assignee, .. }))
                if allowed
                    && !moved
                    && row.refused_routes.len() < MAX_ROUTING_RETRIES
                    && registration::capability_ready(db, super::ROUTING_RETRY_READINESS)
                        .await? =>
            {
                Some(assignee.clone())
            }
            _ => None,
        };
        if access.stopped().await? {
            return store::wait_for_resume(db, row).await;
        }
        store::unchanged(db, row).await?;
        let usage = reply.usage;
        let reason = if allowed {
            match remote::send(access, row, reply).await? {
                remote::Outcome::Done => break,
                remote::Outcome::Stopped => return store::wait_for_resume(db, row).await,
                remote::Outcome::Refused => {
                    if let Some(target) = reroute {
                        return store::reroute(db, row, target).await;
                    }
                    Reason::CannotJudge
                }
                remote::Outcome::Retry(delay) => {
                    tracing::warn!(stage = "publish", "Workspace answer deferred");
                    let at = DateTime::from_chrono(
                        Utc::now() + chrono::TimeDelta::from_std(delay).map_err(|_| invalid())?,
                    );
                    store::defer(db, row, at).await?;
                    return Ok(Some(at));
                }
            }
        } else {
            Reason::Stopped
        };
        reply = Reply::new(Err(reason), usage);
        store::save(state, db, row, &reply).await?;
    }
    store::end(db, row).await?;
    Ok(None)
}

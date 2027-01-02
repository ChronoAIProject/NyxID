use super::*;
use crate::services::assistant_team_service::workspace_credential;
use futures::TryStreamExt;
use guild_client::contract::runtime::{Agent, AgentState};
use tokio::time::Instant;

// The first admission freezes the name. Only a freshly checked share
// authorizes a new disclosure. Retries replay the same submission.
async fn report_model(db: &Database, row: &Run, share: Option<&Share>) -> Option<String> {
    if row.model_label.is_some()
        && share.is_some_and(|s| s.show_model)
        && registration::capability_ready(db, super::super::CARD_READINESS)
            .await
            .unwrap_or(false)
    {
        row.model_label.clone()
    } else {
        None
    }
}

pub(super) fn agent(row: &Run, directory: &Directory) -> AppResult<Client> {
    Ok(directory
        .client
        .as_agent(&AgentId::try_from(row.remote_id.clone()).map_err(|_| invalid())?))
}

pub(in crate::services::guild) fn held(row: &Run) -> AppResult<Held> {
    Ok(Held {
        workspace_id: WorkspaceId::try_from(row.workspace_id.clone()).map_err(|_| invalid())?,
        run_id: RunId::try_from(row.run_id.clone().ok_or_else(invalid)?).map_err(|_| invalid())?,
        fence: Fence(
            row.fence
                .ok_or_else(invalid)?
                .try_into()
                .map_err(|_| invalid())?,
        ),
    })
}

pub(super) enum Eligibility {
    Ready,
    Stopped,
    Ineligible,
}

pub(super) async fn eligible(
    db: &Database,
    row: &Run,
    directory: &Directory,
) -> AppResult<Eligibility> {
    eligible_if(db, row, directory, |_| true).await
}

pub(super) async fn eligible_if(
    db: &Database,
    row: &Run,
    directory: &Directory,
    accepts: impl FnOnce(&guild_client::contract::org::Workspace) -> bool,
) -> AppResult<Eligibility> {
    Ok(checked(db, row, directory, accepts).await?.0)
}

/// For an offer, also whether the agent may take it beside its other goals. A
/// registration that still says one goal refuses a second one.
pub(super) async fn eligible_offer(
    db: &Database,
    row: &Run,
    directory: &Directory,
) -> AppResult<(Eligibility, bool)> {
    let (eligible, goals) = checked(db, row, directory, |_| true).await?;
    let fits = goals != limits::TURNS_PER_AGENT || !store::leads_another(db, row).await?;
    Ok((eligible, fits))
}

async fn checked(
    db: &Database,
    row: &Run,
    directory: &Directory,
    accepts: impl FnOnce(&guild_client::contract::org::Workspace) -> bool,
) -> AppResult<(Eligibility, u32)> {
    let workspace = WorkspaceId::try_from(row.workspace_id.clone()).map_err(|_| invalid())?;
    let Some(binding) = directory
        .binding(workspace.clone(), &row.user_id, row.owner_kind)
        .await
        .map_err(|_| invalid())?
        .filter(|b| b.publish)
    else {
        return Ok((Eligibility::Ineligible, 0));
    };
    if binding.stopped {
        return Ok((Eligibility::Stopped, 0));
    }
    if !accepts(&binding.info) {
        return Ok((Eligibility::Ineligible, 0));
    }
    let id = AgentId::try_from(row.remote_id.clone()).map_err(|_| invalid())?;
    let a = directory
        .client
        .get_agent(&workspace, &id, &Default::default())
        .await
        .map_err(|e| {
            directory.rejected(&e);
            invalid()
        })?;
    let eligible = if a.id == id
        && a.runtime_id.as_str() == row.runtime_id
        && a.external_id == row.agent_id
        && a.enabled
        && a.state == AgentState::Active
        && a.owner == binding.owner
        && limits::accepts_open_goals(a.max_concurrent_runs)
        && store::share(db, row).await?.is_some_and(|s| {
            binding.matches(&s) && a.access == super::super::assignment::remote(s.access)
        }) {
        Eligibility::Ready
    } else {
        Eligibility::Ineligible
    };
    Ok((eligible, a.max_concurrent_runs))
}

fn matches_run(row: &Run, run: &guild_client::contract::work::Run) -> bool {
    run.work_item_id.as_str() == row.item
        && run
            .runtime_id
            .as_ref()
            .is_some_and(|r| r.as_str() == row.runtime_id)
        && matches!(&run.holder,Party::Agent(a) if a.as_str()==row.remote_id)
        && run.state == RunState::Active
        && run.fence.0 > 0
        && run.fence.0 <= 9_007_199_254_740_991
        && run
            .lease_expires_at
            .is_some_and(|at| at.0.as_second() > Utc::now().timestamp())
        && run.accepts_guidance
}

pub(super) fn delay(directory: &Directory, e: &guild_client::Error) -> Option<Duration> {
    directory.retry_after(e).map(|after| {
        after.saturating_add(Duration::from_millis(
            2000 + u64::from(rand::random::<u16>() % 1000),
        ))
    })
}
fn too_old(row: &Run) -> bool {
    row.sent_at.is_none_or(|at| {
        Utc::now() - at.to_chrono()
            >= chrono::TimeDelta::days(limits::REPLAY_DAYS) - chrono::TimeDelta::minutes(1)
    })
}

pub(super) async fn claim(
    state: &AppState,
    db: &Database,
    row: &Run,
    directory: &Directory,
) -> AppResult<Option<Run>> {
    if too_old(row) {
        end(db, row, "claim_unknown").await?;
        return Ok(None);
    }
    let ws = WorkspaceId::try_from(row.workspace_id.clone()).map_err(|_| invalid())?;
    let item = WorkItemId::try_from(row.item.clone()).map_err(|_| invalid())?;
    let request = Claim {
        lease_seconds: Some(limits::LEASE_SECONDS),
        accepts_guidance: true,
    };
    if store::share(db, row).await?.is_none()
        || jobs(db).find_one(store::local(row)).await?.is_none()
    {
        return Err(invalid());
    }
    let Some(_claim) = state.shutdown.background() else {
        defer(db, row, Duration::ZERO).await?;
        return Ok(None);
    };
    // The kit accepts precisely 201, including on same-key recovery.
    let briefing = match agent(row, directory)?
        .claim_work_item(&ws, &item, &request, &row.id)
        .await
    {
        Ok(b) => b,
        Err(error) => {
            if let Some(wait) = delay(directory, &error) {
                defer(db, row, wait).await?
            } else {
                // A stop can race the eligibility check. The receiver
                // reoffers the item with the same checkpoint on resume.
                if !super::super::directory::stopped_conflict(&error) {
                    authorization::claim_refused(db, row).await?;
                }
                end(db, row, "claim_refused").await?
            }
            return Ok(None);
        }
    };
    let w = &briefing.work_item;
    let r = &briefing.run;
    if !matches_run(row, r)
        || w.id != item
        || w.workspace_id != ws
        || w.root_id.as_str() != row.root
        || w.run_id.as_ref() != Some(&r.id)
        || w.fence != Some(r.fence)
    {
        end(db, row, "invalid_claim").await?;
        return Ok(None);
    }
    let earlier = usage::earlier(db, row, &briefing).await?;
    let live_messages = requester::live(db).await?;
    let peers: Vec<_> = briefing
        .peers
        .iter()
        .take(limits::CONTACTS)
        .map(|peer| {
            let agent = match &peer.assignee {
                Some(guild_client::contract::common::Assignee::Agent(id)) => Some(id.to_string()),
                _ => None,
            };
            (peer.work_item_id.to_string(), agent)
        })
        .collect();
    let mut input = input::briefing(&briefing);
    input.owner_requested_at = requester::create::owner_request_time(db, row, w).await?;
    let sealed = store::seal(state, row, "briefing", &input).await?;
    let initial = row.sent_at.ok_or_else(invalid)?.to_chrono()
        + chrono::TimeDelta::seconds(lease_window() as i64);
    Ok(Some(
        change(
            db,
            row,
            doc! {"phase":"held","run_id":r.id.as_str(),"fence":r.fence.0 as i64,
            "checkpoint":briefing.continuation.as_deref().and_then(|s|uuid::Uuid::parse_str(s).ok()).map(|id|id.to_string()),
            "external_spend_reporter":r.spend_reporter.is_some(),
            "earlier_usage":bson::to_bson(&earlier).map_err(|_|invalid())?,
            "live_messages":live_messages,"peers":bson::to_bson(&peers).map_err(|_|invalid())?,
            "expects_values":!w.expected_values.is_empty(),
            "creator_hash":input::creator_hash(&w.created_by),
            "originator_hash":super::super::routing::digest(w.originator.as_str()),
            "comment_topic":comments::topic(w),
            "parent_hash":w.parent_id.as_ref().map(|id|super::super::routing::digest(id.as_str())),
            "sealed":sealed,"remote_until":DateTime::from_chrono(initial)},
        )
        .await?,
    ))
}

fn lease_window() -> u64 {
    u64::from(limits::LEASE_SECONDS) - limits::SAFETY_SECONDS
}

#[derive(Clone)]
pub(super) struct Session {
    pub client: Client,
    pub directory: Directory,
    pub held: Held,
    pub next: Instant,
    pub cutoff: Instant,
}
pub(in crate::services::guild) fn ends(error: &guild_client::Error) -> bool {
    error.ends_run()
        || error
            .status()
            .is_some_and(|status| matches!(status.as_u16(), 403 | 404))
}

const AGENT_STOPPED: &str = "agent_stopped";

async fn current_agent(row: &Run, directory: &Directory) -> AppResult<Option<Agent>> {
    let id = AgentId::try_from(row.remote_id.clone()).map_err(|_| invalid())?;
    match directory
        .client
        .get_agent(&held(row)?.workspace_id, &id, &Default::default())
        .await
    {
        Ok(a)
            if a.id == id
                && a.external_id == row.agent_id
                && a.runtime_id.as_str() == row.runtime_id =>
        {
            Ok(Some(a))
        }
        Err(e) if !ends(&e) => {
            directory.rejected(&e);
            Err(AppError::Internal(
                "Workspace agent status unavailable".into(),
            ))
        }
        _ => Ok(None),
    }
}

// A heartbeat keeps the claim alive even after the agent stops taking
// work. A fresh model turn (including a continuation) is a separate decision.
pub(in crate::services::guild) async fn start_allowed(
    db: &Database,
    row: &Run,
    directory: &Directory,
) -> AppResult<bool> {
    let reason = match current_agent(row, directory).await? {
        Some(a) if a.enabled && a.state == AgentState::Active => return Ok(true),
        Some(a) if matches!(a.state, AgentState::Active | AgentState::Paused) => {
            // Keep the held parent and its receipts, including a switch
            // between gathering the results and admitting the next turn.
            if row.phase == "settled" && row.has_children {
                return Ok(false);
            }
            AGENT_STOPPED
        }
        _ => "access_lost",
    };
    turn::latch(db, row, reason).await?;
    Ok(false)
}

// Only the sealed finish needs the display name. A failed label read
// cannot change the reason or prevent release of the claim.
async fn stopped_message(state: &AppState, row: &Run, pause: bool) -> String {
    let agent = match Directory::connect(state).await {
        Ok(directory) => current_agent(row, &directory).await.ok().flatten(),
        Err(_) => None,
    };
    let name = agent
        .and_then(|a| super::super::owners::plain(&a.name))
        .unwrap_or_else(|| "This agent".into());
    let next = if pause {
        "When it is switched on again, check what happened, then resume the work."
    } else {
        "The work goes on when it is switched on again."
    };
    format!("{name} is paused or switched off. {next}")
}

pub(super) enum Renewal {
    Active(Box<Session>),
    Retry(Duration),
    Lost,
}

impl Session {
    pub async fn resume(state: &AppState, db: &Database, row: &Run) -> AppResult<Option<Self>> {
        match Self::beat(state, db, row).await? {
            Renewal::Active(session) => return Ok(Some(*session)),
            Renewal::Lost => turn::lost(db, row).await?,
            Renewal::Retry(delay) => defer(db, row, delay).await?,
        }
        Ok(None)
    }

    // Independent of model start, message retrieval and steering. Temporary
    // failures preserve this worker epoch until the last confirmed W9 cutoff.
    pub async fn maintain(
        state: &AppState,
        db: &Database,
        row: &Run,
        current: tokio::sync::watch::Sender<Session>,
    ) -> AppResult<()> {
        loop {
            let (next, cutoff) = {
                let session = current.borrow();
                (session.next, session.cutoff)
            };
            let renew = async {
                tokio::time::sleep_until(next).await;
                loop {
                    let latest = store::owned(db, row).await?;
                    if latest.phase == "finishing" {
                        return std::future::pending().await;
                    }
                    if store::revoked(db, &latest).await? {
                        return Ok(Renewal::Lost);
                    }
                    match Self::beat(state, db, &latest).await? {
                        Renewal::Retry(wait) => tokio::time::sleep(wait).await,
                        result => return Ok::<_, AppError>(result),
                    }
                }
            };
            match tokio::time::timeout_at(cutoff, Box::pin(renew)).await {
                Ok(Ok(Renewal::Active(session))) => {
                    current.send_replace(*session);
                }
                result => {
                    let latest = store::owned(db, row).await?;
                    if latest.phase == "finishing" {
                        return std::future::pending().await;
                    }
                    if matches!(result, Ok(Ok(Renewal::Lost))) {
                        return turn::lost(db, &latest).await;
                    }
                    return turn::freeze(db, &latest).await;
                }
            }
        }
    }

    pub(super) async fn beat(state: &AppState, db: &Database, row: &Run) -> AppResult<Renewal> {
        let Ok(directory) = Directory::connect(state).await else {
            return Ok(Renewal::Retry(Duration::from_secs(5)));
        };
        let client = agent(row, &directory)?;
        let held = held(row)?;
        let mut body = Heartbeat {
            model: None,
            lease_seconds: Some(limits::LEASE_SECONDS),
            progress: None,
            percent: None,
            usage: usage::snapshot(db, row).await?,
            continuation: None,
        };
        let sent = Instant::now();
        // Database time is sampled BEFORE the call. A slow response cannot
        // extend authorization on this process or on another replica.
        let mut filter = store::lease(row);
        filter.insert("revoked", doc! {"$ne":true});
        if jobs(db)
            .update_one(filter, doc! {"$currentDate":{"heartbeat_sent":true}})
            .await?
            .matched_count
            != 1
        {
            return Err(invalid());
        }
        if row.model_label.is_some() {
            body.model = report_model(db, row, store::share(db, row).await?.as_ref()).await;
        }
        match client.heartbeat_run(&held, &body).await {
            Ok(run)
                if matches_run(row, &run) && run.id == held.run_id && run.fence == held.fence =>
            {
                let lease = lease_window().min(
                    (run.lease_expires_at.unwrap().0.as_second() - Utc::now().timestamp()).max(0)
                        as u64,
                );
                let until = sent + Duration::from_secs(lease);
                if until <= Instant::now() {
                    return Ok(Renewal::Retry(Duration::from_secs(1)));
                }
                let result = jobs(db)
                    .update_one(
                        store::lease(row),
                        vec![doc! {"$set":{
                        "remote_until":{"$add":["$heartbeat_sent",lease as i64*1000]}}}],
                    )
                    .await?;
                if result.matched_count != 1 {
                    return Err(invalid());
                }
                Ok(Renewal::Active(Box::new(Self {
                    client,
                    directory,
                    held,
                    next: sent
                        + Duration::from_secs(limits::HEARTBEAT_SECONDS)
                            .min(Duration::from_secs(lease / 2)),
                    cutoff: until,
                })))
            }
            Err(error) if !ends(&error) => Ok(Renewal::Retry(
                delay(&directory, &error).unwrap_or(Duration::from_secs(5)),
            )),
            _ => Ok(Renewal::Lost),
        }
    }
}

/// End local generation before the final metered heartbeat. A concurrent
/// resume can leave the lease active, so use ordinary interrupted-run
/// recovery in that case. Never fabricate a revocation from a notice.
pub(super) async fn stop(state: &AppState, db: &Database, row: &Run) -> AppResult<()> {
    if row.phase == "running" {
        if row.reason.is_none() {
            turn::latch(db, row, "turn_lost").await?;
        }
        turn::stop(db, row).await?;
    }
    let latest = store::owned(db, row).await?;
    if Session::resume(state, db, &latest).await?.is_some() {
        defer(db, &latest, Duration::ZERO).await?;
    }
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
enum Finish {
    Submit(Submit),
    Fail(Fail),
    Release(Release),
    Pause(Pause),
}

const FIELDS: &str = "The agent could not provide the requested result fields.";
const CONFIRM: &str = "This work needed confirmation. The action was not taken.";
const TIMEOUT: &str = "This work reached its time limit.";
const DELIVERY: &str = "The organization agent could not deliver its result within 24 hours. Check the agent’s settings before starting again.";
const TOO_LONG: &str = "The result was longer than 20,000 characters, also after a second try.";
const CREDENTIAL: &str =
    "The result contained something that looks like a password or key, so it was not passed on.";
const MODEL: &str = "The model could not finish its response.";
const STOPPED: &str = "The agent was stopped before it finished the work.";
const DISCONNECTED: &str = "The connection was lost before the agent finished responding.";
const EMPTY: &str = "The agent returned an empty result.";
const QUESTION: &str = "The agent could not ask the person who gave the goal.";
const INPUT: &str = "The agent could not read the workspace input.";
const CHILD: &str = "The agent could not read the results of the delegated work.";
const UNSAFE: &str = "This work could not be completed safely.";

// Only translate the fixed worker copy. An agent can also supply its own reason.
pub(in crate::services::guild) fn failure_text(
    message: &str,
    language: crate::models::nyxbot_channel::NoticeLanguage,
) -> &str {
    use crate::models::nyxbot_channel::NoticeLanguage::*;
    match (message, language) {
        (FIELDS, Simplified) => "智能体未能提供所需的结果字段。请检查字段要求后再试。",
        (FIELDS, Traditional) => "代理程式未能提供所需的結果欄位。請檢查欄位要求後再試。",
        (CONFIRM, Simplified) => "这项工作需要确认，操作未执行。请查看工作详情后重新开始。",
        (CONFIRM, Traditional) => "這項工作需要確認，操作未執行。請查看工作詳情後重新開始。",
        (TIMEOUT, Simplified) => "这项工作已达到时间上限。请检查进度后再试。",
        (TIMEOUT, Traditional) => "這項工作已達到時間上限。請檢查進度後再試。",
        (DELIVERY, Simplified) => {
            "组织智能体未能在 24 小时内提交结果。请检查智能体设置，然后重新启动工作。"
        }
        (DELIVERY, Traditional) => {
            "組織代理程式未能在 24 小時內提交結果。請檢查代理程式設定，然後重新啟動工作。"
        }
        (TOO_LONG, Simplified) => "第二次尝试后，结果仍超过 20,000 个字符。",
        (TOO_LONG, Traditional) => "第二次嘗試後，結果仍超過 20,000 個字元。",
        (CREDENTIAL, Simplified) => "结果中含有疑似密码或密钥的内容，因此未转交。",
        (CREDENTIAL, Traditional) => "結果中含有疑似密碼或金鑰的內容，因此未轉交。",
        (MODEL, Simplified) => "模型未能完成回复。",
        (MODEL, Traditional) => "模型未能完成回覆。",
        (STOPPED, Simplified) => "智能体在完成工作前被停止。",
        (STOPPED, Traditional) => "代理程式在完成工作前被停止。",
        (DISCONNECTED, Simplified) => "智能体尚未完成回复，连接就中断了。",
        (DISCONNECTED, Traditional) => "代理程式尚未完成回覆，連線就中斷了。",
        (EMPTY, Simplified) => "智能体返回了空结果。",
        (EMPTY, Traditional) => "代理程式傳回了空白結果。",
        (QUESTION, Simplified) => "智能体无法向提出目标的人提问。",
        (QUESTION, Traditional) => "代理程式無法向提出目標的人提問。",
        (INPUT, Simplified) => "智能体未能读取工作区输入。",
        (INPUT, Traditional) => "代理程式未能讀取工作區輸入。",
        (CHILD, Simplified) => "智能体未能读取委派工作的结果。",
        (CHILD, Traditional) => "代理程式未能讀取委派工作的結果。",
        (UNSAFE, Simplified) => "无法安全完成这项工作。请检查工作要求和智能体权限后再试。",
        (UNSAFE, Traditional) => "無法安全完成這項工作。請檢查工作要求和代理程式權限後再試。",
        _ => message,
    }
}

fn turn_failure(reply: Option<&engine::PostTurnReply>) -> &'static str {
    let Some(reply) = reply else { return UNSAFE };
    match reply.status.as_str() {
        "completed" => return EMPTY,
        "cancelled" => return STOPPED,
        _ => {}
    }
    match reply.error_code.as_deref() {
        Some("cancelled") => STOPPED,
        Some(
            "turn_lost"
            | "invalid_stream"
            | "model_interrupted"
            | "model_connection_lost"
            | "connection_lost",
        ) => DISCONNECTED,
        Some("first_byte_timeout" | "idle_timeout" | "turn_timeout" | "queue_timeout") => TIMEOUT,
        Some(
            "assistant_unavailable"
            | "model_silent"
            | "model_unavailable"
            | "model_not_configured"
            | "turn_failed"
            | "upstream_error",
        ) => MODEL,
        _ => UNSAFE,
    }
}

fn failure(code: &str, message: &str, usage: Option<Usage>, retryable: bool) -> Finish {
    Finish::Fail(Fail {
        failure: Failure {
            code: code.into(),
            message: message.into(),
        },
        retryable,
        usage,
    })
}

/// An explicit result protocol. Never infer success or failure from prose.
pub(super) fn blocked(text: &str) -> Option<String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Blocked {
        nyxid_work: String,
        reason: String,
    }
    let body = values::unfence(text);
    if !body.starts_with('{') {
        return None;
    }
    let object: serde_json::Value = serde_json::from_str(body).ok()?;
    object.get("nyxid_work")?;
    // Reparse strictly so duplicate keys also fail closed.
    Some(match serde_json::from_str::<Blocked>(body) {
        Ok(result)
            if result.nyxid_work == "blocked"
                && !result.reason.trim().is_empty()
                && result.reason.chars().count() <= 500
                && workspace_credential(&result.reason).is_none() =>
        {
            result.reason
        }
        _ => UNSAFE.into(),
    })
}

fn completed(
    text: String,
    row: &Run,
    usage: Option<Usage>,
) -> Result<Finish, values::Problem<'static>> {
    if let Some(kind) = values::credential(&text) {
        return Err(values::Problem::Credential(kind));
    }
    if let Some(reason) = blocked(&text) {
        return Ok(failure("cannot_complete", &reason, usage, false));
    }
    let result = if row.expects_values {
        values::submission(&text)?
    } else {
        values::check_length(&text)?;
        Submission {
            summary: text,
            output: None,
        }
    };
    Ok(Finish::Submit(Submit {
        result,
        artifacts: vec![],
        model: None,
        usage,
        continuation: None,
    }))
}

pub(super) async fn settle(
    state: &AppState,
    db: &Database,
    row: &Run,
    reason: Option<&str>,
) -> AppResult<()> {
    if let Some(reason) = reason {
        turn::latch(db, row, reason).await?
    }
    let current;
    let row = if reason == Some(authorization::WAIT) || reason.is_none() {
        turn::stop(db, row).await?;
        // Settlement can advance running to settled while we stop.
        current = store::owned(db, row).await?;
        &current
    } else {
        turn::cleanup(db, row).await?;
        row
    };
    if reason.is_none() && row.has_children {
        // A return won after settlement. Hand the updated wait back to the keeper.
        return defer(db, row, Duration::ZERO).await;
    }
    if reason == Some(authorization::WAIT) {
        service_jobs::require_support(db, row).await?;
    }
    let usage = usage::snapshot(db, row).await?;
    let stop = match reason {
        Some("turn_lost" | "shutdown" | "access_lost" | AGENT_STOPPED)
            if row.admitted_at.is_some() =>
        {
            recovery::guarded(db, row).await?
        }
        Some(authorization::WAIT) if row.credit_reason.as_deref() == Some("publication") => {
            let mut filter = store::local(row);
            filter.insert(
                "actions_settled_for",
                row.turn_id.as_deref().ok_or_else(invalid)?,
            );
            if jobs(db).find_one(filter).await?.is_some() {
                None
            } else {
                recovery::guarded(db, row).await?
            }
        }
        Some(recovery::ACTIONS) => Some(recovery::ACTIONS),
        Some(recovery::LIMIT) => Some(recovery::LIMIT),
        _ => None,
    };
    let mut question_id = None;
    let mut intent = if let Some(stop) = stop {
        recovery::require_ready(db).await?;
        // Permanent failure would close the item. Only the person can
        // authorize a fresh attempt here. This runtime never sends Resume.
        let message = if reason == Some(AGENT_STOPPED) {
            stopped_message(state, row, true).await
        } else if stop == recovery::ACTIONS {
            "This work was interrupted after it started taking actions. Check what happened, then resume the work to start it again.".into()
        } else {
            "This work was interrupted too many times. Resume the work to start it again.".into()
        };
        Finish::Pause(Pause {
            until: WaitFor::Authorization {
                reason: message,
                url: None,
            },
            continuation: None,
            usage,
        })
    } else {
        match reason {
            Some("shutdown" | "capacity" | "turn_lost" | "access_lost" | AGENT_STOPPED) => {
                Finish::Release(Release {
                    reason: if reason == Some(AGENT_STOPPED) {
                        stopped_message(state, row, false).await
                    } else {
                        "Worker unavailable".into()
                    },
                    counts: false,
                    continuation: None,
                    usage,
                })
            }
            Some(authorization::WAIT) if row.question_pending => {
                match Box::pin(question::send(state, db, row)).await? {
                    question::Dispatch::Sent(id) => {
                        question_id = Some(id.to_string());
                        Finish::Pause(Pause {
                            until: WaitFor::Asks { ask_ids: vec![id] },
                            continuation: Some(row.id.clone()),
                            usage,
                        })
                    }
                    question::Dispatch::Refused => {
                        failure("cannot_complete", QUESTION, usage, false)
                    }
                    question::Dispatch::Deferred => return Ok(()),
                }
            }
            Some(authorization::WAIT) => Finish::Pause(authorization::pause(state, row, usage)?),
            Some(code) => {
                let message = match code {
                    "cannot_complete" => FIELDS,
                    "turn_failed" => MODEL,
                    "confirmation_required" => CONFIRM,
                    "timeout" => TIMEOUT,
                    "delivery_timeout" => DELIVERY,
                    "input_unavailable" => INPUT,
                    "child_unavailable" => CHILD,
                    _ => UNSAFE,
                };
                failure(code, message, usage, false)
            }
            None => {
                let result = engine::post_turn_reply(
                    db,
                    &row.user_id,
                    row.conversation_id.as_deref().ok_or_else(invalid)?,
                    row.turn_id.as_deref().ok_or_else(invalid)?,
                )
                .await?;
                match result {
                    Some(reply) if reply.status == "completed" && !reply.text.trim().is_empty() => {
                        let limit = values::correction_limit(row);
                        match completed(reply.text, row, usage) {
                            Ok(Finish::Fail(_)) if values::needs_tool_check(db, row).await? => {
                                return values::correct(state, db, row, values::Problem::Tools)
                                    .await;
                            }
                            Ok(finish) => finish,
                            Err(values::Problem::TooLong(_)) if row.value_attempt >= limit => {
                                failure("cannot_complete", TOO_LONG, usage, false)
                            }
                            Err(values::Problem::Credential(_)) if row.value_attempt >= limit => {
                                failure("cannot_complete", CREDENTIAL, usage, false)
                            }
                            Err(problem) => return values::correct(state, db, row, problem).await,
                        }
                    }
                    other => {
                        let retryable = recovery::guarded(db, row).await?.is_none();
                        failure(
                            "turn_failed",
                            turn_failure(other.as_ref()),
                            usage,
                            retryable,
                        )
                    }
                }
            }
        }
    };
    // Older replicas reconstruct the label at send time. Use their format
    // during overlap. Once activated, seal even an omitted label.
    let mut submit_fixed = false;
    if let Finish::Submit(submit) = &mut intent
        && registration::capability_ready(db, super::super::REPLAY_READINESS).await?
    {
        submit.model = report_model(db, row, store::share(db, row).await?.as_ref()).await;
        submit_fixed = true;
    }
    let sealed = store::seal(state, row, "finish", &intent).await?;
    let mut filter = store::local(row);
    filter.insert("revoked", doc! {"$ne":true});
    filter.insert("phase", &row.phase);
    if reason.is_none() {
        filter.extend(store::delivery(row));
        filter.extend(doc! {"has_children":{"$ne":true},"sealed":null,"turn_id":&row.turn_id});
    }
    let mut fields = doc! {"phase":"finishing","sealed":sealed,"submit_fixed":submit_fixed,"restart_pause":stop.is_some()};
    if row.question_pending {
        filter.insert("question_pending", true);
        fields.extend(doc! {"question_pending":false,"question_id":question_id});
    }
    let Some(stored) = jobs(db)
        .find_one_and_update(filter, doc! {"$set":fields})
        .return_document(mongodb::options::ReturnDocument::After)
        .await?
    else {
        if reason.is_none() && store::owned(db, row).await?.has_children {
            return defer(db, row, Duration::ZERO).await;
        }
        return Err(invalid());
    };
    send_finish(state, db, &stored, true).await
}

pub(super) async fn finish(state: &AppState, db: &Database, row: &Run) -> AppResult<()> {
    send_finish(state, db, row, false).await
}

// A sealed POST can be abandoned only before dispatch or on a definite
// refusal. Merge any restart that committed during the sealed interval.
async fn unseal(db: &Database, row: &Run, mut fields: Document) -> AppResult<Run> {
    let mut filter = store::local(row);
    filter.extend(doc! {"phase":"finishing","revoked":{"$ne":true},"reason":null});
    fields.extend(
        doc! {"phase":"settled","sealed":null,"parts_during_finish":"$$REMOVE",
        "has_children":{"$ifNull":["$parts_during_finish",false]},
        "parked":{"$cond":["$parts_during_finish","$_id","$parked"]}},
    );
    jobs(db)
        .find_one_and_update(filter, vec![doc! {"$set":fields}])
        .return_document(mongodb::options::ReturnDocument::After)
        .await?
        .ok_or_else(invalid)
}

async fn send_finish(state: &AppState, db: &Database, row: &Run, first: bool) -> AppResult<()> {
    // Only a repeated send depends on how long Guild keeps its first answer.
    if !first && too_old(row) {
        return end(db, row, "finish_unknown").await;
    }
    if store::revoked(db, row).await? {
        return turn::lost(db, row).await;
    }
    let mut action: Finish = store::open(state, row, "finish").await?;
    let directory = Directory::connect(state).await.map_err(|_| invalid())?;
    let client = agent(row, &directory)?;
    let held = held(row)?;
    let mut key = if row.finish_attempt == 0 {
        format!("finish-{}", row.id)
    } else {
        format!("finish-{}-{}", row.id, row.finish_attempt)
    };
    if jobs(db).find_one(store::local(row)).await?.is_none() {
        return Err(invalid());
    }
    if row.value_attempt > 0 {
        key.push_str(&format!("-values-{}", row.value_attempt));
    }
    let result = match &mut action {
        Finish::Submit(submit) => {
            let share = store::observed(db, row).await?;
            if share.is_none() && !store::pending(db, row).await? {
                return end(db, row, "authority_lost").await;
            }
            let organization = !row.owner_kind.is_person() && !row.has_children;
            if organization && delivery_expired(row) {
                return end(db, row, "finish_unknown").await;
            }
            let Some(share) = share.filter(|s| s.status == guild_share::Status::Active) else {
                if organization && first {
                    // Nothing was sent. Return the result to normal delivery.
                    let waiting = unseal(db, row, doc! {}).await?;
                    if waiting.has_children {
                        return defer(db, &waiting, Duration::ZERO).await;
                    }
                    return store::wait_to_deliver(db, &waiting).await;
                }
                // No background heartbeat on a sealed retry. Preserve the
                // original key and result across an uncertain submission.
                if !organization && expired(row).is_some() {
                    return end(db, row, "finish_unknown").await;
                }
                if let Some(session) = Session::resume(state, db, row).await? {
                    if organization {
                        return store::wait_to_deliver(db, row).await;
                    }
                    return defer(
                        db,
                        row,
                        limits::SYNC_SWEEP
                            .min(session.next.saturating_duration_since(Instant::now())),
                    )
                    .await;
                }
                return Ok(());
            };
            if !row.submit_fixed {
                submit.model = report_model(db, row, Some(&share)).await;
            } else if submit.model.is_some()
                && !registration::capability_ready(db, super::super::CARD_READINESS).await?
            {
                return defer(db, row, limits::SYNC_SWEEP).await;
            }
            client.submit_run(&held, submit, &key).await
        }
        Finish::Pause(pause) => {
            if row.question_id.is_some() {
                question::ready(db).await?;
            }
            client.pause_run(&held, pause, &key).await
        }
        Finish::Fail(fail) => client.fail_run(&held, fail, &key).await,
        Finish::Release(release) => client.release_run(&held, release, &key).await,
    };
    match result {
        Ok(work) if work.id.as_str() == row.item && work.workspace_id == held.workspace_id => {
            let reason = match &action {
                Finish::Submit(_) => "submitted",
                Finish::Release(_) => "released",
                Finish::Pause(_)
                    if !row.restart_pause && row.reason.as_deref() == Some(authorization::WAIT) =>
                {
                    let parked = if let Some(id) = &row.question_id {
                        question::paused(&work, id)
                    } else {
                        matches!(work.waiting_for, Some(WaitFor::Authorization { .. }))
                    };
                    if !parked {
                        return turn::lost(db, row).await;
                    }
                    return authorization::parked(db, row).await;
                }
                Finish::Pause(_) => "restart_required",
                // Keep the automatic repeat budget across a retryable failure.
                Finish::Fail(f) if f.retryable => "released",
                Finish::Fail(f) => &f.failure.code,
            };
            end(db, row, reason).await
        }
        Err(e) => {
            if super::super::directory::stopped_conflict(&e) && matches!(action, Finish::Pause(_)) {
                return stop(state, db, row).await;
            }
            if ends(&e) {
                return turn::lost(db, row).await;
            }
            if let Some(wait) = delay(&directory, &e) {
                return defer(db, row, wait).await;
            }
            if matches!(action, Finish::Submit(_))
                && let guild_client::Error::Refused(problem) = &e
                && problem.problem.code == guild_client::contract::error::ErrorCode::InvalidRequest
                && (row.expects_values
                    || problem
                        .problem
                        .errors
                        .iter()
                        .any(|e| e.field.starts_with("/result/output/values")))
            {
                return values::correct(
                    state,
                    db,
                    row,
                    values::Problem::Fields(&problem.problem.errors),
                )
                .await;
            }
            if matches!(action, Finish::Submit(_))
                && e.code() == Some(guild_client::contract::error::ErrorCode::OpenChildren)
            {
                // This key is definitively refused. Return to the held lease,
                // without restarting the model or repeating that submission.
                let mut fields = doc! {"open_children":null,"child_ends":[],"open_revisions":"$$REMOVE",
                "delivery_wait_at":null,"finish_attempt":i64::from(row.finish_attempt)+1,
                "deadline":{"$add":["$$NOW",limits::CHILD_WAIT.num_milliseconds()]}};
                if !row.owner_kind.is_person()
                    && registration::capability_ready(db, super::super::PART_REVISIONS_READINESS)
                        .await?
                {
                    fields.insert("delivery_deadline", store::delivery_deadline());
                }
                let refused = unseal(db, row, fields).await?;
                return defer(db, &refused, Duration::ZERO).await;
            }
            end(db, row, "finish_refused").await
        }
        _ => end(db, row, "finish_unknown").await,
    }
}

/// A definitive refusal may reveal a child created outside this runtime.
/// Reconcile once per refusal. Save only a complete scan for subsequent wakes.
/// An empty page with a cursor proves nothing.
async fn list_parts(
    session: &Session,
    parent: &WorkItemId,
    root: &str,
) -> AppResult<Option<Vec<WorkItem>>> {
    let mut query = WorkItemQuery {
        parent_id: Some(parent.clone()),
        limit: Some(200),
        ..Default::default()
    };
    let mut seen = std::collections::HashSet::new();
    let mut parts = Vec::new();
    let mut positions = std::collections::HashSet::new();
    loop {
        let page = session
            .client
            .list_work_items(&session.held.workspace_id, &query)
            .await
            .map_err(|e| {
                session.directory.rejected(&e);
                AppError::Internal("Workspace reconciliation deferred".into())
            })?;
        for item in page.items {
            if item.workspace_id != session.held.workspace_id
                || item.parent_id.as_ref() != Some(parent)
                || item.root_id.as_str() != root
                || !seen.insert(item.id.clone())
                || seen.len() > 200
            {
                return Ok(None);
            }
            parts.push(item);
        }
        let Some(next) = page.next_cursor else {
            return Ok((!seen.is_empty()).then_some(parts));
        };
        if next.is_empty() || next.len() > 512 || !positions.insert(next.clone()) {
            return Ok(None);
        }
        query.cursor = Some(next);
    }
}

pub(super) async fn children_closed(
    db: &Database,
    row: &Run,
    session: &Session,
) -> AppResult<bool> {
    if row.finish_attempt > limits::OPEN_CHILDREN_ATTEMPTS {
        turn::latch(db, row, "child_unavailable").await?;
        return Ok(false);
    }
    let revisions =
        registration::capability_ready(db, super::super::PART_REVISIONS_READINESS).await?;
    if revisions && !row.owner_kind.is_person() && row.delivery_deadline.is_none() {
        // A wait already in progress at upgrade gets its first absolute bound.
        let mut filter = store::local(row);
        filter.insert("delivery_deadline", bson::Bson::Null);
        jobs(db)
            .update_one(
                filter,
                vec![doc! {"$set":{"delivery_deadline":store::delivery_deadline()}}],
            )
            .await?;
    }
    // A legacy list of IDs cannot vouch for parts that ended and restarted.
    let refresh = revisions && row.open_revisions.is_none();
    let mut floors = row.open_revisions.clone().unwrap_or_default();
    let ids = if let Some(ids) = &row.open_children
        && !refresh
    {
        let mut tracked = ids.clone();
        // Older workers may have removed ids from the wait after an end.
        for (id, _) in row.child_ends.iter().chain(&floors).filter(|_| revisions) {
            if !tracked.contains(id) {
                tracked.push(id.clone());
            }
        }
        tracked
    } else {
        let parent = WorkItemId::try_from(row.item.clone()).map_err(|_| invalid())?;
        let Some(parts) = tokio::time::timeout(
            limits::DIRECTORY_TIMEOUT,
            list_parts(session, &parent, &row.root),
        )
        .await
        .map_err(|_| AppError::Internal("Workspace reconciliation deferred".into()))??
        else {
            turn::latch(db, row, "child_unavailable").await?;
            return Ok(false);
        };
        floors.clear();
        let mut ids = vec![];
        for w in &parts {
            if !crate::services::guild::work_over(w) {
                ids.push(w.id.to_string());
                if revisions {
                    floors.push((
                        w.id.to_string(),
                        i64::try_from(w.revision.0).map_err(|_| invalid())?,
                    ));
                }
            }
        }
        let mut fields = doc! {"open_children":&ids};
        if revisions {
            requester::reconcile_list(db, row, &parts).await?;
            fields.extend(doc!{"open_revisions":bson::to_bson(&floors).map_err(|_|invalid())?,"child_ends":[]});
        }
        if change(db, row, fields).await?.has_children {
            return Ok(false);
        }
        ids
    };
    if ids.is_empty() {
        return Ok(true);
    }
    if !revisions {
        let closed = db
            .collection::<Document>(guild_event::COLLECTION_NAME)
            .distinct(
                "route.item",
                doc! {"runtime_id":&row.runtime_id,"workspace_id":&row.workspace_id,
                "route.item":{"$in":&ids},"event_type":"work_item.moved",
                "route.status":{"$in":["completed","failed","canceled","rejected","closed"]}},
            )
            .await?;
        if !row.owner_kind.is_person() && !closed.is_empty() {
            let remaining: Vec<_> = ids
                .iter()
                .filter(|id| !closed.iter().any(|v| v.as_str() == Some(id.as_str())))
                .collect();
            change(
                db,
                row,
                doc! {"open_children":remaining,"delivery_wait_at":null},
            )
            .await?;
        }
        return Ok(closed.len() == ids.len());
    }
    // A part that ended can be started again. Only its last move counts.
    let mut closed: Vec<Document> = db
        .collection::<Document>(guild_event::COLLECTION_NAME)
        .aggregate([
            doc! {"$match":{"runtime_id":&row.runtime_id,"workspace_id":&row.workspace_id,
            "route.item":{"$in":&ids},"event_type":{"$in":["work_item.moved","work_item.updated"]},"route.revision":{"$type":"long"}}},
            // A local recheck can see and present an end before its push.
            doc! {"$unionWith":{"coll":crate::models::guild_link::COLLECTION_NAME,"pipeline":[
                {"$match":{"parent.run":&row.id,"parent.item":&row.item,"workspace_id":&row.workspace_id,
                    "user_id":&row.user_id,"runtime_id":&row.runtime_id,"communication":null,
                    "phase":"linked","terminal":true,"item":{"$in":&ids},
                    "$expr":{"$eq":["$revision","$presented_revision"]}}},
                {"$project":{"route":{"item":"$item","revision":"$revision","status":"closed"}}}
            ]}},
            doc! {"$group":{"_id":"$route.item","latest":{"$top":{
                "sortBy":{"route.revision":-1,"sequence":-1},"output":"$route"}}}},
            doc! {"$match":{"latest.status":{"$in":["completed","failed","canceled","rejected","closed"]}}},
            doc! {"$project":{"revision":"$latest.revision"}},
        ])
        .await?
        .try_collect()
        .await?;
    closed.retain(|part| {
        floors.iter().all(|(id, min)| {
            part.get_str("_id").ok() != Some(id.as_str())
                || part.get_i64("revision").is_ok_and(|rev| rev > *min)
        })
    });
    if !row.owner_kind.is_person() && !closed.is_empty() {
        // Each distinct end advances the delivery window at most once.
        // Reopening a part does not erase its previous progress.
        let mut ends = if row.open_children.is_none() || refresh {
            Vec::new()
        } else {
            row.child_ends.clone()
        };
        for part in &closed {
            let id = part.get_str("_id").map_err(|_| invalid())?;
            let revision = part.get_i64("revision").map_err(|_| invalid())?;
            if let Some((_, prior)) = ends.iter_mut().find(|(item, _)| item == id) {
                *prior = (*prior).max(revision);
            } else {
                ends.push((id.to_owned(), revision));
            }
        }
        if ends != row.child_ends {
            let counted = bson::to_bson(&ends).map_err(|_| invalid())?;
            change(db, row, doc! {"child_ends":counted,"delivery_wait_at":null}).await?;
        }
    }
    Ok(closed.len() == ids.len())
}

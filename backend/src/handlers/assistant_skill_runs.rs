//! Skill cards and runs (#2331): the `nyxid__propose_skill`,
//! `nyxid__start_skill` and `nyxid__skill_step` tools, the first-party human
//! card and run routes, and the dedicated history projection. Business rules
//! live in `services::skill_runs`.

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use mongodb::bson::doc;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::agent_skills::Reader;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS},
        assistant_conversation::AssistantConversation,
        assistant_skill_card::{
            ActionReceipt, AssistantSkillCard, CardRole, CardStatus, ReceiptKind,
        },
        assistant_skill_run::{AssistantSkillRun, ResumeKind, RunState, StepState, WaitKind},
        catalog_skill_revision::{SkillPin, SkillReference},
    },
    mw::auth::AuthUser,
    services::{
        assistant_acknowledgement_service::ChatAuthority,
        assistant_nyxagent as engine, assistant_team_service as team,
        skill_runs::{
            self, cards,
            cards::Outcome,
            eligible_thread,
            runs::{self, RunOutcome},
            steps,
        },
    },
};

// ── Tools ───────────────────────────────────────────────────────────────

/// Native tool dispatch. Guests, collaboration threads and shared lanes are
/// refused earlier by the team tool gate; this rechecks the flag, the fleet
/// readiness and the thread/turn eligibility on every call.
pub(crate) async fn tool(
    state: &AppState,
    chat: &ChatAuthority,
    name: &str,
    args: &Value,
) -> AppResult<(Value, bool)> {
    let unavailable = || {
        (
            cards::refusal(
                "skill_runs_unavailable",
                "Skill cards are not available in this conversation. Explain the skill in plain words instead.",
            ),
            true,
        )
    };
    if !skill_runs::chat_eligible(chat) || !skill_runs::available(&state.db, &chat.user_id).await? {
        return Ok(unavailable());
    }
    let agent = team::agent(&state.db, &chat.user_id, &chat.agent_id).await?;
    if agent.user_id != chat.user_id || agent.destroyed_at.is_some() {
        return Ok(unavailable());
    }
    let reader = Reader {
        state,
        person: &chat.user_id,
        thread_key: Some(&chat.api_key_id),
        scopes: Some(&agent.operation_scopes),
        chat: Some(std::sync::Arc::new(chat.clone())),
    };
    let bound = reader.bound_skill(&agent);
    let outcome = match name {
        "propose_skill" => {
            let mut input = cards::parse_propose(args);
            input.in_chat = answers_in_chat(state, chat).await?;
            Box::pin(cards::propose(
                &state.db, &bound, &reader, chat, &agent, input,
            ))
            .await?
        }
        "skill_step" => Box::pin(skill_step(state, chat, &agent, args)).await?,
        "start_skill" => {
            Box::pin(cards::start_by_reply(
                &state.db,
                &bound,
                &reader,
                chat,
                &agent,
                args["card_id"].as_str().unwrap_or_default(),
            ))
            .await?
        }
        _ => return Err(AppError::NotFound("NyxBot tool not found".into())),
    };
    Ok(match outcome {
        Ok(value) => (value, false),
        Err(refusal) => (refusal, true),
    })
}

/// Whether the live turn answers in a chat app (the owner's private bot
/// chat continuing this thread), where cards do not show.
async fn answers_in_chat(state: &AppState, chat: &ChatAuthority) -> AppResult<bool> {
    let row = engine::get(&state.db, &chat.user_id, &chat.conversation_id).await?;
    Ok(
        row.active_turn.as_ref().map(|turn| turn.turn_id.as_str()) == chat.turn_id.as_deref()
            && crate::services::assistant_checking_notice::destination(&row).is_some(),
    )
}

/// `nyxid__skill_step`: the bound turn updates a step. A held detail is
/// flushed on this replica when its coalescing window ends; a step that
/// starts may send one chat progress line.
async fn skill_step(
    state: &AppState,
    chat: &ChatAuthority,
    agent: &AssistantAgent,
    args: &Value,
) -> AppResult<Result<Value, Value>> {
    let request = match steps::parse_request(args) {
        Ok(request) => request,
        Err(refused) => return Ok(Err(refused)),
    };
    let applied = match steps::agent_update(&state.db, chat, &request).await? {
        Ok(applied) => applied,
        Err(refused) => return Ok(Err(refused)),
    };
    steps::emit(
        &state.db,
        &chat.user_id,
        Some(chat.api_key_id.as_str()),
        &applied.audits,
    )
    .await;
    if let Some(at) = applied.flush_at {
        schedule_flush(state, &chat.user_id, &applied.run.id, at);
    }
    if let Some(index) = applied.started {
        Box::pin(progress_line(state, chat, agent, &applied.run, index)).await;
    }
    let run = &applied.run;
    Ok(Ok(serde_json::json!({
        "status": "updated",
        "run_id": run.id,
        "state": run.state.as_str(),
        "steps": run.steps.iter().map(|step| serde_json::json!({
            "step_id": step.id, "state": step.state.as_str(),
        })).collect::<Vec<_>>(),
    })))
}

/// The trailing edge of the coalescing window, on the replica that accepted
/// the held detail (tracked background work; the sweep is the crash
/// backstop). The row stays the only source of truth: the flush is a
/// compare-and-set on the exact held update.
fn schedule_flush(state: &AppState, owner: &str, run_id: &str, at: DateTime<Utc>) {
    let db = state.db.clone();
    let runtime = state.shutdown.clone();
    let (owner, run_id) = (owner.to_owned(), run_id.to_owned());
    state.shutdown.spawn(async move {
        let wait = (at - Utc::now()).to_std().unwrap_or_default();
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = runtime.intake_stopped() => {}
        }
        if let Err(error) = steps::flush(&db, &owner, &run_id).await {
            tracing::debug!(%error, "Skill run detail flush left to the sweep");
        }
    });
}

/// One `Step N of M: <title>` line in the owner's private bot chat when a
/// step starts: only with the agent's channel progress reply setting on and a
/// chat destination, once per step per turn, never for detail updates.
/// Native gateway sources skip it like other progress.
async fn progress_line(
    state: &AppState,
    chat: &ChatAuthority,
    agent: &AssistantAgent,
    run: &AssistantSkillRun,
    index: usize,
) {
    if !agent.channel_checking_notice {
        return;
    }
    let Some(turn) = chat.turn_id.as_deref() else {
        return;
    };
    let Ok(row) = engine::get(&state.db, &chat.user_id, &chat.conversation_id).await else {
        return;
    };
    if row.active_turn.as_ref().map(|t| t.turn_id.as_str()) != Some(turn) {
        return;
    }
    let Some(origin) = crate::services::assistant_checking_notice::destination(&row) else {
        return;
    };
    if !steps::claim_progress(&state.db, run, index, turn)
        .await
        .unwrap_or(false)
    {
        return;
    }
    let line = format!(
        "Step {} of {}: {}",
        index + 1,
        run.steps.len(),
        run.steps[index].title
    );
    super::nyxbot::deliver_to_for(
        state,
        &row,
        &origin,
        &line,
        None,
        super::nyxbot::supplemental::Purpose::SkillProgress,
    )
    .await;
}

// ── Human routes ────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionRequest {
    idempotency_key: String,
    /// The card's or run's `revision` the owner saw when pressing. A key the
    /// record has no receipt for acts only at that exact revision; otherwise
    /// the answer is `changed` and nothing moves.
    revision: i64,
}

impl ActionRequest {
    fn key(&self) -> AppResult<&str> {
        uuid::Uuid::parse_str(&self.idempotency_key)
            .map(|_| self.idempotency_key.as_str())
            .map_err(|_| AppError::ValidationError("idempotency_key must be a UUID".into()))
    }
}

#[derive(Serialize)]
pub struct CardActionResponse {
    outcome: &'static str,
    card: SkillCardResponse,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<SkillRunResponse>,
}

struct Context {
    owner: String,
    row: AssistantConversation,
    card: AssistantSkillCard,
    agent: AssistantAgent,
}

async fn context(
    state: &AppState,
    auth: &AuthUser,
    conversation: &str,
    card_id: &str,
) -> AppResult<Context> {
    super::login_client_context::require_first_party_human(auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    let row = engine::get(&state.db, &owner, conversation).await?;
    let card = cards::get(&state.db, &owner, &row.id, card_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Skill card not found".into()))?;
    let agent = team::agent(&state.db, &owner, &card.agent_id).await?;
    Ok(Context {
        owner,
        row,
        card,
        agent,
    })
}

async fn card_pin_view<'a>(
    state: &AppState,
    ctx: &'a Context,
    card: &AssistantSkillCard,
    enabled: bool,
) -> AppResult<std::borrow::Cow<'a, AssistantAgent>> {
    skill_runs::pin_view(
        &state.db,
        &ctx.agent,
        enabled && cards::needs_builtins(&ctx.agent, card),
        None,
    )
    .await
}

async fn respond(
    state: &AppState,
    ctx: &Context,
    outcome: Outcome,
    enabled: bool,
) -> AppResult<Json<CardActionResponse>> {
    let card = cards::get(&state.db, &ctx.owner, &ctx.row.id, &ctx.card.id)
        .await?
        .ok_or_else(|| AppError::NotFound("Skill card not found".into()))?;
    let (open_run, other_in_flight) = cards::thread_busy(&state.db, &card).await?;
    let blocked = cards::start_blocked(&card, open_run, other_in_flight);
    let agent = card_pin_view(state, ctx, &card, enabled).await?;
    let run = match card
        .run_id
        .as_deref()
        .filter(|_| card.status == CardStatus::Started)
    {
        Some(run_id) => skill_runs::runs::get(&state.db, &ctx.owner, &ctx.row.id, run_id)
            .await?
            .map(|run| {
                SkillRunResponse::new(
                    run,
                    enabled,
                    ctx.row.open_skill_run_id.as_deref(),
                    Some(&agent),
                )
            }),
        None => None,
    };
    Ok(Json(CardActionResponse {
        outcome: outcome.as_str(),
        card: SkillCardResponse::new(card, &agent, enabled, blocked),
        run,
    }))
}

/// The original outcome of an action the card or run already accepted under
/// `key` (its `ActionReceipt`), whatever its state is now: a replay never
/// moves it or queues another event. A key used for another kind of action
/// is refused.
fn replay<T>(
    receipts: &[ActionReceipt],
    key: &str,
    kind: ReceiptKind,
    parse: fn(&str) -> Option<T>,
) -> AppResult<Option<T>> {
    let Some(receipt) = crate::models::assistant_skill_card::receipt(receipts, key) else {
        return Ok(None);
    };
    if receipt.kind != kind {
        return Err(AppError::Conflict(
            "This idempotency key was used for another action".into(),
        ));
    }
    parse(&receipt.outcome)
        .map(Some)
        .ok_or_else(|| AppError::Internal("Unknown skill action receipt".into()))
}

/// New work needs the person's flag (403 when off) and every replica's
/// support (503 `security_readiness_unavailable` while the fleet is not
/// ready), then an eligible thread.
async fn require_available(state: &AppState, ctx: &Context) -> AppResult<()> {
    if !skill_runs::flag_enabled(&state.db, &ctx.owner).await? {
        return Err(AppError::Forbidden(
            "Skill cards are not enabled for this account".into(),
        ));
    }
    if !skill_runs::fleet_ready(&state.db).await? {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    if !eligible_thread(&ctx.row, &ctx.agent, &ctx.owner) {
        return Err(AppError::Forbidden(
            "Skill cards are not available in this conversation".into(),
        ));
    }
    Ok(())
}

/// `POST /assistant/nyxagent/conversations/{id}/skill-cards/{card_id}/start`:
/// Start, or Add & start for a skill that is not attached yet. A key the card
/// has a receipt for answers its original outcome; a new key acts only at
/// the card revision the owner saw (else `changed`). A running turn makes
/// the start wait.
pub async fn start(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, card_id)): Path<(String, String)>,
    Json(body): Json<ActionRequest>,
) -> AppResult<Json<CardActionResponse>> {
    let key = body.key()?.to_owned();
    let ctx = context(&state, &auth, &id, &card_id).await?;
    if let Some(outcome) = replay(
        &ctx.card.receipts,
        &key,
        ReceiptKind::Start,
        Outcome::from_code,
    )? {
        let enabled = skill_runs::available(&state.db, &ctx.owner).await?;
        return respond(&state, &ctx, outcome, enabled).await;
    }
    if body.revision != ctx.card.revision {
        let enabled = skill_runs::available(&state.db, &ctx.owner).await?;
        return respond(&state, &ctx, Outcome::Changed, enabled).await;
    }
    require_available(&state, &ctx).await?;
    match ctx.card.status {
        CardStatus::Open => {}
        CardStatus::Dismissed | CardStatus::Replaced => {
            return Err(AppError::Conflict("This skill card is closed".into()));
        }
        CardStatus::Starting | CardStatus::Attaching => {
            return respond(&state, &ctx, Outcome::AlreadyQueued, true).await;
        }
        CardStatus::Started => return respond(&state, &ctx, Outcome::AlreadyStarted, true).await,
        CardStatus::Stale => return respond(&state, &ctx, Outcome::Stale, true).await,
    }
    let reader = Reader {
        state: &state,
        person: &ctx.owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let bound = reader.bound_skill(&ctx.agent);
    let view = card_pin_view(&state, &ctx, &ctx.card, true).await?;
    let plan = Box::pin(cards::check_pins(&bound, &reader, &view, &ctx.card)).await?;
    let outcome = cards::queue_start(&state.db, &ctx.card, plan, &key).await?;
    if matches!(outcome, Outcome::Queued | Outcome::Attaching) {
        // Starts the turn now when the thread is idle; otherwise the queued
        // action waits for the running turn (after_turn and the sweep wake it).
        Box::pin(super::assistant_team::wake(&state, &ctx.owner, &ctx.row.id)).await;
    }
    respond(&state, &ctx, outcome, true).await
}

/// `POST …/skill-cards/{card_id}/dismiss`: Not now. Available with the flag
/// off so the owner can always close a card.
pub async fn dismiss(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, card_id)): Path<(String, String)>,
) -> AppResult<Json<CardActionResponse>> {
    let ctx = context(&state, &auth, &id, &card_id).await?;
    if !cards::dismiss(&state.db, &ctx.card).await? {
        return Err(AppError::Conflict(
            "This skill card was already started or closed".into(),
        ));
    }
    let enabled = skill_runs::available(&state.db, &ctx.owner).await?;
    respond(&state, &ctx, Outcome::Dismissed, enabled).await
}

/// `POST …/skill-cards/{card_id}/refresh`: ask the agent for a refreshed
/// suggestion of a stale card. It never swaps versions itself.
pub async fn refresh(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, card_id)): Path<(String, String)>,
    Json(body): Json<ActionRequest>,
) -> AppResult<Json<CardActionResponse>> {
    let key = body.key()?.to_owned();
    let ctx = context(&state, &auth, &id, &card_id).await?;
    if let Some(outcome) = replay(
        &ctx.card.receipts,
        &key,
        ReceiptKind::Refresh,
        Outcome::from_code,
    )? {
        let enabled = skill_runs::available(&state.db, &ctx.owner).await?;
        return respond(&state, &ctx, outcome, enabled).await;
    }
    if body.revision != ctx.card.revision {
        let enabled = skill_runs::available(&state.db, &ctx.owner).await?;
        return respond(&state, &ctx, Outcome::Changed, enabled).await;
    }
    require_available(&state, &ctx).await?;
    let reason = match ctx.card.status {
        CardStatus::Stale => ctx
            .card
            .outcome
            .unwrap_or(crate::models::assistant_skill_card::CardOutcome::PinChanged),
        CardStatus::Open => {
            let view = card_pin_view(&state, &ctx, &ctx.card, true).await?;
            cards::stale_reason(&view, &ctx.card)
                .ok_or_else(|| AppError::Conflict("This skill card is current".into()))?
        }
        _ => return Err(AppError::Conflict("This skill card is not stale".into())),
    };
    let outcome = cards::queue_refresh(&state.db, &ctx.card, reason, &key).await?;
    if outcome == Outcome::Queued {
        Box::pin(super::assistant_team::wake(&state, &ctx.owner, &ctx.row.id)).await;
    }
    respond(&state, &ctx, outcome, true).await
}

// ── Run routes ──────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct RunActionResponse {
    outcome: &'static str,
    /// Why a Resume or Retry was refused as stale (fixed code).
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'static str>,
    run: SkillRunResponse,
}

struct RunContext {
    owner: String,
    row: AssistantConversation,
    run: AssistantSkillRun,
}

async fn run_context(
    state: &AppState,
    auth: &AuthUser,
    conversation: &str,
    run_id: &str,
) -> AppResult<RunContext> {
    super::login_client_context::require_first_party_human(auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    let row = engine::get(&state.db, &owner, conversation).await?;
    let run = runs::get(&state.db, &owner, &row.id, run_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Skill run not found".into()))?;
    Ok(RunContext { owner, row, run })
}

async fn respond_run(
    state: &AppState,
    ctx: &RunContext,
    outcome: RunOutcome,
    reason: Option<&'static str>,
) -> AppResult<Json<RunActionResponse>> {
    let row = engine::get(&state.db, &ctx.owner, &ctx.row.id).await?;
    let run = runs::get(&state.db, &ctx.owner, &row.id, &ctx.run.id)
        .await?
        .ok_or_else(|| AppError::NotFound("Skill run not found".into()))?;
    let enabled = skill_runs::available(&state.db, &ctx.owner).await?;
    let agent = state
        .db
        .collection::<AssistantAgent>(AGENTS)
        .find_one(doc! {"_id": &run.agent_id, "user_id": &ctx.owner})
        .await?;
    let view = match agent.as_ref() {
        Some(agent) if eligible_thread(&row, agent, &ctx.owner) => Some(
            skill_runs::pin_view(
                &state.db,
                agent,
                enabled && !run.open && skill_runs::run_needs_builtins(agent, &run),
                None,
            )
            .await?,
        ),
        _ => None,
    };
    Ok(Json(RunActionResponse {
        outcome: outcome.as_str(),
        reason,
        run: SkillRunResponse::new(
            run,
            enabled,
            row.open_skill_run_id.as_deref(),
            view.as_deref(),
        ),
    }))
}

/// `POST …/skill-runs/{run_id}/stop`: cancel the run and its running,
/// waiting and paused steps and drop its queued Resume or Retry; if it was
/// bound to a turn, that exact turn's stop flag is set in the same
/// transaction, and afterwards the chat Stop's transport cancellation runs for
/// that turn ([`stop_bound_turn`]). A repeated Stop of a stopped run reruns
/// that cancellation while the turn is still the conversation's active turn
/// with its stop flag set; otherwise it answers `already_ended`. Works with
/// the flag off and without fleet readiness. Nothing resumes by itself.
pub async fn stop_run(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, run_id)): Path<(String, String)>,
) -> AppResult<Json<RunActionResponse>> {
    let ctx = run_context(&state, &auth, &id, &run_id).await?;
    let outcome = match runs::stop(&state.db, &ctx.owner, &ctx.row.id, &ctx.run.id).await? {
        Some(stopped) if !stopped.repeat => {
            steps::emit(&state.db, &ctx.owner, None, &stopped.audits).await;
            #[cfg(test)]
            crate::services::durable_wake_tests::after("skill_run_stop_committed").await;
            if let Some(turn) = stopped.turn_id.as_deref() {
                Box::pin(stop_bound_turn(&state, &ctx.owner, &ctx.row.id, turn)).await?;
            }
            RunOutcome::Stopped
        }
        // Already stopped: only a turn still stopping is cancelled again (the
        // conversation as loaded for this request, after the run's commit).
        Some(stopped)
            if stopped.turn_id.as_deref().is_some_and(|turn| {
                ctx.row
                    .active_turn
                    .as_ref()
                    .is_some_and(|active| active.turn_id == turn && active.stop_requested)
            }) =>
        {
            let turn = stopped.turn_id.as_deref().unwrap_or_default();
            Box::pin(stop_bound_turn(&state, &ctx.owner, &ctx.row.id, turn)).await?;
            RunOutcome::Stopped
        }
        _ => RunOutcome::AlreadyEnded,
    };
    respond_run(&state, &ctx, outcome, None).await
}

/// Post-commit transport cleanup of the exact bound turn. Its execution-task
/// revocation already committed with the run. Fence machine cleanup before
/// forced settlement can end a recovery turn, then cancel its captured upstream
/// response, async work and generated files best effort, even if a step fails.
/// Repeated Stop retries while the turn is active.
pub(crate) async fn stop_bound_turn(
    state: &AppState,
    owner: &str,
    conversation: &str,
    turn: &str,
) -> AppResult<()> {
    let machines =
        crate::services::machine_service::cancel_cancelled_turn(state, owner, conversation, turn)
            .await;
    let flagged = engine::stop_exact_turn(&state.db, owner, conversation, turn).await;
    if let Ok(Some(row)) = flagged.as_ref()
        && (crate::services::execution_permission_dispatch::proposals::retained_turn(row)
            || row
                .active_turn
                .as_ref()
                .is_some_and(|turn| turn.restart_admission.is_some()))
    {
        let state = state.clone();
        let row = row.clone();
        state.shutdown.clone().spawn(async move {
            super::assistant_nyxagent::survivor::cancel(&state, &row).await;
        });
    }
    let watches =
        crate::services::async_service_operation::cancel_turn(&state.db, owner, conversation, turn)
            .await;
    // Provider cancellation and local retirement follow the Stop contract in
    // docs/SKILL_TEMPLATES.md#stop-resume-and-retry.
    let drained =
        super::mcp_transport::async_operations::drain_cancellations(state, owner, conversation)
            .await;
    flagged.map(|_| ()).and(watches).and(drained).and(machines)
}

/// `POST …/skill-runs/{run_id}/resume`: continue a paused or stopped run at
/// its first unfinished step.
pub async fn resume_run(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, run_id)): Path<(String, String)>,
    Json(body): Json<ActionRequest>,
) -> AppResult<Json<RunActionResponse>> {
    queue_run_action(&state, &auth, &id, &run_id, &body, ResumeKind::Resume).await
}

/// `POST …/skill-runs/{run_id}/retry`: retry a failed run from its first
/// unfinished step.
pub async fn retry_run(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, run_id)): Path<(String, String)>,
    Json(body): Json<ActionRequest>,
) -> AppResult<Json<RunActionResponse>> {
    queue_run_action(&state, &auth, &id, &run_id, &body, ResumeKind::Retry).await
}

/// Resume and Retry: the idempotency key, the flag (403) and fleet readiness
/// (503), the same pin and access recheck as Start, and one open run per
/// thread. The queued owner action runs in the thread's next ordinary wake.
async fn queue_run_action(
    state: &AppState,
    auth: &AuthUser,
    conversation: &str,
    run_id: &str,
    body: &ActionRequest,
    kind: ResumeKind,
) -> AppResult<Json<RunActionResponse>> {
    let key = body.key()?.to_owned();
    let ctx = run_context(state, auth, conversation, run_id).await?;
    // A key with a receipt returns the original outcome, also after it ran
    // and after later presses with other keys; an unknown key acts only at
    // the revision the owner saw.
    let receipt_kind = match kind {
        ResumeKind::Resume => ReceiptKind::Resume,
        ResumeKind::Retry => ReceiptKind::Retry,
    };
    if let Some(outcome) = replay(&ctx.run.receipts, &key, receipt_kind, RunOutcome::from_code)? {
        return respond_run(state, &ctx, outcome, None).await;
    }
    if body.revision != ctx.run.revision {
        return respond_run(state, &ctx, RunOutcome::Changed, None).await;
    }
    if !skill_runs::flag_enabled(&state.db, &ctx.owner).await? {
        return Err(AppError::Forbidden(
            "Skill cards are not enabled for this account".into(),
        ));
    }
    if !skill_runs::fleet_ready(&state.db).await? {
        return Err(AppError::SecurityReadinessUnavailable);
    }
    let agent = team::agent(&state.db, &ctx.owner, &ctx.run.agent_id).await?;
    if !eligible_thread(&ctx.row, &agent, &ctx.owner) {
        return Err(AppError::Forbidden(
            "Skill runs are not available in this conversation".into(),
        ));
    }
    let allowed = match kind {
        ResumeKind::Resume => matches!(ctx.run.state, RunState::Paused | RunState::Cancelled),
        ResumeKind::Retry => ctx.run.state == RunState::Failed,
    };
    if ctx.run.resume_pending.is_some() {
        return respond_run(state, &ctx, RunOutcome::AlreadyQueued, None).await;
    }
    if !allowed {
        return Err(AppError::Conflict(match kind {
            ResumeKind::Resume => "Only a paused or stopped skill run can be resumed".into(),
            ResumeKind::Retry => "Only a failed skill run can be retried".into(),
        }));
    }
    if ctx
        .row
        .open_skill_run_id
        .as_deref()
        .is_some_and(|open| open != ctx.run.id)
    {
        return respond_run(state, &ctx, RunOutcome::RunOpen, None).await;
    }
    let reader = Reader {
        state,
        person: &ctx.owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let bound = reader.bound_skill(&agent);
    let view = skill_runs::pin_view(
        &state.db,
        &agent,
        skill_runs::run_needs_builtins(&agent, &ctx.run),
        None,
    )
    .await?;
    if let Some(reason) = Box::pin(runs::check_pins(&bound, &view, &ctx.run)).await? {
        return respond_run(state, &ctx, RunOutcome::Stale, Some(reason.as_str())).await;
    }
    let outcome = runs::queue_resume(&state.db, &ctx.run, kind, &key).await?;
    if outcome == RunOutcome::Queued {
        // Starts the turn now when the thread is idle; otherwise the queued
        // action waits for the running turn (after_turn and the sweep wake it).
        Box::pin(super::assistant_team::wake(state, &ctx.owner, &ctx.row.id)).await;
    }
    respond_run(state, &ctx, outcome, None).await
}

// ── History projection ──────────────────────────────────────────────────

/// A transcript marker of a human skill-card action: kind and identifiers
/// only. Clients translate the kind and take the skill name from the record.
#[derive(Serialize)]
pub struct SkillActionResponse {
    kind: crate::models::assistant_skill_card::OwnerActionKind,
    card_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
}

impl From<crate::models::assistant_skill_card::OwnerAction> for SkillActionResponse {
    fn from(action: crate::models::assistant_skill_card::OwnerAction) -> Self {
        Self {
            kind: action.kind,
            card_id: action.card_id,
            run_id: action.run_id,
        }
    }
}

#[derive(Serialize)]
pub struct PinResponse {
    skill_id: String,
    name: String,
    version: String,
}

impl From<&SkillPin> for PinResponse {
    fn from(pin: &SkillPin) -> Self {
        Self {
            skill_id: pin.skill_id.clone(),
            name: pin.name.clone(),
            version: pin.version.clone(),
        }
    }
}

#[derive(Serialize)]
pub struct SkillResponse {
    skill_id: String,
    name: String,
    version: String,
    sha256: String,
    dependencies: Vec<PinResponse>,
}

impl From<&SkillReference> for SkillResponse {
    fn from(skill: &SkillReference) -> Self {
        Self {
            skill_id: skill.skill_id.clone(),
            name: skill.name.clone(),
            version: skill.version.clone(),
            sha256: skill.sha256.clone(),
            dependencies: skill.dependencies.iter().map(PinResponse::from).collect(),
        }
    }
}

#[derive(Serialize)]
pub struct OutlineStepResponse {
    id: String,
    title: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    uses: Option<PinResponse>,
    asks_you: bool,
}

#[derive(Serialize)]
pub struct OutlineResponse {
    overview: String,
    steps: Vec<OutlineStepResponse>,
    needs: Option<String>,
    produces: Option<String>,
}

#[derive(Serialize)]
pub struct CardActions {
    start: bool,
    dismiss: bool,
    refresh: bool,
}

/// A skill card as clients render it. Skill text is untrusted plain text.
#[derive(Serialize)]
pub struct SkillCardResponse {
    id: String,
    proposal_id: String,
    agent_id: String,
    turn_id: String,
    role: &'static str,
    position: i32,
    skill: SkillResponse,
    outline: OutlineResponse,
    reason: String,
    status: &'static str,
    /// `start` or `add_and_start` while the card can be started.
    start_mode: Option<&'static str>,
    /// Why the card is stale or left an in-flight state (fixed code).
    outcome: Option<&'static str>,
    /// Why Start is not offered while the thread is busy with another skill
    /// (`run_open`, `start_in_progress`).
    start_blocked: Option<&'static str>,
    run_id: Option<String>,
    refresh_pending: bool,
    revision: i64,
    actions: CardActions,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl SkillCardResponse {
    /// `blocked`: why the thread cannot start another skill now
    /// ([`cards::start_blocked`]).
    pub fn new(
        card: AssistantSkillCard,
        agent: &AssistantAgent,
        enabled: bool,
        blocked: Option<&'static str>,
    ) -> Self {
        let derived = (card.status == CardStatus::Open)
            .then(|| cards::stale_reason(agent, &card))
            .flatten();
        let start_mode = (card.status == CardStatus::Open && derived.is_none()).then(|| {
            if skill_runs::pin_state(agent, &card.skill) == skill_runs::PinState::Attached {
                "start"
            } else {
                "add_and_start"
            }
        });
        let stale = card.status == CardStatus::Stale || derived.is_some();
        let blocked = blocked.filter(|_| start_mode.is_some());
        Self {
            start_blocked: blocked,
            actions: CardActions {
                start: enabled && start_mode.is_some() && blocked.is_none(),
                dismiss: matches!(card.status, CardStatus::Open | CardStatus::Stale),
                refresh: enabled && stale && !card.refresh_pending,
            },
            outcome: derived.or(card.outcome).map(|o| o.as_str()),
            status: if derived.is_some() {
                CardStatus::Stale.as_str()
            } else {
                card.status.as_str()
            },
            start_mode,
            id: card.id,
            proposal_id: card.proposal_id,
            agent_id: card.agent_id,
            turn_id: card.turn_id,
            role: match card.role {
                CardRole::Main => "main",
                CardRole::Alternative => "alternative",
            },
            position: card.position,
            skill: SkillResponse::from(&card.skill),
            outline: OutlineResponse {
                overview: card.outline.overview,
                steps: card
                    .outline
                    .steps
                    .into_iter()
                    .map(|step| OutlineStepResponse {
                        id: step.id,
                        title: step.title,
                        text: step.text,
                        uses: step.uses.as_ref().map(PinResponse::from),
                        asks_you: step.asks_you,
                    })
                    .collect(),
                needs: card.outline.needs,
                produces: card.outline.produces,
            },
            reason: card.reason,
            run_id: card.run_id,
            refresh_pending: card.refresh_pending,
            revision: card.revision,
            created_at: card.created_at,
            updated_at: card.updated_at,
        }
    }
}

#[derive(Serialize)]
pub struct StepOutcomeResponse {
    code: String,
    reason: Option<String>,
}

/// The wait a step shows ("waiting for you"): its kind and the ID of the
/// action card, approval or connect link, so clients can point at it.
#[derive(Serialize)]
pub struct StepWaitResponse {
    kind: WaitKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

#[derive(Serialize)]
pub struct RunStepResponse {
    id: String,
    title: String,
    state: &'static str,
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uses: Option<PinResponse>,
    asks_you: bool,
    outcome: Option<StepOutcomeResponse>,
    wait: Option<StepWaitResponse>,
    /// While the step runs: when it last became running (display only).
    running_since: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct RunActions {
    stop: bool,
    resume: bool,
    retry: bool,
}

/// A skill run's checklist. Step titles and details are untrusted plain text.
#[derive(Serialize)]
pub struct SkillRunResponse {
    id: String,
    card_id: String,
    agent_id: String,
    skill: SkillResponse,
    state: &'static str,
    steps: Vec<RunStepResponse>,
    started_turn_id: String,
    attempts: u32,
    resume_pending: bool,
    revision: i64,
    actions: RunActions,
    /// An ended run that can no longer continue as it was (fixed code:
    /// `pin_changed`, `pin_removed`, `pin_disabled` or `agent_unavailable`),
    /// derived from the agent; Resume and Retry are not offered meanwhile.
    stale: Option<&'static str>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
}

impl SkillRunResponse {
    /// `enabled`: the person's flag and the fleet's readiness (new work).
    /// `open_run`: the thread's open run, if any (one per thread). `agent`:
    /// the run's agent as already loaded, for the derived `stale` code. Stop
    /// is offered whenever the run is open, flag or not.
    pub fn new(
        run: AssistantSkillRun,
        enabled: bool,
        open_run: Option<&str>,
        agent: Option<&AssistantAgent>,
    ) -> Self {
        let stale = (!run.open)
            .then(|| skill_runs::run_stale(agent, &run))
            .flatten();
        let free = run.resume_pending.is_none()
            && stale.is_none()
            && open_run.is_none_or(|open| open == run.id.as_str());
        Self {
            actions: RunActions {
                stop: run.open,
                resume: enabled
                    && free
                    && matches!(run.state, RunState::Paused | RunState::Cancelled),
                retry: enabled && free && run.state == RunState::Failed,
            },
            stale: stale.map(|outcome| outcome.as_str()),
            attempts: run.attempts.max(1),
            resume_pending: run.resume_pending.is_some(),
            id: run.id,
            card_id: run.card_id,
            agent_id: run.agent_id,
            skill: SkillResponse::from(&run.skill),
            state: run.state.as_str(),
            steps: run
                .steps
                .into_iter()
                .map(|step| RunStepResponse {
                    running_since: (step.state == StepState::Running)
                        .then_some(step.running_since)
                        .flatten(),
                    wait: step.current_wait().map(|wait| StepWaitResponse {
                        kind: wait.kind,
                        id: wait.id.clone(),
                    }),
                    id: step.id,
                    title: step.title,
                    state: step.state.as_str(),
                    detail: step.detail,
                    uses: step.uses.as_ref().map(PinResponse::from),
                    asks_you: step.asks_you,
                    outcome: step.outcome.map(|outcome| StepOutcomeResponse {
                        code: outcome.code,
                        reason: outcome.reason,
                    }),
                })
                .collect(),
            started_turn_id: run.started_turn_id,
            revision: run.revision,
            created_at: run.created_at,
            updated_at: run.updated_at,
            ended_at: run.ended_at,
        }
    }
}

/// History's cards and runs: only threads with skill activity read them.
/// `since`: the page's earliest message time; every card and run changed
/// at or after it is included wherever it is anchored.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn history(
    state: &AppState,
    owner: &str,
    row: &AssistantConversation,
    turn_ids: &[String],
    since: Option<DateTime<Utc>>,
    agents: &[AssistantAgent],
    features: &[String],
) -> AppResult<(Vec<SkillCardResponse>, Vec<SkillRunResponse>)> {
    if !row.skill_activity {
        return Ok((Vec::new(), Vec::new()));
    }
    // Start and Refresh are offered only when they can work: the person's
    // flag and every replica's support (read only in threads with skill
    // activity; display only, so a failed read offers neither).
    let enabled = features
        .iter()
        .any(|key| key == crate::services::feature_flag_service::SKILL_RUNS_FLAG_KEY)
        && skill_runs::fleet_ready(&state.db).await.unwrap_or(false);
    let cards = cards::for_history(&state.db, owner, &row.id, turn_ids, since).await?;
    let runs = skill_runs::runs::for_history(&state.db, owner, &row.id, turn_ids, since).await?;
    let system_flag = features
        .iter()
        .any(|key| key == crate::services::feature_flag_service::SYSTEM_SKILLS_FLAG_KEY);
    let mut views = std::collections::HashMap::new();
    if enabled && system_flag {
        for agent in agents
            .iter()
            .filter(|agent| eligible_thread(row, agent, owner))
        {
            let needed = cards.iter().any(|card| {
                card.agent_id == agent.id
                    && card.status == CardStatus::Open
                    && cards::needs_builtins(agent, card)
            }) || runs.iter().any(|run| {
                run.agent_id == agent.id && !run.open && skill_runs::run_needs_builtins(agent, run)
            });
            if needed {
                views.insert(
                    agent.id.as_str(),
                    skill_runs::pin_view(&state.db, agent, true, Some(true)).await?,
                );
            }
        }
    }
    // In-flight cards and open runs are always loaded, so whether the thread
    // is busy needs no further read.
    let open_run = runs.iter().any(|run| run.open);
    let in_flight: Vec<String> = cards
        .iter()
        .filter(|card| card.status.active())
        .map(|card| card.id.clone())
        .collect();
    let card_views = cards
        .into_iter()
        .filter_map(|card| {
            let agent = agents.iter().find(|agent| agent.id == card.agent_id)?;
            let other = in_flight.iter().any(|id| *id != card.id);
            let blocked = cards::start_blocked(&card, open_run, other);
            let agent = if cards::needs_builtins(agent, &card) {
                views
                    .get(agent.id.as_str())
                    .map_or(agent, |view| view.as_ref())
            } else {
                agent
            };
            Some(SkillCardResponse::new(card, agent, enabled, blocked))
        })
        .collect();
    let open = row.open_skill_run_id.as_deref();
    Ok((
        card_views,
        runs.into_iter()
            .map(|run| {
                let agent = agents
                    .iter()
                    .find(|agent| agent.id == run.agent_id)
                    .map(|agent| {
                        if skill_runs::run_needs_builtins(agent, &run) {
                            views
                                .get(agent.id.as_str())
                                .map_or(agent, |view| view.as_ref())
                        } else {
                            agent
                        }
                    });
                SkillRunResponse::new(run, enabled, open, agent)
            })
            .collect(),
    ))
}

#[cfg(test)]
#[path = "assistant_skill_runs_tests.rs"]
pub(super) mod tests;

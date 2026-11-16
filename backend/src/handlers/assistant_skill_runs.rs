//! Skill cards and runs (#2331): the `nyxid__propose_skill` and
//! `nyxid__start_skill` tools, the first-party human card routes, and the
//! dedicated history projection. Business rules live in
//! `services::skill_runs`.

use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::agent_skills::Reader;
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_agent::AssistantAgent,
        assistant_conversation::AssistantConversation,
        assistant_skill_card::{AssistantSkillCard, CardRole, CardStatus},
        assistant_skill_run::AssistantSkillRun,
        catalog_skill_revision::{SkillPin, SkillReference},
    },
    mw::auth::AuthUser,
    services::{
        assistant_acknowledgement_service::ChatAuthority,
        assistant_nyxagent as engine, assistant_team_service as team,
        skill_runs::{self, cards, cards::Outcome, eligible_thread},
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
            Box::pin(cards::propose(
                &state.db,
                &bound,
                &reader,
                chat,
                &agent,
                cards::parse_propose(args),
            ))
            .await?
        }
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

// ── Human routes ────────────────────────────────────────────────────────

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionRequest {
    idempotency_key: String,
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

async fn respond(
    state: &AppState,
    ctx: &Context,
    outcome: Outcome,
    enabled: bool,
) -> AppResult<Json<CardActionResponse>> {
    let card = cards::get(&state.db, &ctx.owner, &ctx.row.id, &ctx.card.id)
        .await?
        .ok_or_else(|| AppError::NotFound("Skill card not found".into()))?;
    let run = match card
        .run_id
        .as_deref()
        .filter(|_| card.status == CardStatus::Started)
    {
        Some(run_id) => skill_runs::runs::get(&state.db, &ctx.owner, &ctx.row.id, run_id)
            .await?
            .map(SkillRunResponse::from),
        None => None,
    };
    Ok(Json(CardActionResponse {
        outcome: outcome.as_str(),
        card: SkillCardResponse::new(card, &ctx.agent, enabled),
        run,
    }))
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
/// Start, or Add & start for a skill that is not attached yet. The owner's
/// idempotency key fences the card; a running turn makes the start wait.
pub async fn start(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((id, card_id)): Path<(String, String)>,
    Json(body): Json<ActionRequest>,
) -> AppResult<Json<CardActionResponse>> {
    let key = body.key()?.to_owned();
    let ctx = context(&state, &auth, &id, &card_id).await?;
    if ctx.card.action_key.as_deref() == Some(key.as_str())
        && let Some(outcome) = cards::repeat_outcome(&ctx.card)
    {
        let enabled = skill_runs::available(&state.db, &ctx.owner).await?;
        return respond(&state, &ctx, outcome, enabled).await;
    }
    require_available(&state, &ctx).await?;
    match ctx.card.status {
        CardStatus::Open => {}
        CardStatus::Dismissed | CardStatus::Replaced => {
            return Err(AppError::Conflict("This skill card is closed".into()));
        }
        _ => {
            let outcome = cards::repeat_outcome(&ctx.card).unwrap_or(Outcome::AlreadyStarted);
            return respond(&state, &ctx, outcome, true).await;
        }
    }
    let reader = Reader {
        state: &state,
        person: &ctx.owner,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    let bound = reader.bound_skill(&ctx.agent);
    let plan = Box::pin(cards::check_pins(&bound, &reader, &ctx.agent, &ctx.card)).await?;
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
    if ctx.card.action_key.as_deref() == Some(key.as_str()) && ctx.card.refresh_pending {
        let enabled = skill_runs::available(&state.db, &ctx.owner).await?;
        return respond(&state, &ctx, Outcome::Queued, enabled).await;
    }
    require_available(&state, &ctx).await?;
    let reason = match ctx.card.status {
        CardStatus::Stale => ctx
            .card
            .outcome
            .unwrap_or(crate::models::assistant_skill_card::CardOutcome::PinChanged),
        CardStatus::Open => cards::stale_reason(&ctx.agent, &ctx.card)
            .ok_or_else(|| AppError::Conflict("This skill card is current".into()))?,
        _ => return Err(AppError::Conflict("This skill card is not stale".into())),
    };
    let outcome = cards::queue_refresh(&state.db, &ctx.card, reason, &key).await?;
    if outcome == Outcome::Queued {
        Box::pin(super::assistant_team::wake(&state, &ctx.owner, &ctx.row.id)).await;
    }
    respond(&state, &ctx, outcome, true).await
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
    run_id: Option<String>,
    refresh_pending: bool,
    revision: i64,
    actions: CardActions,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl SkillCardResponse {
    pub fn new(card: AssistantSkillCard, agent: &AssistantAgent, enabled: bool) -> Self {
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
        Self {
            actions: CardActions {
                start: enabled && start_mode.is_some(),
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
    revision: i64,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    ended_at: Option<DateTime<Utc>>,
}

impl From<AssistantSkillRun> for SkillRunResponse {
    fn from(run: AssistantSkillRun) -> Self {
        Self {
            id: run.id,
            card_id: run.card_id,
            agent_id: run.agent_id,
            skill: SkillResponse::from(&run.skill),
            state: run.state.as_str(),
            steps: run
                .steps
                .into_iter()
                .map(|step| RunStepResponse {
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
pub(crate) async fn history(
    state: &AppState,
    owner: &str,
    row: &AssistantConversation,
    turn_ids: &[String],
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
    let cards = cards::for_history(&state.db, owner, &row.id, turn_ids).await?;
    let runs = skill_runs::runs::for_history(&state.db, owner, &row.id, turn_ids).await?;
    let card_views = cards
        .into_iter()
        .filter_map(|card| {
            let agent = agents.iter().find(|agent| agent.id == card.agent_id)?;
            Some(SkillCardResponse::new(card, agent, enabled))
        })
        .collect();
    Ok((
        card_views,
        runs.into_iter().map(SkillRunResponse::from).collect(),
    ))
}

#[cfg(test)]
#[path = "assistant_skill_runs_tests.rs"]
mod tests;

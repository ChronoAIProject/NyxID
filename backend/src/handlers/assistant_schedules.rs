//! NyxBot-only schedule tools. They share trigger validation and persistence.
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_acknowledgement::{
            AutomationReviewDeliverTo, AutomationReviewSchedule, AutomationReviewState,
            AutomationUpdateReview,
        },
        assistant_agent::AssistantAgent,
        trigger::{Trigger, TriggerDelivery, TriggerStatus, TriggerVerification},
        trigger_schedule::{
            DeliverTo, OverlapPolicy, ScheduleKind, ScheduleSpec, ThreadPolicy, TriggerSource,
        },
    },
    services::{
        assistant_acknowledgement_service as acks, assistant_team_service as team,
        trigger_schedule as schedules, trigger_service,
    },
};
use serde_json::{Value, json};

pub(crate) struct PreparedScheduleUpdate {
    current: Trigger,
    zone: String,
    label: Option<String>,
    status: Option<TriggerStatus>,
    delivery: TriggerDelivery,
    schedule: Option<ScheduleSpec>,
    overlap: Option<OverlapPolicy>,
    pub(crate) review: AutomationUpdateReview,
}

async fn agent(state: &AppState, owner: &str, name: Option<&str>) -> AppResult<AssistantAgent> {
    match name {
        None | Some("nyxbot") => team::ensure_nyxbot(&state.db, owner).await,
        Some(name) => team::live_specialist(&state.db, owner, name).await,
    }
}

fn agent_display_name(agent: &AssistantAgent) -> String {
    if let Some(display) = agent
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return display.to_owned();
    }
    if agent.is_nyxbot() {
        return "NyxBot".into();
    }
    agent.name.clone()
}

fn review_schedule(spec: &ScheduleSpec) -> AutomationReviewSchedule {
    let description = schedules::compute::description(spec);
    let (kind, expression, timezone, amount, unit, anchor, at) = match &spec.timing {
        ScheduleKind::Cron {
            expression,
            timezone,
        } => (
            "cron",
            Some(expression.clone()),
            Some(timezone.clone()),
            None,
            None,
            None,
            None,
        ),
        ScheduleKind::Every {
            amount,
            unit,
            anchor,
        } => (
            "every",
            None,
            None,
            Some(*amount),
            Some(*unit),
            Some(anchor.to_rfc3339()),
            None,
        ),
        ScheduleKind::At { at } => ("at", None, None, None, None, None, Some(at.to_rfc3339())),
    };
    AutomationReviewSchedule {
        kind: kind.into(),
        description,
        expression,
        timezone,
        amount,
        unit,
        anchor,
        at,
        start: spec.start.map(|value| value.to_rfc3339()),
        end: spec.end.map(|value| value.to_rfc3339()),
        max_runs: spec.max_runs,
        grace_seconds: spec.grace_seconds,
    }
}

async fn review_deliver_to(
    state: &AppState,
    owner: &str,
    deliver_to: &DeliverTo,
) -> AutomationReviewDeliverTo {
    match deliver_to {
        DeliverTo::Thread => AutomationReviewDeliverTo::Thread,
        DeliverTo::Notification => AutomationReviewDeliverTo::Notification,
        DeliverTo::Chat { chat_id } => {
            let (platform, label) = super::nyxbot::chats::chat_display(state, owner, chat_id)
                .await
                .unwrap_or((None, None));
            AutomationReviewDeliverTo::Chat {
                chat_id: chat_id.clone(),
                label,
                platform,
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_review_state(
    label: String,
    status: TriggerStatus,
    source: TriggerSource,
    schedule: Option<&ScheduleSpec>,
    overlap: OverlapPolicy,
    delivery: &TriggerDelivery,
    resolved_agent: Option<&AssistantAgent>,
    deliver_to: Option<AutomationReviewDeliverTo>,
) -> AutomationReviewState {
    match delivery {
        TriggerDelivery::Assistant {
            agent_id,
            thread_policy,
            instruction,
            confirmation_policy,
            ..
        } => AutomationReviewState {
            label,
            status,
            schedule: schedule.map(review_schedule),
            overlap,
            agent_id: Some(agent_id.clone()),
            agent_name: Some(
                resolved_agent
                    .map(agent_display_name)
                    .unwrap_or_else(|| agent_id.clone()),
            ),
            thread_policy: Some(thread_policy.unwrap_or_else(|| {
                resolved_agent.map_or(ThreadPolicy::Dedicated, |agent| {
                    schedules::default_thread_policy(source, agent)
                })
            })),
            instruction: Some(instruction.clone()),
            deliver_to,
            confirmation_policy: Some(*confirmation_policy),
        },
        _ => AutomationReviewState {
            label,
            status,
            schedule: schedule.map(review_schedule),
            overlap,
            agent_id: None,
            agent_name: None,
            thread_policy: None,
            instruction: None,
            deliver_to: None,
            confirmation_policy: None,
        },
    }
}

fn record_field(
    changed_fields: &mut Vec<String>,
    unchanged_fields: &mut Vec<String>,
    field: &str,
    changed: bool,
) {
    if changed {
        changed_fields.push(field.into());
    } else {
        unchanged_fields.push(field.into());
    }
}

pub(crate) async fn prepare_update(
    state: &AppState,
    owner: &str,
    args: &Value,
) -> AppResult<PreparedScheduleUpdate> {
    let settings = crate::services::assistant_settings_service::get(&state.db, owner).await?;
    let zone = settings.timezone.unwrap_or_else(|| "UTC".into());
    let id = args["id"].as_str().unwrap_or_default();
    let current = trigger_service::ensure_actor_can_write(&state.db, owner, id).await?;
    if current.user_id != owner
        || (current.source != TriggerSource::Schedule
            && !matches!(current.delivery, TriggerDelivery::Assistant { .. }))
    {
        return Err(AppError::TriggerNotFound);
    }

    let label = args["label"]
        .as_str()
        .map(trigger_service::validate_label)
        .transpose()?;
    let status = args["paused"].as_bool().map(|paused| {
        if paused {
            TriggerStatus::Disabled
        } else {
            TriggerStatus::Active
        }
    });
    let schedule: Option<ScheduleSpec> = args
        .get("schedule")
        .map(parse::<super::trigger_schedule_dto::ScheduleDto>)
        .transpose()?
        .map(Into::into);
    if let Some(spec) = schedule.as_ref() {
        if current.source != TriggerSource::Schedule {
            return Err(AppError::ValidationError(
                "A webhook source cannot be changed to a schedule".into(),
            ));
        }
        schedules::compute::validate(spec, settings.schedule_minimum_minutes)?;
    }
    let overlap = args
        .get("overlap")
        .map(parse::<OverlapPolicy>)
        .transpose()?;

    let current_agent = match &current.delivery {
        TriggerDelivery::Assistant { agent_id, .. } => {
            team::agent(&state.db, owner, agent_id).await.ok()
        }
        _ => None,
    };

    let mut delivery = current.delivery.clone();
    let mut selected_agent: Option<AssistantAgent> = None;
    if let TriggerDelivery::Assistant {
        agent_id,
        thread_policy,
        instruction,
        deliver_to,
        confirmation_policy,
    } = &mut delivery
    {
        if let Some(name) = args["agent"].as_str() {
            let target = agent(state, owner, Some(name)).await?;
            *agent_id = target.id.clone();
            selected_agent = Some(target);
        }
        if let Some(v) = args.get("thread_policy") {
            *thread_policy = Some(parse(v)?);
        }
        if let Some(v) = args["instruction"].as_str() {
            *instruction = v.into();
        }
        if let Some(v) = args.get("confirmation_policy") {
            *confirmation_policy = parse(v)?;
        }
        if let Some(v) = args.get("deliver_to") {
            *deliver_to = parse(v)?;
        }
    }

    if delivery != current.delivery {
        trigger_service::validate_associations(
            &state.db,
            owner,
            current.user_service_id.as_deref(),
            &delivery,
        )
        .await?;
    }
    super::trigger_scheduler::validate_delivery(state, owner, &delivery).await?;

    let proposed_agent_ref = selected_agent.as_ref().or(current_agent.as_ref());
    let proposed_agent_id = match &delivery {
        TriggerDelivery::Assistant { agent_id, .. }
            if selected_agent.is_some() || delivery != current.delivery =>
        {
            Some(agent_id.clone())
        }
        _ => None,
    };

    let current_raw_deliver_to = match &current.delivery {
        TriggerDelivery::Assistant { deliver_to, .. } => Some(deliver_to),
        _ => None,
    };
    let proposed_raw_deliver_to = match &delivery {
        TriggerDelivery::Assistant { deliver_to, .. } => Some(deliver_to),
        _ => None,
    };

    let current_deliver_to = match current_raw_deliver_to {
        Some(target) => Some(review_deliver_to(state, owner, target).await),
        None => None,
    };
    let proposed_deliver_to = match proposed_raw_deliver_to {
        Some(target) if current_raw_deliver_to == Some(target) => current_deliver_to.clone(),
        Some(target) => Some(review_deliver_to(state, owner, target).await),
        None => None,
    };

    let proposed_label = label.clone().unwrap_or_else(|| current.label.clone());
    let proposed_status = status.unwrap_or(current.status);
    let proposed_schedule_ref = schedule.as_ref().or(current.schedule.as_ref());
    let proposed_overlap = overlap.unwrap_or(current.overlap);

    let current_state = build_review_state(
        current.label.clone(),
        current.status,
        current.source,
        current.schedule.as_ref(),
        current.overlap,
        &current.delivery,
        current_agent.as_ref(),
        current_deliver_to,
    );
    let proposed_state = build_review_state(
        proposed_label,
        proposed_status,
        current.source,
        proposed_schedule_ref,
        proposed_overlap,
        &delivery,
        proposed_agent_ref,
        proposed_deliver_to,
    );

    let mut changed_fields = Vec::new();
    let mut unchanged_fields = Vec::new();
    record_field(
        &mut changed_fields,
        &mut unchanged_fields,
        "label",
        proposed_state.label != current_state.label,
    );
    record_field(
        &mut changed_fields,
        &mut unchanged_fields,
        "paused",
        proposed_state.status != current_state.status,
    );
    if current.source == TriggerSource::Schedule {
        record_field(
            &mut changed_fields,
            &mut unchanged_fields,
            "schedule",
            proposed_schedule_ref != current.schedule.as_ref(),
        );
    }
    let is_assistant = matches!(current.delivery, TriggerDelivery::Assistant { .. });
    if is_assistant {
        record_field(
            &mut changed_fields,
            &mut unchanged_fields,
            "agent",
            proposed_state.agent_id != current_state.agent_id,
        );
        record_field(
            &mut changed_fields,
            &mut unchanged_fields,
            "thread_policy",
            proposed_state.thread_policy != current_state.thread_policy,
        );
        record_field(
            &mut changed_fields,
            &mut unchanged_fields,
            "instruction",
            proposed_state.instruction != current_state.instruction,
        );
        record_field(
            &mut changed_fields,
            &mut unchanged_fields,
            "deliver_to",
            proposed_raw_deliver_to != current_raw_deliver_to,
        );
    }
    record_field(
        &mut changed_fields,
        &mut unchanged_fields,
        "overlap",
        proposed_state.overlap != current_state.overlap,
    );
    if is_assistant
        && (current.source == TriggerSource::Webhook
            || proposed_state.confirmation_policy != current_state.confirmation_policy)
    {
        record_field(
            &mut changed_fields,
            &mut unchanged_fields,
            "confirmation_policy",
            proposed_state.confirmation_policy != current_state.confirmation_policy,
        );
    }

    let review = AutomationUpdateReview {
        trigger_id: current.id.clone(),
        source: current.source,
        base_state_digest: acks::automation_base_state_digest(&current),
        proposed_agent_id,
        changed_fields,
        unchanged_fields,
        current: current_state,
        proposed: proposed_state,
    };

    Ok(PreparedScheduleUpdate {
        current,
        zone,
        label,
        status,
        delivery,
        schedule,
        overlap,
        review,
    })
}

pub(crate) async fn apply_prepared_update(
    state: &AppState,
    owner: &str,
    prepared: PreparedScheduleUpdate,
) -> AppResult<Value> {
    if prepared.current.schedule_state.transfer_setup.is_some() {
        return Err(AppError::Forbidden(
            "Review the transferred automation in Automations first.".into(),
        ));
    }
    let id = prepared.current.id.clone();
    let status = prepared.status;
    let updated = trigger_service::update(
        &state.db,
        &state.encryption_keys,
        &prepared.current,
        trigger_service::UpdateInput {
            label: prepared.label,
            status,
            delivery: Some(prepared.delivery),
            schedule: prepared.schedule,
            overlap: prepared.overlap,
        },
    )
    .await?;
    schedules::audit(
        &state.db,
        owner,
        match status {
            Some(TriggerStatus::Disabled) => "trigger_paused",
            Some(TriggerStatus::Active) => "trigger_resumed",
            None => "trigger_updated",
        },
        mongodb::bson::doc! { "trigger_id": &id },
    )
    .await;
    Ok(json!({
        "schedule": super::triggers::response(state, updated.trigger, &prepared.zone),
        "timezone": prepared.zone,
    }))
}

fn parse<T: serde::de::DeserializeOwned>(v: &Value) -> AppResult<T> {
    serde_json::from_value(v.clone())
        .map_err(|_| AppError::ValidationError("Invalid automation specification".into()))
}

pub(crate) async fn dispatch(
    state: &AppState,
    owner: &str,
    name: &str,
    args: &Value,
) -> AppResult<Value> {
    let mut settings = crate::services::assistant_settings_service::get(&state.db, owner).await?;
    if name == "create_schedule"
        && let Some(zone) = args["owner_timezone"].as_str()
    {
        let before = settings.clone();
        settings = crate::services::assistant_settings_service::update(
            &state.db,
            owner,
            crate::services::assistant_settings_service::Update {
                timezone: Some(zone.into()),
                ..Default::default()
            },
        )
        .await?;
        crate::services::assistant_settings_service::audit(&state.db, owner, &before, &settings)
            .await;
    }
    let zone = settings.timezone.as_deref().unwrap_or("UTC");
    if name == "list_schedules" {
        let (rows, next_cursor) =
            trigger_service::list_schedules_for_owner(&state.db, owner, parse(args)?).await?;
        return Ok(json!({
            "timezone": settings.timezone,
            "schedules": rows.into_iter().map(|t| super::triggers::response(state, t, zone)).collect::<Vec<_>>(),
            "next_cursor": next_cursor,
        }));
    }
    if name == "create_schedule" {
        if settings.timezone.is_none() {
            return Err(AppError::ValidationError("Ask the owner for their IANA timezone and save it in NyxBot settings before scheduling".into()));
        }
        let target = agent(state, owner, args["agent"].as_str()).await?;
        let delivery = TriggerDelivery::Assistant {
            confirmation_policy: args
                .get("confirmation_policy")
                .map(parse)
                .transpose()?
                .unwrap_or_default(),
            agent_id: target.id,
            thread_policy: args.get("thread_policy").map(parse).transpose()?,
            instruction: args["instruction"].as_str().unwrap_or_default().into(),
            deliver_to: args
                .get("deliver_to")
                .map(parse)
                .transpose()?
                .unwrap_or_default(),
        };
        super::trigger_scheduler::validate_delivery(state, owner, &delivery).await?;
        let created = trigger_service::create(
            &state.db,
            &state.encryption_keys,
            trigger_service::CreateInput {
                user_id: owner.into(),
                label: args["label"].as_str().unwrap_or_default().into(),
                user_service_id: None,
                source: TriggerSource::Schedule,
                setup_watch_id: None,
                schedule: Some(
                    parse::<super::trigger_schedule_dto::ScheduleDto>(&args["schedule"])?.into(),
                ),
                overlap: args
                    .get("overlap")
                    .map(parse)
                    .transpose()?
                    .unwrap_or_default(),
                verification: TriggerVerification::Schedule,
                delivery,
            },
        )
        .await?;
        schedules::audit(
            &state.db,
            owner,
            "trigger_created",
            mongodb::bson::doc! {
                "trigger_id": &created.trigger.id,
                "source": "schedule",
                "delivery_type": "assistant",
            },
        )
        .await;
        return Ok(json!({
            "schedule": super::triggers::response(state,created.trigger,zone),
            "timezone": zone,
        }));
    }
    if name == "update_schedule" {
        let prepared = prepare_update(state, owner, args).await?;
        return apply_prepared_update(state, owner, prepared).await;
    }
    let id = args["id"].as_str().unwrap_or_default();
    let current = trigger_service::ensure_actor_can_write(&state.db, owner, id).await?;
    if current.user_id != owner || current.source != TriggerSource::Schedule {
        return Err(AppError::TriggerNotFound);
    }
    match name {
        "delete_schedule" => {
            trigger_service::delete(&state.db, &current).await?;
            schedules::audit(
                &state.db,
                owner,
                "trigger_deleted",
                mongodb::bson::doc! { "trigger_id": id },
            )
            .await;
            Ok(json!({ "deleted": id }))
        }
        "run_schedule_now" => Ok(json!({
            "run": super::triggers::run_response(schedules::enqueue_now(&state.db,&current).await?),
        })),
        _ => Err(AppError::TriggerNotFound),
    }
}

#[cfg(test)]
#[path = "automation_update_review_tests.rs"]
mod tests;

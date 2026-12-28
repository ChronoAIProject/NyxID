//! Follow the first task bound to an authenticated lifecycle receipt. The
//! lifecycle's succeeded status only describes provisioning.
use super::{APPROVAL_EVENT_KIND, CmaOperation, publish_wake, wake_event};
use crate::{
    errors::AppResult,
    models::{
        assistant_conversation::AgentEvent,
        async_service_operation::{AsyncServiceOperation as Watch, COLLECTION_NAME},
    },
    services::{
        assistant_cma_gateway::{CmaGateway, CmaGatewayError},
        async_service_operation::RESULT_BYTES,
    },
};
use chrono::{Duration, Utc};
use mongodb::{
    Database,
    bson::{self, doc},
};
use serde_json::Value;
use zeroize::Zeroizing;

/// Closed projection of the same evidence as cmaInitialTaskOutcome. No text
/// from the task or its transcript is retained on the Agent.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Evidence {
    operation: Option<String>,
    turn: Option<i64>,
    outcome: &'static str,
}

pub(crate) fn evidence(agent: &Value) -> Option<Evidence> {
    let message = agent.get("first_message")?;
    if message["purpose"] != "task" {
        return None;
    }
    let operation = match agent.get("bootstrap") {
        None => None,
        Some(lineage) => Some(super::identifier(lineage["operation_id"].as_str(), None)?),
    };
    let status = agent["status"].as_str()?;
    let outcome = match message["state"].as_str()? {
        "completed" => "completed",
        "failed" => "failed",
        "recovery_required" => "needs_attention",
        "queued" | "dispatch_fenced" | "write_confirmed" | "execution_observed" => match status {
            "failed" | "stopped" | "deleted" => "needs_attention",
            "waiting_approval" => "waiting_approval",
            _ => "pending",
        },
        _ => return None,
    };
    Some(Evidence {
        operation,
        turn: message["turn_sequence"].as_i64().filter(|n| *n > 0),
        outcome,
    })
}

pub(crate) struct ResultData {
    pub reason: &'static str,
    pub answer: Option<Zeroizing<String>>,
}

fn event_id(watch: &str) -> String {
    uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        format!("nyxid:cma-first-approval:{watch}").as_bytes(),
    )
    .to_string()
}

pub(crate) fn is_notice(event: &AgentEvent, watch: &str) -> bool {
    event.kind == APPROVAL_EVENT_KIND && event.id == event_id(watch)
}

pub(super) async fn observe(
    db: &Database,
    gateway: &dyn CmaGateway,
    watch: &Watch,
    cma: &CmaOperation,
    agent: &str,
    task: Evidence,
    observation: &mut super::Observation,
) -> AppResult<()> {
    if task.operation.is_some() && task.operation != watch.operation_id {
        return Ok(());
    }
    let outcome = task.outcome;
    observation.awaiting_activity = true;
    if outcome == "waiting_approval" {
        if cma.first_task.as_deref() != Some(outcome) {
            let event = wake_event(
                watch,
                event_id(&watch.id),
                format!(
                    "The first task on CMA Agent {agent} needs approval. Tell the user which task is waiting. Check its current approval details before any action. Do not infer permission or start a replacement task."
                ),
            );
            observation.wake_enqueued = publish_wake(
                db,
                watch,
                cma,
                doc! {"cma.first_task":{"$ne":outcome}},
                doc! {"cma.first_task":outcome},
                vec![event],
            )
            .await?;
        }
        return Ok(());
    }

    let collection = db.collection::<bson::Document>(COLLECTION_NAME);
    let mut filter = crate::services::async_service_operation::lease_filter(watch);
    filter.extend(doc! {"user_id":&watch.user_id,"cma.agent_id":agent,"cma.checked_at":cma.checked_at.map(bson::DateTime::from_chrono)});
    // The Agent and transcript are independent reads. Record the first
    // terminal observation before reading the transcript so another replica
    // or a slow read cannot restart the grace period.
    let terminal = matches!(outcome, "completed" | "failed");
    let seen = cma.first_task_terminal_at.unwrap_or_else(Utc::now);
    let mut fields = doc! {"cma.first_task":outcome};
    if terminal && cma.first_task_terminal_at.is_none() {
        fields.insert(
            "cma.first_task_terminal_at",
            bson::DateTime::from_chrono(seen),
        );
    }
    if collection
        .update_one(filter.clone(), doc! {"$set":fields})
        .await?
        .matched_count
        == 0
    {
        return Ok(());
    }
    let result = match outcome {
        "needs_attention" => ResultData::without_answer("operation_failed"),
        "completed" | "failed" => {
            let Some(result) = read_result(gateway, &watch.user_id, agent, task, seen).await else {
                return Ok(());
            };
            result
        }
        _ => return Ok(()),
    };
    if result.reason == "operation_cancelled" {
        collection
            .update_one(filter, doc! {"$set":{"cma.first_task":"cancelled"}})
            .await?;
    }
    observation.first_task = Some(result);
    Ok(())
}

impl ResultData {
    fn without_answer(reason: &'static str) -> Self {
        Self {
            reason,
            answer: None,
        }
    }
}

async fn read_result(
    gateway: &dyn CmaGateway,
    owner: &str,
    agent: &str,
    task: Evidence,
    seen: chrono::DateTime<Utc>,
) -> Option<ResultData> {
    let failure = task.outcome == "failed";
    let fallback = || {
        ResultData::without_answer(if failure {
            "operation_failed"
        } else {
            "result_unavailable"
        })
    };

    // No other turn, including the most recent one, can supply this answer.
    let turn = if let Some(sequence) = task.turn {
        match gateway.get_transcript(owner, agent, None).await {
            Ok(transcript) => transcript
                .turns
                .into_iter()
                .find(|turn| turn.turn_sequence == sequence),
            Err(CmaGatewayError::Timeout | CmaGatewayError::Unavailable) => None,
            Err(_) => return Some(fallback()),
        }
    } else {
        None
    };
    let missing = || (Utc::now() >= seen + Duration::seconds(60)).then(fallback);
    let Some(turn) = turn else {
        return missing();
    };
    match turn.status.as_str() {
        "active" | "unknown" => missing(),
        "interrupted" if failure => Some(ResultData::without_answer("operation_cancelled")),
        "completed" if !failure => {
            let Some(last) = turn
                .messages
                .into_iter()
                .rev()
                .find(|m| m.role == "assistant")
            else {
                return missing();
            };
            match last.content {
                Value::String(text) if text.len() > RESULT_BYTES => {
                    Some(ResultData::without_answer("result_too_large"))
                }
                Value::String(text) if !text.trim().is_empty() => Some(ResultData {
                    reason: "completed",
                    answer: Some(Zeroizing::new(text)),
                }),
                _ => missing(),
            }
        }
        _ => Some(fallback()),
    }
}

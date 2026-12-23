//! Usage evidence only. Never issue an extra billing operation.
use super::*;
use crate::models::usage_meter::{self, BillingLayer, UsageMeterRow, UsageStatus};
use futures::TryStreamExt;

fn micros(pico: i128) -> AppResult<u64> {
    let value = u128::try_from(pico)
        .map_err(|_| invalid())?
        .div_ceil(1_000_000);
    value.try_into().map_err(|_| invalid())
}

pub(super) async fn snapshot(db: &Database, row: &Run) -> AppResult<Option<Usage>> {
    let (Some(thread), Some(turn)) = (&row.conversation_id, &row.turn_id) else {
        return Ok(None);
    };
    let (mut usage, mut pending) = evidence(db, row, thread, turn).await?;
    if row.phase == "settled" {
        // Finalization can trail the last frame. Only read local billing
        // evidence. Never extend a turn or make a new debit to fill a gap.
        let until = tokio::time::Instant::now() + limits::METER_GRACE;
        while pending && tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(250)).await;
            (usage, pending) = evidence(db, row, thread, turn).await?;
        }
        if pending || usage.is_none() {
            tracing::warn!("Guild run has incomplete metering evidence");
        }
    }
    Ok(usage)
}

async fn evidence(
    db: &Database,
    row: &Run,
    thread: &str,
    turn: &str,
) -> AppResult<(Option<Usage>, bool)> {
    let mut rows = db
        .collection::<UsageMeterRow>(usage_meter::COLLECTION_NAME)
        .find(doc! {
            "billing_owner_id":&row.user_id,"turn_usage.conversation_id":thread,
            "turn_usage.turn_id":{"$in":row.previous_turns.iter().map(String::as_str).chain([turn]).collect::<Vec<_>>()},"turn_usage.agent_id":&row.agent_id,
            "created_at":{"$gte":row.created_at}
        })
        .await?;
    let mut spend = 0_i128;
    let mut tokens = std::collections::HashSet::new();
    let mut usage = Usage::default();
    let mut found = false;
    let mut pending = false;
    while let Some(meter) = rows.try_next().await? {
        if !(meter.status == UsageStatus::Finalized
            || (meter.status == UsageStatus::DeadLetter && meter.forwarded))
        {
            pending |= matches!(meter.status, UsageStatus::Reserved | UsageStatus::Forwarded);
            continue;
        }
        found = true;
        if let Some(f) = meter.funding.as_ref() {
            if let Some(cost) = f.total_charge.filter(|_| f.settled) {
                spend = spend.checked_add(cost.pico()).ok_or_else(invalid)?;
            } else {
                pending = true
            }
        }
        if meter.layer == BillingLayer::Platform
            && let Some(t) = meter.token_breakdown
            && tokens.insert(meter.billing_request_id)
        {
            usage.input_tokens = usage
                .input_tokens
                .checked_add(t.prompt_tokens.try_into().map_err(|_| invalid())?)
                .ok_or_else(invalid)?;
            usage.output_tokens = usage
                .output_tokens
                .checked_add(t.completion_tokens.try_into().map_err(|_| invalid())?)
                .ok_or_else(invalid)?;
        }
    }
    usage.spend_micros = micros(spend)?;
    Ok((found.then_some(usage), pending))
}

#[cfg(test)]
#[test]
fn rounds_only_the_cumulative_charge() {
    assert_eq!(micros(1 + 999_999).unwrap(), 1);
    assert_eq!(micros(1_000_001).unwrap(), 2);
    assert!(micros(i128::MAX).is_err());
    assert!(micros(-1).is_err());
}

//! Usage evidence only. Never issue an extra billing operation.
use super::*;
use crate::models::guild_run::EarlierUsage;
use crate::models::usage_meter::{self, BillingLayer, UsageMeterRow, UsageStatus};
use futures::TryStreamExt;

// An expired lease cannot accept a final usage report. The next exact
// claim carries the workspace's authoritative high-water marks (at most 20
// ended runs). Bind only to our own meter identities, never remote text.
pub(super) async fn earlier(
    db: &Database,
    row: &Run,
    b: &Briefing,
) -> AppResult<Vec<EarlierUsage>> {
    let prior: Vec<_> = b
        .earlier_runs
        .iter()
        .rev()
        .take(20)
        .take_while(|r| r.state != RunState::Submitted)
        .filter(|r| {
            r.work_item_id == b.work_item.id
                && r.fence.0 < b.run.fence.0
                && r.holder == b.run.holder
                && r.runtime_id == b.run.runtime_id
                && r.state != RunState::Active
        })
        .collect();
    if prior.is_empty() {
        return Ok(vec![]);
    }
    let mut rows = jobs(db)
        .find(doc! {
            "user_id":&row.user_id,"workspace_id":&row.workspace_id,"item":&row.item,
            "agent_id":&row.agent_id,"runtime_id":&row.runtime_id,"remote_id":&row.remote_id,
            "phase":"ended","run_id":{"$in":prior.iter().map(|r|r.id.as_str()).collect::<Vec<_>>()}
        })
        .await?;
    let mut result = Vec::new();
    while let Some(local) = rows.try_next().await? {
        let Some(r) = prior.iter().find(|r| {
            Some(r.id.as_str()) == local.run_id.as_deref()
                && i64::try_from(r.fence.0).ok() == local.fence
        }) else {
            continue;
        };
        // Earlier reports can include balances from still older claims. If
        // any baseline is hidden or externally reported, don't reconstruct
        // that chain from local charges and risk reporting it twice.
        let Some(spend_micros) = r.usage.spend_micros.filter(|_| r.spend_reporter.is_none()) else {
            return Ok(vec![]);
        };
        result.push(EarlierUsage {
            conversation_id: local.conversation_id,
            turn_id: local.turn_id,
            previous_turns: local.previous_turns,
            created_at: local.created_at,
            input_tokens: r.usage.input_tokens,
            output_tokens: r.usage.output_tokens,
            spend_micros,
        });
    }
    Ok(result)
}

fn micros(pico: i128) -> AppResult<u64> {
    let value = u128::try_from(pico)
        .map_err(|_| invalid())?
        .div_ceil(1_000_000);
    value.try_into().map_err(|_| invalid())
}

pub(super) async fn snapshot(db: &Database, row: &Run) -> AppResult<Option<Usage>> {
    let mut turns = Vec::new();
    if let (Some(thread), Some(turn)) = (&row.conversation_id, &row.turn_id) {
        for id in row.previous_turns.iter().chain([turn]) {
            turns.push(meter_filter(thread, id, row.created_at));
        }
    }
    for earlier in &row.earlier_usage {
        if let (Some(thread), Some(turn)) = (&earlier.conversation_id, &earlier.turn_id) {
            for id in earlier.previous_turns.iter().chain([turn]) {
                turns.push(meter_filter(thread, id, earlier.created_at));
            }
        }
    }
    if turns.is_empty() {
        return Ok(None);
    }
    let (mut usage, mut pending) = evidence(db, row, &turns).await?;
    if row.phase == "settled" {
        // Finalization can trail the last frame. Only read local billing
        // evidence. Never extend a turn or make a new debit to fill a gap.
        let until = tokio::time::Instant::now() + limits::METER_GRACE;
        while pending && tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(250)).await;
            (usage, pending) = evidence(db, row, &turns).await?;
        }
        if pending || usage.is_none() {
            tracing::warn!("Guild run has incomplete metering evidence");
        }
    }
    Ok(usage)
}

fn meter_filter(thread: &str, turn: &str, created_at: DateTime) -> Document {
    doc! {"turn_usage.conversation_id":thread,"turn_usage.turn_id":turn,"created_at":{"$gte":created_at}}
}

async fn evidence(
    db: &Database,
    row: &Run,
    turns: &[Document],
) -> AppResult<(Option<Usage>, bool)> {
    let filter = doc! {
        "billing_owner_id":&row.user_id,"turn_usage.agent_id":&row.agent_id,
        "$or":turns.to_vec()
    };
    totals(db, filter, row.external_spend_reporter, &row.earlier_usage).await
}

pub(in crate::services::guild) async fn answer_usage(
    db: &Database,
    row: &crate::models::guild_answer::Job,
    external: bool,
) -> AppResult<Option<Usage>> {
    if row.turns.is_empty() {
        return Ok(None);
    }
    let until = tokio::time::Instant::now() + limits::METER_GRACE;
    loop {
        let ids: Vec<_> = row
            .turns
            .iter()
            .flat_map(|id| {
                [
                    id.clone(),
                    format!("models-{id}"),
                    format!("retry-models-{id}"),
                ]
            })
            .collect();
        let filter = doc! {"billing_owner_id":&row.user_id,"billing_request_id":{"$in":ids}};
        let (usage, pending) = totals(db, filter, external, &[]).await?;
        if !pending || tokio::time::Instant::now() >= until {
            return Ok(usage);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn totals(
    db: &Database,
    filter: Document,
    external: bool,
    earlier: &[EarlierUsage],
) -> AppResult<(Option<Usage>, bool)> {
    let mut rows = db
        .collection::<UsageMeterRow>(usage_meter::COLLECTION_NAME)
        .find(filter)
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
    if !external {
        usage.spend_micros = micros(spend)?;
    }
    for previous in earlier {
        usage.spend_micros = usage.spend_micros.saturating_sub(previous.spend_micros);
        usage.input_tokens = usage.input_tokens.saturating_sub(previous.input_tokens);
        usage.output_tokens = usage.output_tokens.saturating_sub(previous.output_tokens);
    }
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

//! A trigger has a last firing time but no work item ID. Never associate
//! an older result (or a skipped firing) with a more recent one.
use super::*;
use futures::{StreamExt, stream};
use guild_client::contract::{
    event::{EventBody, EventSlice},
    operation::{EventOrder, EventQuery},
    trigger::FiringOutcome,
};
use std::collections::HashMap;

async fn fired(
    reader: &Reader<'_>,
    ws: &WorkspaceId,
    rows: &[Schedule],
) -> Result<HashMap<TriggerId, WorkItemId>> {
    let mut result = HashMap::new();
    let mut before = None;
    let count = rows.iter().filter(|s| s.last_fired_at.is_some()).count();
    for _ in 0..4 {
        if result.len() == count {
            break;
        }
        let mut request = call(reader.state, "listEvents", Some(ws), None)?;
        request.request = request.request.query(&EventQuery {
            kind: Some("trigger.fired".into()),
            order: Some(EventOrder::Newest),
            limit: Some(200),
            before,
            ..Default::default()
        });
        let page: EventSlice = reader.get(request).await?;
        if page.items.len() + page.unknown.len() > 200
            || page.more && (page.through.get() == 0 || before.is_some_and(|p| page.through >= p))
        {
            return Err(Error::Unavailable);
        }
        let mut last = before;
        for event in page.items {
            if &event.workspaceid != ws
                || last.is_some_and(|p| event.sequence >= p)
                || event.sequence < page.through
            {
                return Err(Error::Unavailable);
            }
            last = Some(event.sequence);
            if let EventBody::TriggerFiredEvent(f) = event.body
                && matches!(f.outcome, FiringOutcome::Created | FiringOutcome::Started)
                && let Some(item) = f.work_item_id
                && rows.iter().any(|s| {
                    s.id == f.id
                        && s.last_fired_at == Some(f.fired_for)
                        && (f.outcome == FiringOutcome::Created
                            || matches!(s.source, TriggerSource::Github(_)))
                })
            {
                result.entry(f.id).or_insert(item);
            }
        }
        if !page.more {
            break;
        }
        before = Some(page.through);
    }
    Ok(result)
}

#[derive(Deserialize)]
struct Last {
    id: WorkItemId,
    key: String,
    created_by: Actor,
    originator: MemberId,
    status: Status,
    result: Option<Submission>,
    failure: Option<Failure>,
    input: Option<Value>,
}

async fn last(
    reader: &Reader<'_>,
    ws: &WorkspaceId,
    s: &Schedule,
    id: &WorkItemId,
) -> Result<Value> {
    let item: Last = reader
        .get(call(
            reader.state,
            "getWorkItem",
            Some(ws),
            Some(Resource::Item(id)),
        )?)
        .await?;
    if &item.id != id
        || item.created_by != Actor::Trigger(s.id.clone())
        || item.originator != s.originator
    {
        return Err(Error::Unavailable);
    }
    if let TriggerSource::Github(source) = &s.source {
        let input = item.input.ok_or(Error::Unavailable)?;
        if !input["repository"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case(&source.repository))
        {
            return Err(Error::Unavailable);
        }
        let number = input["number"]
            .as_u64()
            .filter(|n| (1..=9_007_199_254_740_991).contains(n))
            .ok_or(Error::Unavailable)?;
        let outcome = if item.status == Status::Backlog {
            "waiting"
        } else {
            "created"
        };
        return Ok(
            json!({"id":id,"key":item.key,"status":item.status,"issue":number,"outcome":outcome}),
        );
    }
    let summary = item
        .failure
        .map(|f| f.message)
        .or_else(|| item.result.map(|r| r.summary));
    Ok(json!({"id":id,"key":item.key,"status":item.status,
        "summary":summary.map(|v|v.chars().take(320).collect::<String>())}))
}

pub(super) async fn attach(
    reader: &Reader<'_>,
    ws: &WorkspaceId,
    schedules: &[Schedule],
    rows: &mut [Value],
) {
    // A slow or incomplete history must not take away schedule controls.
    let _ = tokio::time::timeout(Duration::from_secs(6), async {
        let Ok(ids) = fired(reader, ws, schedules).await else {
            return;
        };
        let mut tasks = Vec::new();
        for (i, s) in schedules.iter().enumerate() {
            if let Some(id) = ids.get(&s.id) {
                tasks.push(async move { (i, last(reader, ws, s, id).await) });
            }
        }
        let mut reads = stream::iter(tasks).buffer_unordered(4);
        while let Some((i, result)) = reads.next().await {
            if let Ok(item) = result {
                rows[i]["last"] = item;
            }
        }
    })
    .await;
}

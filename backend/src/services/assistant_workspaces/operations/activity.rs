//! History and cost projections. Keep event payloads and hidden amounts upstream.
use guild_client::contract::{
    ask::StopReason,
    common::{Assignee, Party, Sequence},
    event::{ActorType, Event, EventBody, EventSlice},
    ids::{AgentId, DepartmentId, MemberId, WorkItemId, WorkspaceId},
    lifecycle::{Cause, Status},
    operation::{EventOrder, EventQuery},
    org::{PeriodUse, PeriodUseQuery},
    usage::{
        MOST_USAGE_DAYS, MOST_WORK_STATS_ITEMS, UsageBy, UsageQuery, UsageReport, WorkStatsBy,
        WorkStatsQuery, WorkStatsReport,
    },
};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Value, json};

use super::{AppState, Error, PAGE_SIZE, Person, Read, Result, View, call, map::check_page, parse};

pub(super) fn held<S: Serializer>(
    limit: &Option<guild_client::contract::work::UsedUpLimit>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    limit.as_ref().map(hold).serialize(s)
}

pub(super) fn hold(limit: &guild_client::contract::work::UsedUpLimit) -> Value {
    json!({"reason":limit.reason,"agent_id":limit.agent_id,"department_id":limit.department_id,
        "work_item_id":limit.work_item_id,"limit":limit.limit.to_string(),
        "used":limit.used.map(|v| v.to_string()),"resets_at":limit.resets_at})
}

// Do not round a large integer to the nearest JavaScript number.
fn decimal<S: Serializer>(n: &Option<u64>, s: S) -> std::result::Result<S::Ok, S::Error> {
    n.map(|n| n.to_string()).serialize(s)
}

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Ceilings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_depth: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_children: Option<u32>,
    #[serde(default)]
    pub period_seconds: Option<u32>,
    #[serde(default)]
    pub max_runs_per_period: Option<u32>,
    #[serde(
        default,
        rename(deserialize = "max_spend_micros_per_period"),
        serialize_with = "decimal"
    )]
    pub(super) period: Option<u64>,
    #[serde(
        default,
        rename(deserialize = "max_spend_micros_per_root"),
        serialize_with = "decimal"
    )]
    pub(super) goal: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    Created,
    Assigned,
    Started,
    Message,
    Asked,
    Answered,
    HandedOff,
    Waiting,
    Finished,
    Failed,
    Limit,
    Access,
}

pub(super) async fn read(state: &AppState, person: Person, q: Read) -> Result<Value> {
    let ws = q.workspace.ok_or(Error::Invalid)?;
    let dates = (q.by, q.from, q.to);
    let history = q.agent.is_some() || q.root.is_some() || q.kind.is_some();
    if q.item.is_some()
        || (!matches!(q.view, View::WorkStats) && (q.all.is_some() || q.limit.is_some()))
    {
        return Err(Error::Invalid);
    }
    match q.view {
        View::Activity if dates == (None, None, None) && q.department.is_none() => {
            let before = q
                .cursor
                .map(Sequence::try_from)
                .transpose()
                .map_err(|_| Error::Invalid)?;
            // Only narrow by type if there is exactly one source. For example
            // assignment can be an edit or a move, both shared with other kinds.
            let kind = match q.kind {
                Some(Kind::Message) => Some("guidance.sent".into()),
                Some(Kind::Asked) => Some("ask.created".into()),
                Some(Kind::Answered) => Some("ask.answered".into()),
                Some(
                    Kind::Started | Kind::HandedOff | Kind::Waiting | Kind::Finished | Kind::Failed,
                ) => Some("work_item.moved".into()),
                _ => None,
            };
            let query = EventQuery {
                order: Some(EventOrder::Newest),
                before,
                root_id: q.root,
                agent_id: q.agent,
                kind,
                limit: Some(PAGE_SIZE as u32),
                ..Default::default()
            };
            let mut request = call(state, "listEvents", Some(&ws), None)?;
            request.request = request.request.query(&query);
            let mut page = events(&ws, before, q.kind, &request.send(state, person).await?)?;
            use crate::services::guild::capacity::{Surface, annotate};
            Box::pin(annotate(
                state,
                ws.as_str(),
                Some(&person.user.to_string()),
                Surface::Activity,
                &mut page,
            ))
            .await?;
            Ok(page)
        }
        View::WorkStats if !history && q.department.is_none() => {
            let by = match q.by {
                Some(UsageBy::Agent) => WorkStatsBy::Agent,
                Some(UsageBy::Department) => WorkStatsBy::Department,
                _ => return Err(Error::Invalid),
            };
            let query = WorkStatsQuery {
                by,
                from: q.from,
                to: q.to,
                all: q.all.filter(|all| *all),
                id: None,
                limit: Some(q.limit.unwrap_or(PAGE_SIZE as u32)),
                cursor: q.cursor,
            };
            let page = work_stats(state, &ws, person.bearer(state).await?, &query).await?;
            person.check(state).await?;
            Ok(page)
        }
        View::Usage if !history && q.department.is_none() => {
            let (Some(by), Some(from), Some(to)) = dates else {
                return Err(Error::Invalid);
            };
            let days = from.0.duration_until(to.0).as_hours() / 24 + 1;
            if !(1..=MOST_USAGE_DAYS).contains(&days) {
                return Err(Error::Invalid);
            }
            let query = UsageQuery {
                by,
                from,
                to,
                id: None,
                limit: Some(PAGE_SIZE as u32),
                cursor: q.cursor,
            };
            let mut request = call(state, "getUsage", Some(&ws), None)?;
            request.request = request.request.query(&query);
            let usage = parse(&request.send(state, person).await?)?;
            let page = Box::pin(super::cost::Reader::Page(state, person).report(
                state,
                &person.user.to_string(),
                &ws,
                &query,
                &usage,
            ))
            .await?;
            if by == UsageBy::Agent {
                person.check(state).await?;
            }
            Ok(page)
        }
        View::PeriodUse if !history && dates == (None, None, None) && q.cursor.is_none() => {
            let query = PeriodUseQuery {
                department_id: q.department,
            };
            let mut request = call(state, "getPeriodUse", Some(&ws), None)?;
            request.request = request.request.query(&query);
            period(
                query.department_id.as_ref(),
                &request.send(state, person).await?,
            )
        }
        _ => Err(Error::Invalid),
    }
}

pub(super) const WORK_STATS: &str = "getWorkStats";

pub(super) async fn work_stats(
    state: &AppState,
    ws: &WorkspaceId,
    bearer: reqwest::header::HeaderValue,
    query: &WorkStatsQuery,
) -> Result<Value> {
    let limit = query
        .limit
        .filter(|n| (1..=200).contains(n))
        .ok_or(Error::Invalid)?;
    match (query.from, query.to) {
        (None, None) => {}
        (Some(from), Some(to)) if from <= to && query.all.is_none() => {}
        _ => return Err(Error::Invalid),
    }
    let mut request = call(state, WORK_STATS, Some(ws), None)?;
    request.request = request.request.query(query);
    let page: WorkStatsReport = match request
        .send_checked(bearer, None, Some(super::ResponseContext::WorkStats))
        .await
    {
        Ok(bytes) => parse(&bytes)?,
        Err(Error::Reason(_, status @ ("unavailable" | "range_too_large"))) => {
            return Ok(json!({"status":status}));
        }
        Err(error) => return Err(error),
    };
    if page.items.len() > limit as usize
        || page
            .next_cursor
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 512 || Some(s) == query.cursor.as_ref())
        || page.items.windows(2).any(|pair| pair[0].id >= pair[1].id)
    {
        return Err(Error::Unavailable);
    }
    let mut count = 0_u64;
    let mut rows = Vec::with_capacity(page.items.len());
    for row in page.items {
        let valid = row.id == "unattributed"
            || match query.by {
                WorkStatsBy::Agent => AgentId::try_from(row.id.clone()).is_ok(),
                WorkStatsBy::Department => DepartmentId::try_from(row.id.clone()).is_ok(),
            };
        count += [row.completed, row.failed, row.canceled, row.rejected]
            .into_iter()
            .map(u64::from)
            .sum::<u64>();
        if !valid
            || count > MOST_WORK_STATS_ITEMS as u64
            || row.timed > row.completed
            || [row.mean_ms, row.median_ms].iter().any(|ms| match ms {
                Some(ms) => *ms < 0.0 || row.timed == 0,
                None => row.timed != 0,
            })
        {
            return Err(Error::Unavailable);
        }
        rows.push(
            json!({"id":row.id,"name":row.name,"completed":row.completed,"timed":row.timed,
            "failed":row.failed,"canceled":row.canceled,"rejected":row.rejected,
            "mean_ms":row.mean_ms,"median_ms":row.median_ms}),
        );
    }
    Ok(json!({"status":"ok","items":rows,"next_cursor":page.next_cursor}))
}

pub(super) fn usage(ws: &WorkspaceId, query: &UsageQuery, page: &UsageReport) -> Result<Value> {
    if query
        .limit
        .is_some_and(|limit| page.items.len() > limit as usize)
    {
        return Err(Error::Unavailable);
    }
    check_page(
        page.items.len(),
        page.next_cursor.as_deref(),
        query.cursor.as_deref(),
    )?;
    let mut rows = Vec::new();
    for row in &page.items {
        let valid = match query.by {
            UsageBy::Workspace => row.id == ws.as_str() && rows.is_empty(),
            UsageBy::Department => DepartmentId::try_from(row.id.clone()).is_ok(),
            UsageBy::Root => WorkItemId::try_from(row.id.clone()).is_ok(),
            UsageBy::Agent => AgentId::try_from(row.id.clone()).is_ok(),
        };
        if !valid {
            return Err(Error::Unavailable);
        }
        rows.push(json!({
            "id":row.id, "key":row.key, "name":row.name,
            "spend_micros":row.spend_micros.map(|v|v.to_string()),
            "runs":row.runs.to_string(), "runs_of_unknown_cost":row.runs_of_unknown_cost.to_string(),
        }));
    }
    Ok(json!({"items":rows,"counted_since":page.counted_since,"next_cursor":page.next_cursor}))
}

fn period(department: Option<&DepartmentId>, bytes: &[u8]) -> Result<Value> {
    let page: PeriodUse = parse(bytes)?;
    if page.limits.len() > PAGE_SIZE {
        return Err(Error::Unavailable);
    }
    let mut rows = Vec::new();
    for meter in page.limits {
        if meter.period_seconds == 0
            || (meter.department_id.is_some() && meter.department_id.as_ref() != department)
        {
            return Err(Error::Unavailable);
        }
        let daily = matches!(
            meter.reason,
            StopReason::SpendPerDay | StopReason::RunsPerDay
        );
        let metric = match meter.reason {
            StopReason::SpendPerPeriod | StopReason::SpendPerDay => "spend",
            StopReason::RunsPerPeriod | StopReason::RunsPerDay => "runs",
            _ => "unknown",
        };
        rows.push(json!({
            "department":meter.department_id, "daily":daily, "metric":metric, "seconds":meter.period_seconds,
            "limit":meter.limit.to_string(), "used":meter.used.map(|u|u.to_string()),
            "left":meter.used.map(|u|meter.limit.saturating_sub(u).to_string()),
            "used_up":meter.used_up,"next_room_at":meter.next_room_at,"resets_at":meter.resets_at,
        }));
    }
    Ok(json!({"limits":rows,"used_up":page.used_up,"resets_at":page.resets_at}))
}

// An agent or member can be named from the board. A runtime ID, external
// reference or trigger is never a person.
fn actor(event: &Event) -> Option<Party> {
    if event.actortype == ActorType::Unknown {
        return None;
    }
    // Worker calls can name the product as the actor. The run or ask
    // identifies who actually did this work.
    match &event.body {
        EventBody::WorkItemMoved(e)
            if matches!(
                e.cause,
                Cause::Claim
                    | Cause::Submit
                    | Cause::SubmitForReview
                    | Cause::HandOff
                    | Cause::PermanentFailure
                    | Cause::RetryableFailure
                    | Cause::Pause
            ) && let Some(run) = &e.run =>
        {
            return Some(run.holder.clone());
        }
        EventBody::AskAnswered(e) if e.answered_by.is_some() => return e.answered_by.clone(),
        EventBody::AskCreated(e) => match &e.from {
            super::Actor::Agent(id) => return Some(Party::Agent(id.clone())),
            super::Actor::Member(id) => return Some(Party::Member(id.clone())),
            _ => {}
        },
        _ => {}
    }
    let id = event.actorid.clone()?;
    match event.actortype {
        ActorType::Member => Some(Party::Member(MemberId::try_from(id).ok()?)),
        ActorType::Agent => Some(Party::Agent(AgentId::try_from(id).ok()?)),
        _ => None,
    }
}

fn describe(body: &EventBody) -> Option<(Kind, Option<&WorkItemId>, Option<Assignee>)> {
    use EventBody as B;
    let row = match body {
        B::GuidanceSent(e) => (
            Kind::Message,
            Some(&e.work_item_id),
            crate::services::guild::recipient(&e.recipient, &e.to).map(|p| match p {
                Party::Agent(id) => Assignee::Agent(id),
                Party::Member(id) => Assignee::Member(id),
            }),
        ),
        B::WorkItemCreated(e) => (
            Kind::Created,
            Some(&e.work_item.id),
            e.work_item.assignee.clone(),
        ),
        B::WorkItemUpdated(e) if e.fields.iter().any(|s| s == "assignee") => (
            Kind::Assigned,
            Some(&e.work_item.id),
            e.work_item.assignee.clone(),
        ),
        B::WorkItemMoved(e) => {
            let kind = match e.cause {
                Cause::Claim => Kind::Started,
                Cause::HandOff => Kind::HandedOff,
                Cause::Reassign => Kind::Assigned,
                Cause::LimitReached => Kind::Limit,
                Cause::PermanentFailure | Cause::RetryableFailure => Kind::Failed,
                _ => match e.work_item.status {
                    Status::Waiting | Status::InReview => Kind::Waiting,
                    Status::Completed => Kind::Finished,
                    Status::Failed => Kind::Failed,
                    _ => return None,
                },
            };
            let target = if matches!(kind, Kind::Assigned | Kind::HandedOff) {
                e.work_item.assignee.clone()
            } else {
                None
            };
            (kind, Some(&e.work_item.id), target)
        }
        B::AskCreated(e) => (
            Kind::Asked,
            e.work_item_id.as_ref(),
            Some(match &e.to {
                Party::Member(id) => Assignee::Member(id.clone()),
                Party::Agent(id) => Assignee::Agent(id.clone()),
            }),
        ),
        B::AskAnswered(e) => (Kind::Answered, e.work_item_id.as_ref(), None),
        B::LimitReached(e) => (
            Kind::Limit,
            e.root_id.as_ref(),
            e.department_id.clone().map(Assignee::Department),
        ),
        B::MemberUpdated(e) => (
            Kind::Access,
            None,
            Some(Assignee::Member(e.change.id.clone())),
        ),
        B::AgentUpdated(e) if e.change.fields.iter().any(|s| s == "access") => (
            Kind::Access,
            None,
            Some(Assignee::Agent(e.change.id.clone())),
        ),
        B::WorkspaceUpdated(e) if e.change.fields.iter().any(|s| s == "organization_access") => {
            (Kind::Access, None, None)
        }
        B::ConnectionUpdated(_) => (Kind::Access, None, None),
        B::WorkspaceCreated(_) => (Kind::Created, None, None),
        B::DepartmentCreated(e) => (
            Kind::Created,
            None,
            Some(Assignee::Department(e.change.id.clone())),
        ),
        _ => return None,
    };
    Some(row)
}

fn events(
    ws: &WorkspaceId,
    before: Option<Sequence>,
    filter: Option<Kind>,
    bytes: &[u8],
) -> Result<Value> {
    // EventSlice separates unknown events. Count them against the bound,
    // and advance through the scanned range even if none can be displayed.
    let page: EventSlice = parse(bytes)?;
    if page.items.len() + page.unknown.len() > PAGE_SIZE
        || page.work_items.len() > PAGE_SIZE
        || (page.more && (page.through.get() == 0 || before.is_some_and(|at| page.through >= at)))
    {
        return Err(Error::Unavailable);
    }
    let mut rows = Vec::new();
    let mut previous = before;
    for event in &page.items {
        if &event.workspaceid != ws
            || previous.is_some_and(|at| event.sequence >= at)
            || event.sequence < page.through
        {
            return Err(Error::Unavailable);
        }
        previous = Some(event.sequence);
        let Some((kind, id, target)) = describe(&event.body) else {
            continue;
        };
        if filter.is_some_and(|wanted| kind != wanted) {
            continue;
        }
        let item = id.and_then(|id| page.work_items.iter().find(|w| &w.id == id));
        if id.is_some() && item.is_none() {
            continue;
        }
        rows.push(
            json!({"position":event.sequence,"time":event.time,"kind":kind,
            "actor":actor(event),"target":target,"item":item}),
        );
    }
    Ok(json!({"items":rows,"next_cursor":page.more.then_some(page.through)}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::assistant_workspaces::tests::WS;

    #[test]
    fn translates_status_changes_and_rejects_wrong_workspaces_and_repeated_positions() {
        let ws = WorkspaceId::try_from(WS.to_owned()).unwrap();
        let id = "wrk_00000000000000000000000000";
        let member = "mem_00000000000000000000000000";
        let agent = "agt_00000000000000000000000000";
        let event = |cause: &str, status: &str| {
            json!({
                "id":"evt_00000000000000000000000000", "type":"work_item.moved",
                "specversion":"1.0","source":"","subject":id,"time":"2026-12-24T01:00:00Z",
                "datacontenttype":"application/json","dataschema":"","workspaceid":WS,
                "sequence":"0000000000000000002","actortype":"runtime",
                "data":{"work_item":{"id":id,"key":"A-1","status":status,"root_id":id,"revision":1,
                        "originator":member,"priority":"normal","assignee":{"type":"agent","id":agent}},
                    "from":"working","cause":cause,"run":{"id":"run_00000000000000000000000000",
                      "holder":{"type":"agent","id":agent},"fence":2,"state":"submitted",
                      "usage":{"input_tokens":1,"output_tokens":2,"spend_micros":3}}}
            })
        };
        let slice = |items: Vec<Value>| {
            serde_json::to_vec(&json!({
                "items":items,"through":"0000000000000000002","more":true,
                "work_items":[{"id":id,"root_id":id,"key":"A-1","title":"Plan"}]
            }))
            .unwrap()
        };
        for (cause, status, category) in [
            ("claim", "working", "started"),
            ("reassign", "queued", "assigned"),
            ("hand_off", "queued", "handed_off"),
            ("pause", "waiting", "waiting"),
            ("submit", "completed", "finished"),
            ("permanent_failure", "failed", "failed"),
            ("limit_reached", "waiting", "limit"),
        ] {
            let result = events(&ws, None, None, &slice(vec![event(cause, status)])).unwrap();
            assert_eq!(result["items"][0]["kind"], category);
            if cause == "claim" {
                assert_eq!(result["items"][0]["actor"]["id"], agent);
            }
            assert!(!result.to_string().contains("spend"));
        }
        let mut message = event("claim", "working");
        message["type"] = json!("guidance.sent");
        message["data"] = json!({"id":"gdn_00000000000000000000000000","work_item_id":id,"to":agent,"state":"pending"});
        let entry = events(&ws, None, Some(Kind::Message), &slice(vec![message])).unwrap();
        assert_eq!(entry["items"][0]["kind"], "message");
        assert_eq!(entry["items"][0]["target"]["id"], agent);
        assert!(entry["items"][0].get("text").is_none());
        let mut row = event("claim", "working");
        assert_eq!(
            events(&ws, Sequence::new(2), None, &slice(vec![row.clone()])),
            Err(Error::Unavailable)
        );
        assert_eq!(
            events(&ws, None, None, &slice(vec![row.clone(); 31])),
            Err(Error::Unavailable)
        );
        row["workspaceid"] = json!("wsp_00000000000000000000000001");
        assert_eq!(
            events(&ws, None, None, &slice(vec![row])),
            Err(Error::Unavailable)
        );
    }
}

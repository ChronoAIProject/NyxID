//! A calendar month is independent of the rolling limits. Read the total
//! directly even when the person can see all the rows of a breakdown.
use super::*;
use chrono::{Months, NaiveDate};
use guild_client::contract::usage::{Date, UsageBy, UsageQuery};

pub(super) const NOTE: &str = "spend_micros is in millionths of spend_unit. Say when a cost is hidden, unknown, or incomplete (some runs have no reported cost). Never infer zero or add overlapping groups.";

fn dates(month: &str) -> AppResult<(Date, Date, i64)> {
    let first =
        NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d").map_err(|_| invalid())?;
    let today = Utc::now().date_naive();
    let end = first
        .checked_add_months(Months::new(1))
        .and_then(|d| d.pred_opt())
        .ok_or_else(invalid)?
        .min(today);
    if first > end {
        return Err(invalid());
    }
    let date = |d: NaiveDate| d.to_string().parse().map(Date).map_err(|_| invalid());
    Ok((
        date(first)?,
        date(end)?,
        first
            .and_time(chrono::NaiveTime::MIN)
            .and_utc()
            .timestamp_millis(),
    ))
}

pub(super) async fn read(
    state: &AppState,
    c: &ChatAuthority,
    m: &delegated::WorkspaceFacts<'_>,
    month: &str,
    group: &str,
    limit: u32,
    cursor: Option<String>,
) -> AppResult<(Value, Option<String>)> {
    let by = match group {
        "workspace" => UsageBy::Workspace,
        "root" => UsageBy::Root,
        "agent" => UsageBy::Agent,
        _ => return Err(invalid()),
    };
    let (from, to, start) = dates(month)?;
    let query = UsageQuery {
        from,
        to,
        by,
        limit: Some(limit.min(15)),
        id: None,
        cursor,
    };
    let mut page = m.usage(&query).await.map_err(|_| unavailable())?;
    let since: guild_client::contract::common::Timestamp =
        serde_json::from_value(page["counted_since"].take()).map_err(|_| unavailable())?;
    let next = page["next_cursor"].as_str().map(str::to_owned);
    let rows = page["items"].as_array_mut().ok_or_else(unavailable)?;
    if rows.len() > query.limit.unwrap_or_default() as usize {
        return Err(unavailable());
    }
    if by == UsageBy::Agent {
        Box::pin(crate::services::guild::agent_spend(
            state,
            &c.user_id,
            &m.info().id,
            &query,
            rows,
        ))
        .await?;
    }
    let mut incomplete = false;
    for row in rows.iter_mut() {
        let parse = |key: &str| row[key].as_str().and_then(|v| v.parse().ok());
        let cost = operations::cost::amount(parse("spend_micros"), parse("runs_of_unknown_cost"));
        let name = label(
            row["name"].as_str().unwrap_or_default(),
            80,
            &mut incomplete,
        );
        let key = row["key"].as_str().map(|v| label(v, 32, &mut incomplete));
        *row = json!({"id":row["id"],"name":name,"key":key,"cost":cost,"runs":row["runs"],"runs_of_unknown_cost":row["runs_of_unknown_cost"]});
    }
    let late = since.0.as_millisecond() > start.max(m.info().created_at.0.as_millisecond());
    let mut data = json!({"by":by,"from":from,"to":to,"items":rows,"utc":true,"details_incomplete":incomplete||late,
        "spend_unit":text(&m.info().spend_unit,32),"cost_note":NOTE});
    if late {
        data["counting_started_late"] = json!(since);
    }
    Ok((data, next))
}

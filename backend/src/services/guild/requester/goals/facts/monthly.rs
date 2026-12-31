//! A calendar month is independent of the rolling limits. Read the total
//! directly even when the person can see all the rows of a breakdown.
use super::*;
use chrono::{Months, NaiveDate};
use guild_client::contract::usage::{Date, UsageBy, UsageQuery};

pub(super) fn note(unit: &str) -> &'static str {
    if unit == "credit" {
        "spend_micros is reported millionths of a credit. Keep hidden amounts private. \
         For runs_of_unknown_cost without credit_source say '2 runs used no NyxID credits'. \
         On agent rows, own_plan means 'Own AI plan · 2 runs' (include tokens if given). \
         For pending with amount_unreported=true say 'Amount not reported yet · 2 runs'. \
         These CMA runs use the agent owner's NyxID credits. \
         For other pending rows say '2 runs not charged yet'. \
         Explain once that agents on their own AI plan use no credits and pending NyxID charges can appear later. \
         For incomplete without a count say 'Some runs may not be counted'. \
         Never guess a missing amount, split totals or add overlapping groups."
    } else {
        "spend_micros is in millionths of spend_unit. Say when a cost is hidden, unknown, or incomplete (some runs have no reported cost). Never infer zero or add overlapping groups."
    }
}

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
    let mut page = m
        .usage(&c.user_id, &query)
        .await
        .map_err(|_| unavailable())?;
    let since: guild_client::contract::common::Timestamp =
        serde_json::from_value(page["counted_since"].take()).map_err(|_| unavailable())?;
    let next = page["next_cursor"].as_str().map(str::to_owned);
    let rows = page["items"].as_array_mut().ok_or_else(unavailable)?;
    let mut incomplete = false;
    for row in rows.iter_mut() {
        let cost = operations::cost::monthly(row, &m.info().spend_unit);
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
        "spend_unit":text(&m.info().spend_unit,32),"cost_note":note(&m.info().spend_unit)});
    if late {
        data["counting_started_late"] = json!(since);
    }
    Ok((data, next))
}

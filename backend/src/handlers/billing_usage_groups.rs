use super::{AppError, AppResult, BillingUsageRow, Credits};
use chrono::{DateTime, Utc};
use mongodb::bson::{Bson, Document, doc};
use serde::Serialize;
use std::collections::BTreeMap;
use utoipa::ToSchema;

pub(super) const ROW_LIMIT: i64 = 10_000;

#[derive(Default, Clone, Copy)]
pub(super) struct Grouping {
    pub day: bool,
    conversation: bool,
    turn: bool,
    agent: bool,
    pub trigger: bool,
}

impl Grouping {
    pub fn parse(value: Option<&str>) -> AppResult<Self> {
        let mut result = Self::default();
        if let Some(value) = value {
            for name in value.split(',') {
                match name {
                    "day" => result.day = true,
                    "conversation" => result.conversation = true,
                    "agent" | "specialist" => result.agent = true,
                    "trigger" => result.trigger = true,
                    "turn" => result.turn = true,
                    _ => {
                        return Err(AppError::ValidationError(
                            "group_by accepts day, conversation, agent, trigger and turn".into(),
                        ));
                    }
                }
            }
        }
        Ok(result)
    }

    pub fn enabled(self) -> bool {
        self.day || self.conversation || self.turn || self.agent || self.trigger
    }

    pub fn turn_key(self) -> Bson {
        if self.turn {
            "$turn_usage.turn_id".into()
        } else {
            Bson::Null
        }
    }

    pub fn run_key(self) -> Bson {
        if self.trigger {
            "$turn_usage.run_id".into()
        } else {
            Bson::Null
        }
    }

    pub fn summarize(self, rows: &[BillingUsageRow]) -> AppResult<Option<Vec<UsageGroup>>> {
        if !self.enabled() {
            return Ok(None);
        }
        let mut groups = BTreeMap::<Dimensions, UsageGroup>::new();
        for row in rows {
            let key = Dimensions {
                day: row.day,
                conversation_id: (self.conversation || self.turn)
                    .then(|| row.conversation_id.clone())
                    .flatten(),
                turn_id: row.turn_id.clone(),
                agent_id: (self.agent || self.turn)
                    .then(|| row.agent_id.clone())
                    .flatten(),
                trigger_id: row.trigger_id.clone(),
                model_label: if self.turn && row.turn_id.is_some() {
                    row.model_label.clone()
                } else {
                    None
                },
            };
            let group = groups.entry(key.clone()).or_insert_with(|| UsageGroup {
                dimensions: key,
                ..Default::default()
            });
            if let Some(tokens) = &row.model_tokens {
                group.input_tokens += tokens.prompt_tokens;
                group.cached_tokens += tokens.cached_tokens;
                group.output_tokens += tokens.completion_tokens;
            }
            group.model_calls += row.model_calls;
            if row.tool_calls > 0 {
                let service = row
                    .service_slug
                    .as_ref()
                    .or(row.service_id.as_ref())
                    .map_or("unknown", String::as_str);
                *group
                    .tool_calls_by_service
                    .entry(service.to_owned())
                    .or_default() += row.tool_calls;
            }
            if let Some(cost) = row.estimated_credits {
                group.credits = Some(group.credits.unwrap_or_default().checked_add(cost)?);
            } else {
                group.unpriced_rows += 1;
            }
            group.events += row.events;
            group.funding_pending |= row.funding_pending;
        }
        Ok(Some(groups.into_values().collect()))
    }
}

#[derive(Clone, Debug, Default, Serialize, ToSchema, PartialEq, Eq, PartialOrd, Ord)]
pub struct Dimensions {
    day: Option<DateTime<Utc>>,
    conversation_id: Option<String>,
    turn_id: Option<String>,
    agent_id: Option<String>,
    trigger_id: Option<String>,
    model_label: Option<String>,
}

#[derive(Debug, Default, Serialize, ToSchema)]
pub struct UsageGroup {
    #[serde(flatten)]
    dimensions: Dimensions,
    model_calls: i64,
    input_tokens: i64,
    cached_tokens: i64,
    output_tokens: i64,
    tool_calls_by_service: BTreeMap<String, i64>,
    credits: Option<Credits>,
    /// Any contributing row still has provisional funding.
    funding_pending: bool,
    unpriced_rows: i64,
    events: i64,
}

pub(super) fn model_tokens(field: &str) -> Document {
    doc! {"$sum":{"$cond":[{"$and":["$primary",{"$eq":["$assistant_source","model"]}]},format!("$token_breakdown.{field}"),0]}}
}

/// Check whether all the meters that could cross a sub-hour edge still exist.
pub(super) async fn verify_raw_hour(
    db: &mongodb::Database,
    owner: &str,
    hour: DateTime<Utc>,
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<()> {
    use mongodb::bson::DateTime as BsonDate;
    let pipeline = vec![
        doc! {"$match":{"owner":owner,"hour":BsonDate::from_chrono(hour)}},
        doc! {"$group":{"_id":null,"folded":{"$sum":"$events"}}},
        doc! {"$unionWith":{"coll":crate::models::usage_meter::COLLECTION_NAME,"pipeline":[
            {"$match":{"billing_owner_id":owner,"created_at":{"$gte":BsonDate::from_chrono(hour),"$lt":BsonDate::from_chrono(hour+chrono::Duration::hours(1))},
                "rollup_pending":false,"quantity":{"$ne":null},"$or":[{"status":"finalized"},{"status":"dead_letter","forwarded":true}]}},
            {"$count":"retained"}
        ]}},
        doc! {"$group":{"_id":null,"folded":{"$sum":"$folded"},"retained":{"$sum":"$retained"}}},
    ];
    let counts = super::usage_documents(
        db,
        crate::models::usage_rollup_hourly::COLLECTION_NAME,
        pipeline,
        session,
    )
    .await?;
    if counts
        .first()
        .is_some_and(|c| super::doc_i64(c, "folded") > super::doc_i64(c, "retained"))
    {
        return Err(AppError::ValidationError(
            "Usage detail expired within a boundary hour. Choose whole UTC hours".into(),
        ));
    }
    Ok(())
}

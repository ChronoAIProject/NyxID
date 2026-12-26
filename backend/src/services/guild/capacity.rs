//! Per-owner workspace limits. Count only actual starts and keep pending
//! reservations separate so a refused claim never consumes a start.
mod notices;
pub(super) use notices::{confirmation_notice, funding_notice, review_notice};
mod view;
pub(crate) use notices::{KIND, deliver};
pub(crate) use view::{Surface, annotate};

use super::limits;
use crate::models::guild_share::OwnerKind;
use crate::{
    errors::{AppError, AppResult},
    models::{assistant_settings, guild_answer, guild_run},
};
use chrono::{TimeDelta, Utc};
use mongodb::{
    ClientSession, Database, IndexModel,
    bson::{DateTime, Document, doc},
    options::IndexOptions,
};
use serde::Deserialize;

pub(super) async fn slots(
    db: &Database,
    owner: &str,
    tx: Option<&mut ClientSession>,
) -> AppResult<u32> {
    let find = db.collection::<Document>(assistant_settings::COLLECTION_NAME);
    let read = find
        .find_one(doc! {"_id":owner})
        .projection(doc! {"max_concurrent_subagent_turns":1});
    let settings = match tx {
        Some(tx) => read.session(tx).await?,
        None => read.await?,
    };
    let value = settings
        .as_ref()
        .and_then(|s| s.get("max_concurrent_subagent_turns"));
    let n = match value {
        None => assistant_settings::DEFAULT_MAX_CONCURRENT_SUBAGENT_TURNS,
        Some(v) => v
            .as_i32()
            .or_else(|| i32::try_from(v.as_i64()?).ok())
            .ok_or(AppError::AssistantTurnRequired)?,
    };
    Ok(n.clamp(1, assistant_settings::MAX_CONCURRENT_SUBAGENT_TURNS_LIMIT) as u32)
}

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    Busy,
    Hour,
    Day,
    Root,
}

#[derive(Clone, Copy)]
pub(super) struct Wait {
    pub reason: Reason,
    pub until: Option<DateTime>,
}

impl Wait {
    pub const BUSY: Self = Self {
        reason: Reason::Busy,
        until: None,
    };

    // For pipeline updates, only signal a transition out of an actual wait.
    pub fn clear_signal() -> Document {
        doc! {"$cond":[{"$eq":[{"$type":"$local_wait"},"object"]},"$workspace_id","$$REMOVE"]}
    }

    pub fn fields(self, workspace: &str) -> Document {
        // A scalar change-stream hint avoids a full-document lookup and
        // does not change on a retry of the same wait.
        let signal = format!(
            "{workspace}/{}/{}",
            self.reason.code(),
            self.until.map_or(0, |at| at.timestamp_millis())
        );
        doc! {"local_wait": {"reason": self.reason.code(), "until":self.until}, "wait_signal":signal}
    }
}

impl Reason {
    fn code(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::Hour => "hour",
            Self::Day => "day",
            Self::Root => "root",
        }
    }
}

pub(super) fn wait_index() -> IndexModel {
    IndexModel::builder()
        .keys(doc! {"runtime_id":1,"workspace_id":1,"phase":1,"item":1,"remote_id":1})
        .options(
            IndexOptions::builder()
                .partial_filter_expression(doc! {"local_wait.reason":{"$type":"string"}})
                .build(),
        )
        .build()
}

#[derive(Clone, Copy)]
pub(super) enum Budget {
    Work,
    Questions,
}
impl Budget {
    fn limit(self, kind: OwnerKind, reason: Reason) -> u32 {
        let allowance = limits::allowance(kind);
        match (self, reason) {
            (_, Reason::Busy) => 0,
            (Self::Work, Reason::Hour) => allowance.work_hour,
            (Self::Work, Reason::Day) => allowance.work_day,
            (Self::Work, Reason::Root) => limits::STARTS_PER_ROOT,
            (Self::Questions, Reason::Hour) => allowance.question_hour,
            (Self::Questions, Reason::Day) => allowance.question_day,
            (Self::Questions, Reason::Root) => limits::ANSWERS_PER_ROOT,
        }
    }

    // Use the owner/date indexes for all three windows. An admission older
    // than the newest daily allowance cannot delay a root past the day limit.
    pub async fn windows<'a>(
        self,
        db: &Database,
        tx: &mut ClientSession,
        owner: &'a str,
        kind: OwnerKind,
        goal: Option<(&'a str, &'a str)>,
    ) -> AppResult<Windows<'a>> {
        let now = Utc::now();
        let since = DateTime::from_chrono(now - TimeDelta::days(1));
        let hour = DateTime::from_chrono(now - TimeDelta::hours(1));
        let daily = self.limit(kind, Reason::Day);
        let hourly = self.limit(kind, Reason::Hour);
        let per_root = self.limit(kind, Reason::Root);
        let same_goal = match goal {
            Some((workspace, root)) => doc! {"$and":[
                {"$eq":["$workspace_id",{"$literal":workspace}]},
                {"$eq":["$root",{"$literal":root}]}
            ]},
            None => doc! {"$literal":false},
        };
        let (collection, mut pipeline) = match self {
            Self::Work => (
                guild_run::COLLECTION_NAME,
                vec![
                    doc! {"$match":{"user_id":owner,"admitted_at":{"$gt":since},"continuation":{"$ne":true}}},
                    doc! {"$sort":{"admitted_at":-1}},
                    doc! {"$project":{"_id":0,"at":"$admitted_at","same_goal":same_goal}},
                ],
            ),
            Self::Questions => (
                guild_answer::COLLECTION_NAME,
                vec![
                    doc! {"$match":{"user_id":owner,"starts":{"$gt":since}}},
                    doc! {"$project":{"_id":0,"at":"$starts","same_goal":same_goal}},
                    doc! {"$unwind":"$at"},
                    doc! {"$match":{"at":{"$gt":since}}},
                    doc! {"$sort":{"at":-1}},
                ],
            ),
        };
        pipeline.extend([
            doc!{"$limit":i64::from(daily)},
            doc!{"$group":{"_id":null,"day":{"$sum":1},"hour":{"$sum":{"$cond":[{"$gt":["$at",hour]},1,0]}},
                "times":{"$push":"$at"},"goal_times":{"$push":{"$cond":["$same_goal","$at",null]}}}},
            doc!{"$set":{"goal_times":{"$filter":{"input":"$goal_times","cond":{"$ne":["$$this",null]},"limit":per_root}}}},
            doc!{"$project":{"day":1,"hour":1,"root":{"$size":"$goal_times"},
                "root_start":{"$arrayElemAt":["$goal_times",i64::from(per_root)-1]},
                "hour_start":{"$arrayElemAt":["$times",i64::from(hourly)-1]},
                "day_start":{"$arrayElemAt":["$times",i64::from(daily)-1]}}},
        ]);
        let mut result = db
            .collection::<Document>(collection)
            .aggregate(pipeline)
            .session(&mut *tx)
            .await?;
        let row = result.next(tx).await.transpose()?;
        let read = |reason: Reason, field: &str, duration: TimeDelta| -> AppResult<_> {
            let max = self.limit(kind, reason);
            let Some(row) = &row else {
                return Ok((max, None));
            };
            let count = row
                .get_i32(field)
                .map_err(|_| AppError::AssistantTurnRequired)?;
            let left = max.saturating_sub(count as u32);
            if left > 0 {
                return Ok((left, None));
            }
            let at = row
                .get_datetime(format!("{field}_start"))
                .map_err(|_| AppError::AssistantTurnRequired)?;
            let until = DateTime::from_chrono(at.to_chrono() + duration);
            Ok((
                0,
                Some(Wait {
                    reason,
                    until: Some(until),
                }),
            ))
        };
        Ok(Windows {
            owner,
            budget: self,
            kind,
            goal,
            hour: read(Reason::Hour, "hour", TimeDelta::hours(1))?,
            day: read(Reason::Day, "day", TimeDelta::days(1))?,
            root: read(Reason::Root, "root", TimeDelta::days(1))?,
        })
    }
}

pub(super) struct Windows<'a> {
    owner: &'a str,
    kind: OwnerKind,
    budget: Budget,
    goal: Option<(&'a str, &'a str)>,
    hour: (u32, Option<Wait>),
    day: (u32, Option<Wait>),
    root: (u32, Option<Wait>),
}

impl Windows<'_> {
    pub fn owner_available(&self) -> u32 {
        self.hour.0.min(self.day.0)
    }

    pub fn root_available(&self) -> u32 {
        self.root.0
    }

    pub fn blocked(&self) -> Option<Wait> {
        [self.root.1, self.hour.1, self.day.1]
            .into_iter()
            .flatten()
            .max_by_key(|w| w.until)
    }

    // Question selection and its first admission share a single owner
    // fence. No second count is necessary after the append.
    pub async fn question_started(&self, db: &Database, tx: &mut ClientSession) -> AppResult<()> {
        self.notify_at(db, tx, 1).await
    }

    pub async fn notify(&self, db: &Database, tx: &mut ClientSession) -> AppResult<()> {
        self.notify_at(db, tx, 0).await
    }

    /// Whether every full window already has its notice.
    pub async fn notified(&self, db: &Database, tx: &mut ClientSession) -> AppResult<bool> {
        for (reason, scope) in self.with_left(0) {
            if !notices::exists(db, tx, self.owner, self.kind, self.budget, reason, scope).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    async fn notify_at(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        remaining: u32,
    ) -> AppResult<()> {
        for (reason, scope) in self.with_left(remaining) {
            if self.kind.is_person() {
                notices::enqueue(db, tx, self.owner, self.budget, reason, scope).await?;
            } else {
                notices::organization(db, tx, self.owner, self.budget, reason, scope).await?;
            }
        }
        Ok(())
    }

    fn with_left(&self, remaining: u32) -> Vec<(Reason, Option<(&str, &str)>)> {
        [
            (self.hour.0, Reason::Hour, None),
            (self.day.0, Reason::Day, None),
            (self.root.0, Reason::Root, self.goal),
        ]
        .into_iter()
        .filter(|(left, ..)| *left == remaining)
        .map(|(_, reason, scope)| (reason, scope))
        .collect()
    }
}

#[cfg(test)]
mod tests;

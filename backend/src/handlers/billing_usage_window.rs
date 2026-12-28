//! Owner reporting uses exactly the complete buckets inside the requested window.
//! The same ranges drive the volume check and the accounting read.
use super::{USAGE_METER, doc_i64, usage_documents};
use crate::errors::AppResult;
use crate::models::{usage_rollup_daily, usage_rollup_hourly};
use crate::services::billing::usage_rollup::{self, day, hour};
use chrono::{DateTime, Duration, Utc};
use mongodb::{
    Database,
    bson::{self, Document, doc},
};

const DETAIL_EVENT_LIMIT: i64 = 150_000;

#[derive(Clone, Copy)]
pub(super) struct Window {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

impl Window {
    pub fn new(
        since: DateTime<Utc>,
        until: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) -> Option<Self> {
        let from = hour(since) + Duration::hours(i64::from(since != hour(since)));
        // Relative reads have no exclusive upper bound. Include the open hour
        // and still read every pending meter in it. Explicit ends stay exact.
        let to = until.map_or_else(|| hour(now) + Duration::hours(1), hour);
        (from < to).then_some(Self { from, to })
    }

    fn summaries(self, owner: &str) -> Vec<Document> {
        let first_day = day(self.from) + Duration::days(i64::from(day(self.from) < self.from));
        let last_day = day(self.to);
        let hourly = usage_rollup_hourly::COLLECTION_NAME;
        let daily = usage_rollup_daily::COLLECTION_NAME;
        let ranges = if first_day < last_day {
            vec![
                (hourly, "hour", self.from, first_day),
                (daily, "day", first_day, last_day),
                (hourly, "hour", last_day, self.to),
            ]
        } else {
            vec![(hourly, "hour", self.from, self.to)]
        };
        // Start with a (possibly empty) hourly range so the root collection is fixed.
        let mut pipeline = Vec::new();
        for (collection, bucket, from, to) in ranges {
            let stage = doc! { "$match": { "owner": owner, bucket: {
                "$gte": bson::DateTime::from_chrono(from), "$lt": bson::DateTime::from_chrono(to)
            } } };
            if pipeline.is_empty() {
                pipeline.push(stage);
            } else if from < to {
                pipeline.push(doc! { "$unionWith": { "coll": collection, "pipeline": [stage] } });
            }
        }
        pipeline
    }

    pub async fn large(self, db: &Database, owner: &str) -> AppResult<bool> {
        let mut pipeline = self.summaries(owner);
        pipeline.push(doc! { "$group": { "_id": null, "events": { "$sum": "$events" } } });
        let docs =
            usage_documents(db, usage_rollup_hourly::COLLECTION_NAME, pipeline, None).await?;
        #[cfg(test)]
        let limit = super::TEST_USAGE_EVENT_LIMIT
            .try_with(|limit| *limit)
            .unwrap_or(DETAIL_EVENT_LIMIT);
        #[cfg(not(test))]
        let limit = DETAIL_EVENT_LIMIT;
        Ok(docs
            .first()
            .and_then(|row| doc_i64(row, "events"))
            .unwrap_or(0)
            > limit)
    }

    fn dates(self) -> Document {
        doc! { "$gte": bson::DateTime::from_chrono(self.from), "$lt": bson::DateTime::from_chrono(self.to) }
    }

    /// Hint the pending scan separately from the two owner/time edge ranges.
    /// A single residual OR over the owner would fetch every folded meter.
    pub fn raw(
        self,
        filter: &Document,
        since: DateTime<Utc>,
        until: Option<DateTime<Utc>>,
    ) -> Vec<Document> {
        let mut pending = filter.clone();
        pending.insert("created_at", self.dates());
        pending.insert("rollup_pending", doc! { "$in": [true, null] });
        let mut pipeline = vec![doc! { "$match": pending }];
        for (from, to) in [(since, Some(self.from)), (self.to, until)] {
            if to.is_some_and(|end| from >= end) {
                continue;
            }
            let mut dates = doc! { "$gte": bson::DateTime::from_chrono(from) };
            if let Some(end) = to {
                dates.insert("$lt", bson::DateTime::from_chrono(end));
            }
            let mut edge = filter.clone();
            edge.insert("created_at", dates);
            pipeline.push(
                doc! { "$unionWith": { "coll": USAGE_METER, "pipeline": [{ "$match": edge }] } },
            );
        }
        pipeline
    }

    pub fn accounting(self, owner: &str) -> Vec<Document> {
        // Summaries retain allowance credits but omit exact covered units.
        // Read only those units from folded meters, including zero-price units.
        let units = usage_rollup::allowance_index::filter(doc! {
            "billing_owner_id": owner, "created_at": self.dates(),
            "rollup_pending": false, "wallet_id": { "$ne": null }, "quantity": { "$ne": null },
            "$or": [{ "status": "finalized" }, { "status": "dead_letter", "forwarded": true }],
        });
        vec![
            doc! { "$match": units },
            crate::services::admin_usage_service::meter_flags(),
            doc! { "$project": {
                "service_id": { "$ifNull": ["$service_id",null] }, "service_slug": { "$ifNull": ["$service_slug",null] },
                "metric": 1, "code": "$lago_metric_code", "layer": 1, "billable": { "$literal": true },
                "hour": "$created_at",
                "model": crate::services::admin_usage_service::reported_model_fallback(),
                "allowance_quantity": { "$ifNull": ["$funding.allowance_funded_quantity", { "$sum": "$funding.allowance_consumptions.quantity" }] }
            } },
            doc! { "$unionWith": { "coll": usage_rollup_hourly::COLLECTION_NAME, "pipeline": self.summaries(owner) } },
        ]
    }
}

/// Grant-only, reservation-rate and unknown-price decisions depend on the
/// original display group. Re-read affected billable codes as a whole, even
/// when a legacy meter shares its group with a modern settlement across tiers.
pub(super) async fn retain_legacy_pricing(
    db: &Database,
    raw: &mut Vec<Document>,
    summaries: &mut Vec<Document>,
    mut filter: Document,
    mut reduction: Vec<Document>,
    session: Option<&mut mongodb::ClientSession>,
) -> AppResult<()> {
    fn code(doc: &Document) -> Option<&str> {
        let key = doc.get_document("_id").ok()?;
        if !key.get_bool("billable").ok()? {
            return None;
        }
        key.get_str("lago_metric_code").ok()
    }
    let mut codes = summaries
        .iter()
        .filter(|doc| doc_i64(doc, "legacy_rows").unwrap_or(0) > 0)
        .filter_map(code)
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    // Most live meters awaiting settlement already carry a reservation
    // rate. Only an unknown price can mask an otherwise exact subtotal.
    for row in raw.iter() {
        let Some(code) = code(row) else { continue };
        let count = |key| doc_i64(row, key).unwrap_or(0);
        if count("legacy_quantity") > 0
            && count("legacy_rows") > count("legacy_reservation_rows")
            && count("legacy_rows") > count("legacy_grant_only_rows")
        {
            codes.insert(code.to_owned());
        }
    }
    if codes.is_empty() {
        return Ok(());
    }
    let keep = |row: &Document| code(row).is_none_or(|code| !codes.contains(code));
    raw.retain(keep);
    summaries.retain(keep);
    filter.insert("wallet_id", doc! { "$ne": null });
    filter.insert(
        "lago_metric_code",
        doc! { "$in": codes.into_iter().collect::<Vec<_>>() },
    );
    reduction.insert(0, doc! { "$match": filter });
    raw.extend(usage_documents(db, USAGE_METER, reduction, session).await?);
    Ok(())
}

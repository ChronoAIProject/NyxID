use std::{collections::BTreeMap, time::Duration};

use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{DateTime, Document, doc},
    options::ReadConcern,
};
use serde::{Deserialize, Serialize};

use super::contract;
use crate::{
    errors::{AppError, AppResult},
    models::sandbox_usage::{
        FinancialStatus, OwnerStatus, ValidationReason, ValidationStatus,
        completeness::COLLECTION_NAME as STATEMENTS, event::COLLECTION_NAME as EVENTS,
        stream::COLLECTION_NAME as STREAMS,
    },
    services::admin_usage_service::free_grants::retry_snapshot_read,
};

const DAY_MS: i64 = 86_400_000;
const QUERY_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    from: Option<i64>,
    to: Option<i64>,
    producer: Option<String>,
    namespace: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Summary {
    from: i64,
    to: i64,
    rows: Vec<Row>,
}

#[derive(Deserialize, Serialize, Eq, Ord, PartialEq, PartialOrd)]
struct Group {
    producer: String,
    namespace: String,
}

#[derive(Serialize)]
struct Row {
    #[serde(flatten)]
    group: Group,
    #[serde(flatten)]
    counts: Counts,
}

#[derive(Default, Serialize)]
struct Counts {
    window: Period,
    total: Period,
    streams: i64,
    validation: Vec<ValidationCount>,
    owner_status: BTreeMap<OwnerStatus, i64>,
    financial_status: BTreeMap<FinancialStatus, i64>,
}

#[derive(Default, Serialize)]
struct Period {
    events: i64,
    statements: i64,
    first_accepted_at_ms: Option<i64>,
    last_accepted_at_ms: Option<i64>,
}

impl Period {
    fn add(&mut self, events: i64, first: i64, last: i64) {
        self.events += events;
        self.first_accepted_at_ms = Some(self.first_accepted_at_ms.map_or(first, |t| t.min(first)));
        self.last_accepted_at_ms = Some(self.last_accepted_at_ms.map_or(last, |t| t.max(last)));
    }
}

#[derive(Serialize)]
struct ValidationCount {
    status: ValidationStatus,
    reason: Option<ValidationReason>,
    count: i64,
    held: i64,
}

#[derive(Deserialize)]
struct Processing {
    status: ValidationStatus,
    reason: Option<ValidationReason>,
    owner: OwnerStatus,
    financial: FinancialStatus,
}

#[derive(Deserialize)]
struct Bucket {
    #[serde(rename = "_id")]
    processing: Processing,
    events: i64,
    first: i64,
    last: i64,
}

#[derive(Deserialize)]
#[serde(tag = "kind")]
enum Source {
    Stream {
        #[serde(rename = "_id")]
        group: Group,
        events: i64,
        first: i64,
        last: i64,
        window: Vec<Bucket>,
    },
    Statements {
        #[serde(rename = "_id")]
        group: Group,
        total: i64,
        window: i64,
    },
}

impl Counts {
    fn add_bucket(&mut self, bucket: Bucket) {
        self.window.add(bucket.events, bucket.first, bucket.last);
        let Processing {
            status,
            reason,
            owner,
            financial,
        } = bucket.processing;
        *self.owner_status.entry(owner).or_default() += bucket.events;
        *self.financial_status.entry(financial).or_default() += bucket.events;
        let index = self
            .validation
            .binary_search_by_key(&(status, reason), |c| (c.status, c.reason))
            .unwrap_or_else(|index| {
                self.validation.insert(
                    index,
                    ValidationCount {
                        status,
                        reason,
                        count: 0,
                        held: 0,
                    },
                );
                index
            });
        self.validation[index].count += bucket.events;
        if financial == FinancialStatus::Held {
            self.validation[index].held += bucket.events;
        }
    }
}

pub(crate) async fn read(db: &Database, query: Query) -> AppResult<Summary> {
    let (from, to) = match (query.from, query.to) {
        (None, None) => {
            let now = super::now().timestamp_millis();
            (now - DAY_MS, now)
        }
        (Some(from), Some(to)) if from >= 0 && from < to && to - from <= 31 * DAY_MS => (from, to),
        _ => {
            return Err(AppError::ValidationError(
                "Supply from and to together as Unix milliseconds spanning 1 ms to 31 days".into(),
            ));
        }
    };
    let mut filter = doc! {};
    if let Some(id) = query.producer {
        if !contract::uuid(&id) {
            return Err(AppError::ValidationError("Invalid producer ID".into()));
        }
        filter.insert("producer_id", id);
    }
    if let Some(namespace) = query.namespace {
        if !contract::text(&namespace) {
            return Err(AppError::ValidationError(
                "Invalid producer namespace".into(),
            ));
        }
        filter.insert("producer_namespace", namespace);
    }

    let stages = pipeline(
        filter,
        DateTime::from_millis(from),
        DateTime::from_millis(to),
    );
    let rows = tokio::time::timeout(
        QUERY_TIMEOUT,
        retry_snapshot_read(|| read_snapshot(db, stages.clone())),
    )
    .await
    .map_err(|_| AppError::AdminUsageQueryTimeout)??;
    Ok(Summary { from, to, rows })
}

async fn read_snapshot(db: &Database, stages: Vec<Document>) -> mongodb::error::Result<Vec<Row>> {
    let mut cursor = db
        .collection::<Document>(STREAMS)
        .aggregate(stages)
        .read_concern(ReadConcern::snapshot())
        .max_time(QUERY_TIMEOUT)
        .with_type::<Source>()
        .await?;
    let mut groups = BTreeMap::<Group, Counts>::new();
    while let Some(source) = cursor.try_next().await? {
        match source {
            Source::Stream {
                group,
                events,
                first,
                last,
                window,
            } => {
                let counts = groups.entry(group).or_default();
                counts.total.add(events, first, last);
                counts.streams += i64::from(!window.is_empty());
                for bucket in window {
                    counts.add_bucket(bucket);
                }
            }
            Source::Statements {
                group,
                total,
                window,
            } => {
                let counts = groups.entry(group).or_default();
                counts.window.statements = window;
                counts.total.statements = total;
            }
        }
    }
    Ok(groups
        .into_iter()
        .map(|(group, counts)| Row { group, counts })
        .collect())
}

fn pipeline(filter: Document, from: DateTime, to: DateTime) -> Vec<Document> {
    let group = doc! {"producer": "$producer_id", "namespace": "$producer_namespace"};
    let boundary = |name: &str, order: i32| {
        doc! {"$lookup": {
            "from": EVENTS, "localField": "_id", "foreignField": "stream_id", "as": name,
            "pipeline": [
                {"$sort": {"accepted_at": order}}, {"$limit": 1},
                {"$project": {"_id": 0, "accepted_at": 1}},
            ],
        }}
    };
    vec![
        doc! {"$match": &filter},
        boundary("first", 1),
        boundary("last", -1),
        // Custody counts the contiguous prefix. Only the tail can contain gaps.
        doc! {"$lookup": {
            "from": EVENTS, "localField": "_id", "foreignField": "stream_id", "as": "tail",
            "let": {"custody": "$custody"},
            "pipeline": [
                {"$match": {"$expr": {"$gt": ["$sequence", "$$custody"]}}},
                {"$count": "events"},
            ],
        }},
        doc! {"$lookup": {
            "from": EVENTS, "localField": "_id", "foreignField": "stream_id", "as": "window",
            "pipeline": [
                {"$match": {"accepted_at": {"$gte": from, "$lt": to}}},
                {"$group": {
                    "_id": {
                        "status": "$validation_status", "reason": "$validation_reason",
                        "owner": "$owner_status", "financial": "$financial_status",
                    },
                    "events": {"$sum": 1},
                    "first": {"$min": {"$toLong": "$accepted_at"}},
                    "last": {"$max": {"$toLong": "$accepted_at"}},
                }},
            ],
        }},
        doc! {"$project": {
            "_id": &group, "kind": {"$literal": "Stream"}, "window": 1,
            "events": {"$add": ["$custody", {"$ifNull": [{"$first": "$tail.events"}, 0]}]},
            "first": {"$toLong": {"$first": "$first.accepted_at"}},
            "last": {"$toLong": {"$first": "$last.accepted_at"}},
        }},
        // Statements have no custody counter. Index order covers both counts without payloads.
        doc! {"$unionWith": {"coll": STATEMENTS, "pipeline": [
            {"$match": filter},
            {"$sort": {"producer_id": 1, "producer_namespace": 1, "accepted_at": 1}},
            {"$group": {
                "_id": group, "total": {"$sum": 1},
                "window": {"$sum": {"$cond": [{"$and": [
                    {"$gte": ["$accepted_at", from]}, {"$lt": ["$accepted_at", to]},
                ]}, 1, 0]}},
            }},
            {"$set": {"kind": "Statements"}},
        ]}},
    ]
}

#[cfg(test)]
#[tokio::test]
async fn sandbox_summary_uses_indexed_event_ranges_for_long_streams() {
    use mongodb::bson::Bson;

    let db = crate::test_utils::connect_transaction_test_database("sandbox_summary_indexes").await;
    super::schema::migrate(&db).await.unwrap();
    db.collection::<Document>(STREAMS)
        .insert_one(doc! {"_id":"stream","producer_id":"producer","producer_namespace":"ns","custody":1000_i64})
        .await.unwrap();
    db.collection::<Document>(EVENTS)
        .insert_many((1..=1000_i64).map(|n| {
            doc! {
                "stream_id":"stream", "sequence":n, "producer_namespace":"ns",
                "event_id":n.to_string(), "accepted_at": DateTime::from_millis(n),
            }
        }))
        .await
        .unwrap();
    let stages = pipeline(
        doc! {},
        DateTime::from_millis(500),
        DateTime::from_millis(501),
    );
    let plan = db
        .run_command(doc! {
            "explain": {"aggregate": STREAMS, "pipeline": stages, "cursor": {}},
            "verbosity": "executionStats",
        })
        .await
        .unwrap();
    let lookups = plan
        .get_array("stages")
        .unwrap()
        .iter()
        .filter_map(Bson::as_document)
        .filter(|stage| stage.contains_key("$lookup"));
    let mut indexes = Vec::new();
    for stage in lookups {
        assert!(stage.get_i64("totalKeysExamined").unwrap() < 10, "{stage}");
        assert!(stage.get_i64("totalDocsExamined").unwrap() < 10, "{stage}");
        indexes.extend(
            stage
                .get_array("indexesUsed")
                .unwrap()
                .iter()
                .filter_map(Bson::as_str),
        );
    }
    assert!(indexes.contains(&"stream_accepted"));
    assert!(indexes.contains(&"stream_sequence"));
    db.drop().await.unwrap();
}

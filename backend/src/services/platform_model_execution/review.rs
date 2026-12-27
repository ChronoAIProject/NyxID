//! Operator metadata for attempts awaiting evidence.
use super::*;
use mongodb::options::ReturnDocument;
use serde::Deserialize;

const SAMPLE: i64 = 20;
const UNKNOWN: &str = "unknown";
const REASONS: [&str; 7] = [
    "transport_ambiguous",
    "uncertified_provider_refusal",
    "provider_refusal_ambiguous",
    "invalid_content_type",
    "missing_or_invalid_final_evidence",
    "invalid_usage_contract",
    "executor_lost",
];

pub(super) fn dispatch_metadata(
    model: &PlatformModel,
    route: &ModelRoute,
    streaming: bool,
) -> Document {
    let (kind, provider) = match &route.target {
        RouteTarget::VertexPublisher { publisher, .. } => (
            "vertex_publisher",
            match publisher {
                VertexPublisher::Google => "google",
                VertexPublisher::Anthropic => "anthropic",
            },
        ),
        RouteTarget::VertexOpenapiMaas { publisher, .. } => (
            "vertex_openapi_maas",
            if publisher == "openai" {
                "openai"
            } else {
                UNKNOWN
            },
        ),
        RouteTarget::DirectProvider { provider, .. } => (
            "direct_provider",
            match provider {
                DirectProvider::Openai => "openai",
                DirectProvider::Anthropic => "anthropic",
            },
        ),
    };
    doc! {
        "public_model": &model.public_id, "target_kind": kind,
        "provider": provider, "streaming": streaming,
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Review {
    #[serde(rename = "_id")]
    id: String,
    reason: Option<String>,
    public_model: Option<String>,
    target_kind: Option<String>,
    provider: Option<String>,
    streaming: Option<bool>,
    provider_status: Option<u16>,
    created_at: Option<bson::DateTime>,
    manual_review: bool,
    over_daily_cap: bool,
}

impl Review {
    fn review_status(&self) -> &'static str {
        if self.over_daily_cap {
            "over_cap"
        } else if self.manual_review {
            "daily_cap"
        } else {
            "waiting"
        }
    }

    fn age(&self, now: chrono::DateTime<Utc>) -> Option<i64> {
        self.created_at
            .map(|created| (now - created.to_chrono()).num_seconds().max(0))
    }

    fn id(&self) -> &str {
        if uuid::Uuid::parse_str(&self.id).is_ok() {
            &self.id
        } else {
            UNKNOWN
        }
    }

    fn model(&self) -> &str {
        self.public_model
            .as_deref()
            .filter(|id| registry::validate_public_id(id, ModelFamily::OpenModel).is_ok())
            .unwrap_or(UNKNOWN)
    }

    fn status(&self) -> String {
        self.provider_status
            .filter(|s| (100..=599).contains(s))
            .map_or_else(|| UNKNOWN.into(), |s| s.to_string())
    }

    fn warn(&self, reason: &'static str, refusal: Option<&refusal::Refusal<'_>>) {
        let target_kind = self
            .target_kind
            .as_deref()
            .filter(|s| {
                matches!(
                    *s,
                    "direct_provider" | "vertex_publisher" | "vertex_openapi_maas"
                )
            })
            .unwrap_or(UNKNOWN);
        let provider = self
            .provider
            .as_deref()
            .filter(|s| matches!(*s, "openai" | "google" | "anthropic"))
            .unwrap_or(UNKNOWN);
        tracing::warn!(
            attempt_id = self.id(), reason, public_model = self.model(), target_kind, provider,
            streaming = %self.streaming.map_or(UNKNOWN, |s| if s { "true" } else { "false" }),
            provider_status = %self.status(),
            route_id = refusal.map(|r| r.route_id),
            provider_refusal = refusal.map(|r| tracing::field::display(&r.codes)),
            "platform_model_usage_pending"
        );
    }
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct PendingPage {
    pub items: Vec<PendingAttempt>,
    pub next_cursor: Option<String>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub struct PendingAttempt {
    pub attempt_id: String,
    pub reason: String,
    pub public_model: String,
    pub provider_status: Option<u16>,
    pub age_seconds: Option<i64>,
    pub held_credits: Option<String>,
    pub allowance_units: BTreeMap<String, String>,
    pub status: String,
}

pub(crate) async fn list_pending(
    db: &mongodb::Database,
    limit: u32,
    cursor: Option<&str>,
) -> AppResult<PendingPage> {
    if !(1..=SAMPLE as u32).contains(&limit) {
        return Err(AppError::ValidationError(
            "Limit must be between 1 and 20".into(),
        ));
    }
    let mut filter = doc! {"state":"pending_review"};
    if let Some(cursor) = cursor {
        let invalid = || AppError::ValidationError("Invalid model attempt cursor".into());
        let (time, id) = cursor.split_once(':').ok_or_else(invalid)?;
        uuid::Uuid::parse_str(id).map_err(|_| invalid())?;
        let time = if time.is_empty() {
            bson::Bson::Null
        } else {
            bson::Bson::DateTime(bson::DateTime::from_millis(
                time.parse().map_err(|_| invalid())?,
            ))
        };
        let later = if time == bson::Bson::Null {
            doc! {"$type":"date"}
        } else {
            doc! {"$gt":&time}
        };
        filter.insert(
            "$or",
            vec![
                doc! {"created_at":later},
                doc! {"created_at":time,"_id":{"$gt":id}},
            ],
        );
    }
    let mut rows: Vec<Review> = db.collection::<Review>(ATTEMPTS)
        .find(filter)
        .projection(doc! {"created_at":1,"reason":1,"public_model":1,"provider_status":1,"manual_review":1,"over_daily_cap":1})
        .sort(doc! {"created_at":1,"_id":1})
        .limit(i64::from(limit)+1).await?.try_collect().await?;
    let next_cursor = if rows.len() > limit as usize {
        rows.pop();
        rows.last().map(|r| {
            format!(
                "{}:{}",
                r.created_at
                    .map(|d| d.timestamp_millis().to_string())
                    .unwrap_or_default(),
                r.id()
            )
        })
    } else {
        None
    };
    let ids = rows.iter().map(Review::id).collect::<Vec<_>>();
    let mut holds = if ids.is_empty() {
        BTreeMap::new()
    } else {
        billing::stuck_requests::sample_holds(db, &ids).await
    };
    let now = Utc::now();
    let items = rows
        .iter()
        .map(|r| {
            let mut units = holds.remove(r.id()).unwrap_or_default();
            PendingAttempt {
                attempt_id: r.id().into(),
                reason: r
                    .reason
                    .as_deref()
                    .filter(|reason| REASONS.contains(reason))
                    .unwrap_or(UNKNOWN)
                    .into(),
                public_model: r.model().into(),
                provider_status: r.provider_status.filter(|s| (100..=599).contains(s)),
                age_seconds: r.age(now),
                held_credits: units.remove("credits").map(|v| v.to_string()),
                allowance_units: units.into_iter().map(|(k, v)| (k, v.to_string())).collect(),
                status: r.review_status().into(),
            }
        })
        .collect();
    Ok(PendingPage { items, next_cursor })
}

pub(super) async fn transition(
    db: &mongodb::Database,
    filter: Document,
    reason: &'static str,
    status: Option<u16>,
    refusal: Option<&refusal::Refusal<'_>>,
) -> AppResult<u64> {
    let mut fields =
        doc! {"state":"pending_review","reason":reason,"updated_at":bson::DateTime::now()};
    if let Some(status) = status {
        fields.insert("provider_status", i32::from(status));
    }
    if let Some(refusal) = refusal {
        fields.insert("provider_refusal", refusal.codes.clone());
    }
    let row = db.collection::<Document>(ATTEMPTS)
        .find_one_and_update(filter, doc! {"$set":fields,"$unset":{"recovery_token":""}})
        .projection(doc! {"_id":1,"public_model":1,"provider":1,"target_kind":1,"streaming":1,"provider_status":1})
        .return_document(ReturnDocument::After)
        .await?;
    let Some(row) = row else { return Ok(0) };
    bson::from_document::<Review>(row)
        .unwrap_or_default()
        .warn(reason, refusal);
    Ok(1)
}

#[derive(Deserialize)]
struct Summary {
    observed_at: bson::DateTime,
    counts: Vec<ReasonCount>,
    sample: Vec<Review>,
}

#[derive(Deserialize)]
struct ReasonCount {
    #[serde(rename = "_id")]
    reason: String,
    count: i64,
    manual_review: i64,
    over_daily_cap: i64,
    oldest: Option<bson::DateTime>,
    newest: Option<bson::DateTime>,
}

pub(crate) async fn diagnostics(
    db: &mongodb::Database,
) -> AppResult<Vec<billing::BillingStartupDiagnostic>> {
    // One pass keeps totals, extrema and the sample consistent. Only the closed
    // reason set can become group keys, regardless of the number of attempts.
    let mut cursor = db
        .collection::<Document>(ATTEMPTS)
        .aggregate([
            doc! {"$match":{"state":"pending_review"}},
            doc! {"$project":{"public_model":1,"provider_status":1,"created_at":1,"manual_review":1,"over_daily_cap":1,
            "reason":{"$cond":[{"$in":["$reason",REASONS.to_vec()]},"$reason",UNKNOWN]}}},
            doc! {"$facet":{
                "counts":[{"$group":{"_id":"$reason","count":{"$sum":1},
                    "manual_review":{"$sum":{"$cond":[{"$eq":["$manual_review",true]},1,0]}},
                    "over_daily_cap":{"$sum":{"$cond":[{"$eq":["$over_daily_cap",true]},1,0]}},
                    "oldest":{"$min":"$created_at"},"newest":{"$max":"$created_at"}}}],
                "sample":[{"$sort":{"created_at":1,"_id":1}},{"$limit":SAMPLE}],
            }},
            doc! {"$set":{"observed_at":"$$NOW"}},
        ])
        .await?;
    let Some(summary) = cursor.try_next().await? else {
        return Ok(vec![]);
    };
    let Summary {
        observed_at,
        mut counts,
        sample,
    } = bson::from_document(summary)
        .map_err(|_| AppError::Internal("Invalid model review summary".into()))?;
    let paused = billing::model_resolution::paused_count(db, observed_at).await?;
    if counts.is_empty() && paused.is_none() {
        return Ok(vec![]);
    }
    counts.sort_by(|a, b| a.reason.cmp(&b.reason));
    let total: i64 = counts.iter().map(|c| c.count).sum();
    let manual: i64 = counts.iter().map(|c| c.manual_review).sum();
    let waiting = total - manual;
    let over: i64 = counts.iter().map(|c| c.over_daily_cap).sum();
    let daily = manual - over;
    let mut detail = format!(
        "Pending attempts: {total}. Above five credits: {over}. Awaiting daily budget: {daily}. Still waiting: {waiting}."
    );
    if let Some(count) = paused {
        detail.push_str(&format!(
            " Automatic resolution is paused after {count} uncapped write-offs in the last hour."
        ));
    }
    let oldest = counts.iter().filter_map(|c| c.oldest).min();
    let newest = counts.iter().filter_map(|c| c.newest).max();
    let ids: Vec<_> = sample.iter().map(Review::id).collect();
    let holds = if ids.is_empty() {
        BTreeMap::new()
    } else {
        billing::stuck_requests::sample_holds(db, &ids).await
    };
    let now = Utc::now();
    let timestamp = |at: Option<bson::DateTime>| {
        at.map_or_else(|| UNKNOWN.into(), |t| t.to_chrono().to_rfc3339())
    };
    let mut lines = vec![
        format!(
            "oldest_created_at={} newest_created_at={}",
            timestamp(oldest),
            timestamp(newest)
        ),
        format!(
            "counts_by_reason {}",
            counts
                .iter()
                .map(|c| format!("{}={}", c.reason, c.count))
                .collect::<Vec<_>>()
                .join(" ")
        ),
    ];
    for row in &sample {
        let age = row
            .age(now)
            .map_or_else(|| UNKNOWN.into(), |s| s.to_string());
        let held = holds.get(row.id()).map_or_else(
            || "held_credits=unknown".into(),
            |units| {
                units
                    .iter()
                    .map(|(unit, amount)| format!("held_{unit}={amount}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            },
        );
        lines.push(format!(
            "attempt_id={} reason={} public_model={} provider_status={} age_seconds={age} {held} status={}",
            row.id(),
            row.reason.as_deref().unwrap_or(UNKNOWN),
            row.model(),
            row.status(),
            row.review_status()
        ));
    }
    Ok(vec![billing::BillingStartupDiagnostic {
        severity: billing::DiagnosticSeverity::Action,
        technical_details: Some(lines.join("\n")),
        code: "platform_model_usage_pending".into(),
        summary: "Platform model consumption needs review".into(),
        detail,
        remediation: "Daily budget holds retry on a later UTC day. For holds above five credits, recover authoritative evidence or have an admin review the write-off.".into(),
        detected_at: now,
    }])
}

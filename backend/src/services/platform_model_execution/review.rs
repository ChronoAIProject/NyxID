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
}

impl Review {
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

    fn warn(&self, reason: &'static str) {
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
            "platform_model_usage_pending"
        );
    }
}

pub(super) async fn transition(
    db: &mongodb::Database,
    filter: Document,
    reason: &'static str,
    status: Option<u16>,
) -> AppResult<u64> {
    let mut fields =
        doc! {"state":"pending_review","reason":reason,"updated_at":bson::DateTime::now()};
    if let Some(status) = status {
        fields.insert("provider_status", i32::from(status));
    }
    let row = db.collection::<Document>(ATTEMPTS)
        .find_one_and_update(filter, doc! {"$set":fields,"$unset":{"recovery_token":""}})
        .projection(doc! {"_id":1,"public_model":1,"provider":1,"target_kind":1,"streaming":1,"provider_status":1})
        .return_document(ReturnDocument::After)
        .await?;
    let Some(row) = row else { return Ok(0) };
    bson::from_document::<Review>(row)
        .unwrap_or_default()
        .warn(reason);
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
            doc! {"$project":{"public_model":1,"provider_status":1,"created_at":1,"manual_review":1,
            "reason":{"$cond":[{"$in":["$reason",REASONS.to_vec()]},"$reason",UNKNOWN]}}},
            doc! {"$facet":{
                "counts":[{"$group":{"_id":"$reason","count":{"$sum":1},
                    "manual_review":{"$sum":{"$cond":[{"$eq":["$manual_review",true]},1,0]}},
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
    let mut detail = format!(
        "Pending attempts: {total}. Held for manual review due to the owner's daily cap: {manual}. Still waiting: {waiting}."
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
        billing::stuck_requests::sample_holds(db, &ids)
            .await
            .unwrap_or_default()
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
        let age = row.created_at.map_or_else(
            || UNKNOWN.into(),
            |created| (now - created.to_chrono()).num_seconds().max(0).to_string(),
        );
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
            "attempt_id={} reason={} public_model={} provider_status={} age_seconds={age} {held}",
            row.id(),
            row.reason.as_deref().unwrap_or(UNKNOWN),
            row.model(),
            row.status()
        ));
    }
    Ok(vec![billing::BillingStartupDiagnostic {
        severity: billing::DiagnosticSeverity::Action,
        technical_details: Some(lines.join("\n")),
        code: "platform_model_usage_pending".into(),
        summary: "Platform model consumption needs review".into(),
        detail,
        remediation: "Recover authoritative evidence or make an explicitly reviewed write-off. Never release unknown consumption or charge reservation estimates.".into(),
        detected_at: now,
    }])
}

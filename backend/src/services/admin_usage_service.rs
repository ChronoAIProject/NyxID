//! Platform-wide, read-only meter reporting. MongoDB owns every reduction,
//! including legacy pricing, ranking order, and pagination.
use crate::services::billing::amounts::{credit_expr, legacy_credit_expr};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, Bson, Document, doc};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use crate::errors::{AppError, AppResult};
use crate::models::service_billing::BillingMetric;
use crate::models::usage_meter::COLLECTION_NAME;

pub mod analytics;
pub mod cohorts;
pub mod free_grants;
pub mod identities;
pub mod nyxbot;

const QUERY_TIMEOUT: Duration = Duration::from_secs(20);
const TOKEN_FIELDS: &[&str] = &[
    "prompt_tokens",
    "completion_tokens",
    "cached_tokens",
    "cache_creation_tokens",
    "audio_input_tokens",
    "audio_output_tokens",
    "image_input_tokens",
    "image_output_tokens",
];
const COST_FIELDS: &[&str] = &["gross_cost", "wallet_cost", "grant_cost", "allowance_cost"];
const COUNT_FIELDS: &[&str] = &[
    "requests",
    "events",
    "exact_cost_events",
    "legacy_cost_events",
    "unknown_cost_events",
];

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AdminUsageQuery {
    /// 24h (default), 7d, or 30d. Starts at the UTC hour at/before
    /// now minus the duration, ends at now; exact bounds are in the response.
    pub period: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub user: Option<String>,
    pub service: Option<String>,
    /// Comma-separated service, acting-user, and billing-account filters.
    pub services: Option<String>,
    pub actors: Option<String>,
    pub owners: Option<String>,
    /// Exact stored billing model; unknown_model selects absent identities separately.
    pub model: Option<String>,
    pub unknown_model: Option<bool>,
    /// Ranking quantity unit; defaults to tokens. Never adds unlike units.
    pub metric: Option<String>,
    /// quantity, requests, cost, total_tokens, prompt_tokens, completion_tokens,
    /// cached_tokens, cache_creation_tokens, audio_input_tokens, or
    /// audio_output_tokens, image_input_tokens, or image_output_tokens (descending).
    pub sort: Option<String>,
    pub page: Option<u64>,
    pub per_page: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageWindow {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub period: String,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageStats {
    pub requests: i64,
    pub events: i64,
    pub quantities: BTreeMap<String, i64>,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cached_tokens: i64,
    pub cache_creation_tokens: i64,
    /// Provider-reported audio subsets of prompt/completion (realtime voice
    /// and audio chat). Already included in prompt/completion counts.
    #[serde(default)]
    pub audio_input_tokens: i64,
    #[serde(default)]
    pub audio_output_tokens: i64,
    /// Provider-reported image subsets, already included in input/output.
    #[serde(default)]
    pub image_input_tokens: i64,
    #[serde(default)]
    pub image_output_tokens: i64,
    /// Prompt + completion, following provider accounting. Cache counts may
    /// overlap prompt counts and must not be added to this total.
    pub total_tokens: i64,
    pub gross_cost_micros: Option<i64>,
    #[serde(default)]
    pub gross_cost: Option<crate::models::credits::Credits>,
    pub wallet_cost_micros: Option<i64>,
    #[serde(default)]
    pub wallet_cost: Option<crate::models::credits::Credits>,
    pub grant_cost_micros: Option<i64>,
    #[serde(default)]
    pub grant_cost: Option<crate::models::credits::Credits>,
    pub allowance_cost_micros: Option<i64>,
    #[serde(default)]
    pub allowance_cost: Option<crate::models::credits::Credits>,
    pub exact_cost_events: i64,
    pub legacy_cost_events: i64,
    /// Billable legacy events whose current cached rate is unavailable.
    pub unknown_cost_events: i64,
    pub unique_users: i64,
    pub unique_services: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageIdentity {
    pub id: String,
    pub display_name: String,
    pub email: Option<String>,
    pub user_type: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
pub struct UsageServiceIdentity {
    pub service_id: Option<String>,
    pub service_slug: Option<String>,
    pub service_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageCredentialClass {
    pub credential_class: String,
    #[serde(flatten)]
    pub usage: UsageStats,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct UsageOperation {
    /// Operation price key that replaced the service's base request rate.
    pub operation: String,
    #[serde(flatten)]
    pub usage: UsageStats,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct UsageService {
    #[serde(flatten)]
    pub service: UsageServiceIdentity,
    #[serde(flatten)]
    pub usage: UsageStats,
    pub by_credential_class: Vec<UsageCredentialClass>,
    /// Usage charged at operation prices; base-rate usage is not listed.
    #[serde(default)]
    pub by_operation: Vec<UsageOperation>,
}

#[derive(Debug, Serialize, Deserialize, ToSchema)]
pub struct UsageRanking {
    pub user: UsageIdentity,
    pub billing_owner: Option<UsageIdentity>,
    #[serde(flatten)]
    pub service: UsageServiceIdentity,
    #[serde(flatten)]
    pub usage: UsageStats,
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct UsageFreshness {
    /// Exclusive source-time watermark from the last gap-free sweep: at most
    /// now minus 60 seconds, or an older unfolded terminal row. Initially epoch.
    pub rolled_up_through: DateTime<Utc>,
    pub tail_rows: i64,
    /// False when bounded consistency retries returned a best-effort result.
    pub validated: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AdminUsageResponse {
    pub freshness: UsageFreshness,
    pub window: UsageWindow,
    pub totals: UsageStats,
    pub by_service: Vec<UsageService>,
    pub by_credential_class: Vec<UsageCredentialClass>,
    pub ranking: Vec<UsageRanking>,
    pub ranking_total: i64,
    pub page: u64,
    pub per_page: u64,
    pub ranking_metric: String,
    /// Window/user-scoped options, independent of the selected service.
    pub services: Vec<UsageServiceIdentity>,
    pub selected_user: Option<UsageIdentity>,
}

impl AdminUsageResponse {
    /// For readers limited to usage data: keep the `user` filter's identity
    /// details only when that identity is in this report or is the caller, so
    /// probing arbitrary ids reveals nothing beyond what the report shows.
    pub fn limit_selected_user_to_report(&mut self, caller_id: &str) {
        if let Some(user) = &mut self.selected_user
            && self.ranking_total == 0
            && user.id != caller_id
        {
            user.display_name = "Unknown user".into();
            user.email = None;
            user.user_type = "unknown".into();
        }
    }
}

pub struct UsageParams {
    pub nyxbot: bool,
    pub unknown_model: bool,
    pub model: Option<String>,
    pub analytics: Option<analytics::AnalyticsOptions>,
    pub selection: analytics::UsageSelection,
    pub window: UsageWindow,
    pub user: Option<String>,
    pub service: Option<String>,
    pub metric: String,
    pub sort: String,
    pub page: u64,
    pub per_page: u64,
    pub offset: i64,
}

impl AdminUsageQuery {
    pub fn validate(self, now: DateTime<Utc>) -> AppResult<UsageParams> {
        let invalid = |message: &str| AppError::ValidationError(message.into());
        let window = match (self.from, self.to) {
            (Some(from), Some(to)) => {
                if self.period.is_some() {
                    return Err(invalid("Use either period or from + to"));
                }
                let parse = |value: &str| {
                    DateTime::parse_from_rfc3339(value)
                        .map(|date| date.with_timezone(&Utc))
                        .map_err(|_| invalid("from and to must be RFC 3339 timestamps"))
                };
                UsageWindow {
                    from: parse(&from)?,
                    to: parse(&to)?,
                    period: "custom".into(),
                }
            }
            (None, None) => {
                let period = self.period.unwrap_or_else(|| "24h".into());
                let days = match period.as_str() {
                    "24h" => 1,
                    "7d" => 7,
                    "30d" => 30,
                    _ => return Err(invalid("period must be 24h, 7d, or 30d")),
                };
                UsageWindow {
                    from: crate::services::billing::usage_rollup::hour(
                        now - chrono::Duration::days(days),
                    ),
                    to: now,
                    period,
                }
            }
            _ => return Err(invalid("from and to must be supplied together")),
        };
        if window.from >= window.to || window.to - window.from > chrono::Duration::days(31) {
            return Err(invalid("Usage window must be positive and at most 31 days"));
        }
        let user = self
            .user
            .map(|id| {
                uuid::Uuid::parse_str(&id)
                    .map(|id| id.to_string())
                    .map_err(|_| invalid("user must be a UUID"))
            })
            .transpose()?;
        let service = self.service.map(|value| value.trim().to_string());
        if service
            .as_ref()
            .is_some_and(|value| value.is_empty() || value.len() > 256)
        {
            return Err(invalid("service must contain 1 to 256 characters"));
        }
        let metric = self.metric.unwrap_or_else(|| "tokens".into());
        if !BillingMetric::ALL
            .iter()
            .any(|value| value.as_str() == metric)
        {
            return Err(invalid("Unknown ranking metric"));
        }
        let sort = self.sort.unwrap_or_else(|| "requests".into());
        if !["quantity", "requests", "cost", "total_tokens"].contains(&sort.as_str())
            && !TOKEN_FIELDS.contains(&sort.as_str())
        {
            return Err(invalid("Unknown ranking sort"));
        }
        let page = self.page.unwrap_or(1);
        let per_page = self.per_page.unwrap_or(25);
        if page == 0 || !(1..=100).contains(&per_page) {
            return Err(invalid(
                "page must be positive and per_page between 1 and 100",
            ));
        }
        let offset = page
            .checked_sub(1)
            .and_then(|page| page.checked_mul(per_page))
            .and_then(|offset| i64::try_from(offset).ok())
            .ok_or_else(|| invalid("page is too large"))?;
        let model = self.model.map(|value| value.trim().to_owned());
        if self.unknown_model == Some(true) && model.is_some() {
            return Err(invalid("Choose model or unknown_model"));
        }
        if model
            .as_ref()
            .is_some_and(|m| m.is_empty() || m.len() > 256)
        {
            return Err(invalid("model must contain 1 to 256 characters"));
        }
        Ok(UsageParams {
            nyxbot: false,
            unknown_model: self.unknown_model.unwrap_or(false),
            model,
            analytics: None,
            selection: analytics::UsageSelection {
                services: analytics::filter_values(self.services, false)?,
                actors: analytics::filter_values(self.actors, true)?,
                owners: analytics::filter_values(self.owners, true)?,
            },
            window,
            user,
            service,
            metric,
            sort,
            page,
            per_page,
            offset,
        })
    }
}

fn meter_filter(params: &UsageParams, include_service: bool) -> Document {
    let mut filter = doc! {
        "quantity": { "$ne": null },
        "created_at": { "$gte": bson::DateTime::from_chrono(params.window.from), "$lt": bson::DateTime::from_chrono(params.window.to) },
        "status": { "$in": ["finalized", "dead_letter"] },
        "$or": [{ "status": "finalized" }, { "status": "dead_letter", "forwarded": true }],
    };
    let mut clauses = Vec::new();
    if let Some(user) = &params.user {
        clauses.push(doc! { "$or": [{ "actor_user_id": user }, { "billing_owner_id": user }] });
    }
    params
        .selection
        .filter(&mut filter, "actor_user_id", "billing_owner_id");
    if include_service && let Some(service) = &params.service {
        clauses.push(doc! { "$or": [{ "service_slug": service }, { "service_id": service }] });
    }
    if include_service && !params.selection.services.is_empty() {
        clauses.push(doc! { "$or": [
            { "service_slug": { "$in": &params.selection.services } },
            { "service_id": { "$in": &params.selection.services } },
        ] });
    }
    if !clauses.is_empty() {
        filter.insert("$and", clauses);
    }
    filter
}

// Exact historical estimates use current cached rates, preserving null semantics.
fn legacy_cost(quantity: &str) -> Bson {
    doc! { "$multiply": [ { "$toDecimal": quantity }, "$rate_pico", crate::models::credits::Credits::from_pico(1).expect("one pico")] }.into()
}

/// Report model: the pricing model, else the provider-reported model. Legacy
/// billable rows keep their pricing model alone because their historical cost
/// is estimated from a model-keyed cached rate. Requires `meter_flags`.
pub(crate) fn reported_model_fallback() -> Bson {
    doc! { "$ifNull": ["$model", { "$cond": [
        { "$or": ["$exact", { "$eq": [{ "$ifNull": ["$wallet_id", null] }, null] }] },
        { "$ifNull": ["$reported_model", null] },
        null,
    ] }] }
    .into()
}

pub(crate) fn meter_group(legacy_dimensions: bool) -> Document {
    let mut group = doc! {
        "_id": {
            "actor": "$actor_user_id", "owner": "$billing_owner_id",
            "service_id": { "$ifNull": ["$service_id", null] },
            "service_slug": { "$ifNull": ["$service_slug", null] },
            "class": "$credential_class", "metric": "$metric", "code": "$lago_metric_code",
            "model": reported_model_fallback(), "layer": "$layer",
            "assistant_source": { "$ifNull": ["$assistant_source", null] },
            "api_key": { "$ifNull": ["$api_key_id", null] }, "acked": "$lago_acked",
            "billable": { "$ne": [{ "$ifNull": ["$wallet_id", null] }, null] },
        },
        "quantity": { "$sum": "$quantity" }, "events": { "$sum": 1 },
        "requests": { "$sum": { "$cond": ["$primary", 1, 0] } },
        "exact_cost_events": { "$sum": { "$cond": ["$exact", 1, 0] } },
        "legacy_cost_events": { "$sum": { "$cond": ["$exact", 0, 1] } },
        "legacy_quantity": { "$sum": { "$cond": ["$exact", 0, "$quantity"] } },
        "legacy_allowance_quantity": { "$sum": { "$cond": ["$exact", 0, { "$sum": "$funding.allowance_consumptions.quantity" }] } },
        "legacy_grant_cost": { "$sum": { "$cond": ["$exact", 0, { "$sum": { "$map": { "input": { "$ifNull": ["$funding.grant_consumptions", []] }, "as": "allocation", "in": credit_expr("$$allocation.amount") } } }] } },
    };
    // Modern free provenance needs no key/ack dimensions. Keep historical key
    // identity until folded, and retain the existing billable display contract.
    let key = group.get_document_mut("_id").expect("group key");
    let retain_key = doc! { "$or": [{ "$ne": [{ "$ifNull": ["$wallet_id", null] }, null] }, { "$eq": [{ "$ifNull": ["$assistant_source", null] }, null] }] };
    key.insert(
        "api_key",
        doc! { "$cond": [retain_key.clone(), { "$ifNull": ["$api_key_id", null] }, null] },
    );
    key.insert(
        "acked",
        doc! { "$cond": [retain_key, "$lago_acked", false] },
    );
    for field in TOKEN_FIELDS {
        group.insert(
            *field,
            doc! { "$sum": { "$cond": ["$primary", { "$ifNull": [token_source(field), 0] }, 0] } },
        );
    }
    for (field, source) in COST_FIELDS.iter().zip([
        "total_charge",
        "wallet_funded",
        "grant_funded",
        "allowance_funded",
    ]) {
        group.insert(
            *field,
            doc! { "$sum": credit_expr(format!("$funding.{source}")) },
        );
    }
    if !legacy_dimensions {
        let key = group.get_document_mut("_id").expect("literal group key");
        key.remove("api_key");
        key.remove("acked");
    }
    group
}

/// Meter-row source path for a token measure.
fn token_source(field: &str) -> String {
    match field {
        "audio_input_tokens" => "$audio_tokens.input_tokens".into(),
        "audio_output_tokens" => "$audio_tokens.output_tokens".into(),
        "image_input_tokens" => "$image_tokens.input_tokens".into(),
        "image_output_tokens" => "$image_tokens.output_tokens".into(),
        _ => format!("$token_breakdown.{field}"),
    }
}

pub(crate) fn meter_flags() -> Document {
    doc! { "$set": {
        "primary": { "$and": [{ "$eq": ["$layer", "platform"] }, { "$eq": ["$transaction_id", { "$concat": ["$billing_request_id", ":platform"] }] }] },
        "exact": crate::services::billing::amounts::funding_cost_present(),
    } }
}

/// First group at the billing display's exact/legacy rate dimensions, plus
/// actor/owner/credential attribution. No per-row rate queries or Rust sums.
fn base_pipeline(params: &UsageParams) -> Vec<Document> {
    let group = meter_group(true);
    let mut costs = Document::new();
    for (field, legacy) in COST_FIELDS.iter().zip([
        Bson::String("$legacy_gross".into()),
        doc! { "$max": [0, { "$subtract": [{ "$subtract": ["$legacy_gross", "$legacy_allowance"] }, "$legacy_grant_cost"] }] }.into(),
        Bson::String("$legacy_grant_cost".into()), Bson::String("$legacy_allowance".into()),
    ]) {
        let sum: Bson = doc! { "$add": [format!("${field}"), legacy] }.into();
        let billable: Bson = if *field == "grant_cost" { sum } else {
            doc! { "$cond": ["$unknown", { "$cond": [{ "$gt": ["$exact_cost_events", 0] }, format!("${field}"), null] }, sum] }.into()
        };
        costs.insert(*field, doc! { "$cond": ["$_id.billable", billable, 0] });
    }
    costs.insert(
        "unknown_cost_events",
        doc! { "$cond": ["$unknown", "$legacy_cost_events", 0] },
    );
    vec![
        doc! { "$match": meter_filter(params, true) },
        doc! { "$set": {
            "primary": { "$and": [{ "$eq": ["$layer", "platform"] }, { "$eq": ["$transaction_id", { "$concat": ["$billing_request_id", ":platform"] }] }] },
            "exact": crate::services::billing::amounts::funding_cost_present(),
        } },
        doc! { "$group": group },
        // _id equality lookups choose model-specific before generic. Only
        // historical billable groups need a cached rate, including stale rates
        // exactly as on /billing/usage.
        doc! { "$set": {
            "rate_ids": { "$cond": [ { "$and": ["$_id.billable", { "$gt": ["$legacy_quantity", 0] }] },
                [{ "$concat": ["$_id.code", ":", { "$ifNull": ["$_id.model", "*"] }] }, { "$concat": ["$_id.code", ":*"] }], [] ] },
        } },
        doc! { "$lookup": { "from": "billing_rate_cache", "localField": "rate_ids", "foreignField": "_id", "as": "rates" } },
        doc! { "$set": { "rate": { "$ifNull": [
            { "$arrayElemAt": [{ "$filter": { "input": "$rates", "as": "rate", "cond": { "$eq": ["$$rate._id", { "$arrayElemAt": ["$rate_ids", 0] }] } } }, 0] },
            { "$arrayElemAt": ["$rates", 0] },
        ] } } },
        doc! { "$set": {
            "rate_pico": { "$toDecimal": { "$ifNull": ["$rate.credits_per_unit_pico", { "$multiply": [{ "$toDecimal": { "$ifNull": ["$rate.credits_per_unit_micros", 0] } }, 1_000_000] }] } },
            "unknown": { "$and": ["$_id.billable", { "$gt": ["$legacy_quantity", 0] }, { "$eq": [{ "$size": "$rates" }, 0] }] },
        } },
        doc! { "$set": { "legacy_gross": legacy_cost("$legacy_quantity"), "legacy_allowance": legacy_cost("$legacy_allowance_quantity") } },
        doc! { "$set": costs },
    ]
}

fn sum_fields(group: &mut Document, source_prefix: &str) {
    for field in COUNT_FIELDS.iter().chain(TOKEN_FIELDS) {
        group.insert(*field, doc! { "$sum": format!("{source_prefix}{field}") });
    }
    for field in COST_FIELDS {
        // Decimal accumulation preserves exact credits even when a platform
        // total exceeds int64; clamp only the legacy response projection.
        group.insert(
            *field,
            doc! { "$sum": { "$ifNull": [format!("{source_prefix}{field}"), 0] } },
        );
        group.insert(format!("{field}_known"), doc! { "$sum": { "$cond": [{ "$ne": [{ "$ifNull": [format!("{source_prefix}{field}"), null] }, null] }, 1, 0] } });
    }
}

/// Two-stage metric/entity reduction keeps unlike units separate. Distinct sets
/// contain users/services, never individual request IDs (primary IDs are unique).
fn rollup(dimensions: &[&str]) -> Vec<Document> {
    rollup_inner(dimensions, true)
}

fn rollup_inner(dimensions: &[&str], include_distinct: bool) -> Vec<Document> {
    let entity: Document = dimensions
        .iter()
        .map(|field| (field.to_string(), Bson::String(format!("$_id.{field}"))))
        .collect();
    let mut metric = doc! {
        "_id": { "entity": entity, "metric": "$_id.metric" },
        "quantity": { "$sum": "$quantity" },
    };
    if include_distinct {
        metric.insert("users", doc! { "$addToSet": "$_id.actor" });
        metric.insert(
            "services",
            doc! { "$addToSet": { "$ifNull": ["$_id.service_id", "$_id.service_slug"] } },
        );
    }
    sum_fields(&mut metric, "$");
    let mut entity = doc! {
        "_id": "$_id.entity",
        "quantities": { "$push": { "k": "$_id.metric", "v": "$quantity" } },
    };
    if include_distinct {
        entity.insert("users", doc! { "$push": "$users" });
        entity.insert("services", doc! { "$push": "$services" });
    }
    sum_fields(&mut entity, "$");
    // Preserve nulls across the metric reduction, rather than counting its
    // $sum's synthetic zero as a known cost.
    for field in COST_FIELDS {
        entity.insert(
            format!("{field}_known"),
            doc! { "$sum": format!("${field}_known") },
        );
    }
    let mut project = doc! {
        "_id": 1, "quantities": { "$arrayToObject": "$quantities" },
        "total_tokens": { "$add": ["$prompt_tokens", "$completion_tokens"] },
    };
    for field in COUNT_FIELDS.iter().chain(TOKEN_FIELDS) {
        project.insert(*field, 1);
    }
    for field in COST_FIELDS {
        // Decimal128 remains native through the response document. Converting
        // every grouped amount to a string here adds a BSON allocation and
        // reparsing step on the hot admin path.
        project.insert(*field, doc! { "$cond": [{ "$gt": [format!("${field}_known"), 0] }, format!("${field}"), null] });
    }
    if include_distinct {
        for field in ["users", "services"] {
            project.insert(format!("unique_{field}"), doc! { "$size": { "$reduce": {
                "input": format!("${field}"), "initialValue": [], "in": { "$setUnion": ["$$value", "$$this"] },
            } } });
        }
    } else {
        project.insert("unique_users", doc! { "$literal": 0_i64 });
        project.insert("unique_services", doc! { "$literal": 0_i64 });
    }
    vec![
        doc! { "$group": metric },
        doc! { "$group": entity },
        doc! { "$project": project },
    ]
}

#[cfg(test)]
fn summary_pipeline(params: &UsageParams) -> Vec<Document> {
    let mut pipeline = base_pipeline(params);
    pipeline.push(doc! { "$facet": {
        "totals": rollup(&[]),
        "services": rollup(&["service_id", "service_slug"]),
        "classes": rollup(&["class"]),
        "service_classes": rollup(&["service_id", "service_slug", "class"]),
    } });
    pipeline
}

#[cfg(test)]
fn ranking_pipeline(params: &UsageParams) -> Vec<Document> {
    let mut pipeline = base_pipeline(params);
    pipeline.extend(rollup(&["actor", "owner", "service_id", "service_slug"]));
    pipeline.push(doc! { "$facet": {
        "ranking": ranking_stages(params),
        "total": [{ "$count": "count" }],
    } });
    pipeline
}

fn ranking_stages(params: &UsageParams) -> Vec<Document> {
    let sort = match params.sort.as_str() {
        "quantity" => format!("quantities.{}", params.metric),
        "cost" => "gross_cost".into(),
        value => value.into(),
    };
    vec![
        doc! { "$sort": { sort: -1, "_id.actor": 1, "_id.owner": 1, "_id.service_slug": 1, "_id.service_id": 1 } },
        doc! { "$skip": params.offset },
        doc! { "$limit": params.per_page as i64 },
    ]
}

pub(crate) fn query_error(error: mongodb::error::Error) -> AppError {
    if matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(command) if command.code == 50)
    {
        AppError::AdminUsageQueryTimeout
    } else {
        error.into()
    }
}

#[cfg(test)]
async fn aggregate(db: &mongodb::Database, pipeline: Vec<Document>) -> AppResult<Vec<Document>> {
    db.collection::<Document>(COLLECTION_NAME)
        .aggregate(pipeline)
        .max_time(QUERY_TIMEOUT)
        .allow_disk_use(true)
        .await
        .map_err(query_error)?
        .try_collect()
        .await
        .map_err(query_error)
}

fn documents(document: &Document, key: &str) -> AppResult<Vec<Document>> {
    document
        .get_array(key)
        .map_err(|error| AppError::Internal(error.to_string()))?
        .iter()
        .map(|value| {
            value
                .as_document()
                .cloned()
                .ok_or_else(|| AppError::Internal("Invalid usage aggregation result".into()))
        })
        .collect()
}

fn stats(document: &Document) -> AppResult<UsageStats> {
    let mut document = document.clone();
    for field in COST_FIELDS {
        if let Some(value) = document.get(*field).cloned()
            && matches!(value, Bson::Decimal128(_) | Bson::Int32(_) | Bson::Int64(_))
        {
            let credits = crate::models::credits::Credits::from_bson(value, 1)?;
            document.insert(*field, credits.to_string());
            // Legacy display projections are derived once, after the exact
            // aggregation, instead of multiplying every grouped BSON value in
            // MongoDB's hot reduction.
            document.insert(format!("{field}_micros"), credits.display_micros());
        }
    }
    bson::from_document(document).map_err(|error| AppError::Internal(error.to_string()))
}
fn id(document: &Document) -> AppResult<&Document> {
    document
        .get_document("_id")
        .map_err(|error| AppError::Internal(error.to_string()))
}
fn service_key(document: &Document) -> (Option<String>, Option<String>) {
    (
        document.get_str("service_id").ok().map(str::to_string),
        document.get_str("service_slug").ok().map(str::to_string),
    )
}

pub async fn get_usage(
    db: &mongodb::Database,
    params: UsageParams,
) -> AppResult<AdminUsageResponse> {
    // A wall-clock bound covers cursor iteration and enrichment as well as the
    // server-side maxTimeMS on each aggregation.
    tokio::time::timeout(
        QUERY_TIMEOUT + Duration::from_secs(2),
        get_usage_inner(db, params),
    )
    .await
    .map_err(|_| AppError::AdminUsageQueryTimeout)?
}

async fn get_usage_inner(
    db: &mongodb::Database,
    params: UsageParams,
) -> AppResult<AdminUsageResponse> {
    let (result, freshness) = fast_aggregate(db, &params).await?;
    let summary = &result;
    let ranking = &result;
    let options = documents(&result, "options")?;
    let rank_rows = documents(ranking, "ranking")?;
    let service_rows = documents(summary, "services")?;
    let mut user_ids = HashSet::new();
    if let Some(user) = &params.user {
        user_ids.insert(user.clone());
    }
    for row in &rank_rows {
        for field in ["actor", "owner"] {
            if let Ok(value) = id(row)?.get_str(field) {
                user_ids.insert(value.to_string());
            }
        }
    }
    let mut service_ids = HashSet::new();
    let mut service_slugs = HashSet::new();
    for row in options
        .iter()
        .chain(service_rows.iter())
        .chain(rank_rows.iter())
    {
        let (sid, slug) = service_key(id(row)?);
        if let Some(sid) = sid {
            service_ids.insert(sid);
        }
        if let Some(slug) = slug {
            service_slugs.insert(slug);
        }
    }
    let user_ids: Vec<_> = user_ids.into_iter().collect();
    let users = crate::services::reporting_identity_service::resolve(db, &user_ids, QUERY_TIMEOUT);
    let services = async {
        db.collection::<Document>(crate::models::downstream_service::COLLECTION_NAME)
            .find(doc! { "$or": [{ "_id": { "$in": service_ids.into_iter().collect::<Vec<_>>() } }, { "slug": { "$in": service_slugs.into_iter().collect::<Vec<_>>() } }] })
            .projection(doc! { "name": 1, "slug": 1 }).max_time(QUERY_TIMEOUT)
            .await?.try_collect::<Vec<Document>>().await
    };
    let (users, services) = tokio::try_join!(users, services).map_err(query_error)?;
    let identity = |uid: &str| {
        let user = users.get(uid);
        UsageIdentity {
            id: uid.into(),
            display_name: user.map(|u| u.label()).unwrap_or("Unknown user").into(),
            email: user.and_then(|u| u.email.clone()),
            user_type: user
                .map(|u| u.user_type.as_str())
                .unwrap_or("unknown")
                .into(),
        }
    };
    let mut services_by_ref = HashMap::new();
    for service in services {
        let value = UsageServiceIdentity {
            service_id: service.get_str("_id").ok().map(str::to_string),
            service_slug: service.get_str("slug").ok().map(str::to_string),
            service_name: service.get_str("name").unwrap_or("Unknown service").into(),
        };
        for key in [&value.service_id, &value.service_slug]
            .into_iter()
            .flatten()
        {
            services_by_ref.insert(key.clone(), value.clone());
        }
    }
    let service_identity = |key: &Document| {
        let (service_id, service_slug) = service_key(key);
        let known = service_id
            .as_ref()
            .and_then(|id| services_by_ref.get(id))
            .or_else(|| {
                service_slug
                    .as_ref()
                    .and_then(|slug| services_by_ref.get(slug))
            });
        UsageServiceIdentity {
            service_id,
            service_slug: service_slug.or_else(|| known.and_then(|s| s.service_slug.clone())),
            service_name: known
                .map(|s| s.service_name.clone())
                .unwrap_or_else(|| "Unknown service".into()),
        }
    };
    let class_row = |row: &Document| -> AppResult<UsageCredentialClass> {
        Ok(UsageCredentialClass {
            credential_class: id(row)?.get_str("class").unwrap_or("unknown").into(),
            usage: stats(row)?,
        })
    };
    let mut service_classes: HashMap<_, Vec<_>> = HashMap::new();
    for row in documents(summary, "service_classes")? {
        service_classes
            .entry(service_key(id(&row)?))
            .or_default()
            .push(class_row(&row)?);
    }
    let mut service_operations: HashMap<_, Vec<_>> = HashMap::new();
    for row in documents(summary, "service_operations")? {
        let key = id(&row)?;
        let Ok(operation) = key.get_str("operation") else {
            continue;
        };
        service_operations
            .entry(service_key(key))
            .or_default()
            .push(UsageOperation {
                operation: operation.to_owned(),
                usage: stats(&row)?,
            });
    }
    let mut by_service = Vec::new();
    for row in service_rows {
        let key = service_key(id(&row)?);
        let mut by_operation = service_operations.remove(&key).unwrap_or_default();
        by_operation.sort_by(|a, b| a.operation.cmp(&b.operation));
        by_service.push(UsageService {
            service: service_identity(id(&row)?),
            usage: stats(&row)?,
            by_credential_class: service_classes.remove(&key).unwrap_or_default(),
            by_operation,
        });
    }
    by_service.sort_by(|a, b| {
        a.service
            .service_slug
            .cmp(&b.service.service_slug)
            .then(a.service.service_id.cmp(&b.service.service_id))
    });
    let mut rows = Vec::new();
    for row in rank_rows {
        let key = id(&row)?;
        let actor = key.get_str("actor").unwrap_or("");
        let owner = key.get_str("owner").unwrap_or(actor);
        rows.push(UsageRanking {
            user: identity(actor),
            billing_owner: (owner != actor).then(|| identity(owner)),
            service: service_identity(key),
            usage: stats(&row)?,
        });
    }
    let totals = documents(summary, "totals")?
        .first()
        .map(stats)
        .transpose()?
        .unwrap_or_default();
    let ranking_total = documents(ranking, "total")?
        .first()
        .and_then(|row| row.get("count"))
        .and_then(|value| match value {
            Bson::Int32(n) => Some(i64::from(*n)),
            Bson::Int64(n) => Some(*n),
            _ => None,
        })
        .unwrap_or(0);
    Ok(AdminUsageResponse {
        freshness,
        window: params.window,
        totals,
        by_service,
        by_credential_class: documents(summary, "classes")?
            .iter()
            .map(class_row)
            .collect::<AppResult<_>>()?,
        ranking: rows,
        ranking_total,
        page: params.page,
        per_page: params.per_page,
        ranking_metric: params.metric,
        services: options
            .iter()
            .map(|row| id(row).map(service_identity))
            .collect::<AppResult<_>>()?,
        selected_user: params.user.as_deref().map(identity),
    })
}

fn source_filter(
    params: &UsageParams,
    bucket: &str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Document {
    let mut filter = doc! { bucket: { "$gte": bson::DateTime::from_chrono(start), "$lt": bson::DateTime::from_chrono(end) } };
    if let Some(user) = &params.user {
        filter.insert("$or", vec![doc! { "actor": user }, doc! { "owner": user }]);
    }
    params.selection.filter(&mut filter, "actor", "owner");
    filter
}

fn exact_or_legacy_credit_expr(exact: Bson, legacy: Bson) -> Bson {
    doc! {
        "$cond": [
            { "$ne": [{ "$type": exact.clone() }, "missing"] },
            exact,
            legacy_credit_expr(doc! { "$convert": {
                "input": legacy, "to": "decimal", "onError": Bson::Null, "onNull": Bson::Null,
            } }.into()),
        ]
    }
    .into()
}

/// Before the rollup marker exists, read both released legacy mirrors and the
/// exact keys. Once the marker is durable, the covering index can use the
/// plain exact path without per-document type inspection.
pub(crate) fn rollup_credit_expr(field: &str, normalized: bool) -> Bson {
    if normalized {
        return format!("$query_{field}").into();
    }
    let legacy = if field == "legacy_grant_cost" {
        "legacy_grant".to_owned()
    } else {
        format!("{field}_micros")
    };
    let exact = format!("$query_costs.{field}");
    let old = format!("$query_costs.{legacy}");
    doc! { "$cond": [
        { "$ne": [{ "$type": &exact }, "missing"] }, &exact,
        { "$cond": [
            { "$ne": [{ "$type": &old }, "missing"] },
            exact_or_legacy_credit_expr(Bson::String(exact), Bson::String(old)),
            exact_or_legacy_credit_expr(format!("${field}").into(), format!("${legacy}").into()),
        ] },
    ] }
    .into()
}

fn partition_credit_expr(field: &str, normalized: bool) -> Bson {
    let exact = format!("$part.{field}");
    if normalized {
        return exact.into();
    }
    let legacy = if field == "legacy_grant_cost" {
        "legacy_grant".to_owned()
    } else {
        format!("{field}_micros")
    };
    exact_or_legacy_credit_expr(exact.into(), format!("$part.{legacy}").into())
}

fn selected_stages(params: &UsageParams) -> Vec<Document> {
    let mut stages = Vec::new();
    if let Some(service) = &params.service {
        stages.push(doc! { "$match": { "$or": [{ "_id.service_id": service }, { "_id.service_slug": service }] } });
    }
    if !params.selection.services.is_empty() {
        stages.push(doc! { "$match": { "$or": [
            { "_id.service_id": { "$in": &params.selection.services } },
            { "_id.service_slug": { "$in": &params.selection.services } },
        ] } });
    }
    stages
}

fn reduced_stages(params: &UsageParams, dimensions: &[&str]) -> Vec<Document> {
    let mut stages = selected_stages(params);
    stages.extend(rollup(dimensions));
    stages
}

fn reduced_without_distinct(params: &UsageParams, dimensions: &[&str]) -> Vec<Document> {
    let mut stages = selected_stages(params);
    stages.extend(rollup_inner(dimensions, false));
    stages
}

fn fast_pipeline_prefix(
    params: &UsageParams,
    rates: Document,
    folded_before: Option<DateTime<Utc>>,
    daily_ready: bool,
    rollup_normalized: bool,
    analytics_granularity: Option<&'static str>,
) -> Vec<Document> {
    use crate::services::billing::usage_rollup::{DIMENSIONS, MEASURES, day, hour};
    let from_hour = hour(params.window.from);
    let start = if params.window.from == from_hour {
        from_hour
    } else {
        from_hour + chrono::Duration::hours(1)
    };
    // The journal publishes an upper bound before any summary increment. A
    // live end beyond that bound can include the current, partially filled
    // bucket. Historical custom edges still read their indexed raw ranges.
    let to_hour = hour(params.window.to);
    let include_partial_end =
        params.window.to > to_hour && folded_before.is_some_and(|bound| bound <= params.window.to);
    let end = (to_hour + chrono::Duration::hours(i64::from(include_partial_end))).max(start);
    let mut key = Document::new();
    for field in DIMENSIONS {
        key.insert(*field, format!("${field}"));
    }
    let mut raw_group = meter_group(true);
    raw_group.insert(
        "tail_rows",
        doc! { "$sum": { "$cond": [{ "$eq": ["$rollup_pending", false] }, 0_i64, 1_i64] } },
    );
    if let Some(granularity) = analytics_granularity {
        raw_group
            .get_document_mut("_id")
            .expect("group key")
            .insert("bucket", analytics::bucket_expr(granularity, "$created_at"));
    }
    // BSON object key order is significant to grouping. Rebuild one canonical
    // key for both raw groups and unfolded summaries before exact reduction.
    let canonical_key: Document = raw_group
        .get_document("_id")
        .expect("literal group key")
        .keys()
        .map(|field| (field.clone(), Bson::String(format!("$_id.{field}"))))
        .collect();
    let mut regroup = doc! { "_id": "$_id", "tail_rows": { "$sum": "$tail_rows" } };
    for field in MEASURES {
        regroup.insert(*field, doc! { "$sum": format!("${field}") });
    }
    let mut initial_group = regroup.clone();
    initial_group.insert("_id", "$single_display_key");
    if let Some(granularity) = analytics_granularity {
        initial_group.insert("_id", doc! { "$mergeObjects": ["$single_display_key", { "bucket": analytics::bucket_expr(granularity, doc! { "$ifNull": ["$hour", "$day"] }) }] });
    }
    initial_group.remove("rows_folded");
    initial_group.insert("tail_rows", doc! { "$sum": 0_i64 });
    let mut partition_group = regroup.clone();
    partition_group.insert("_id", canonical_key);
    for field in COST_FIELDS.iter().chain([&"legacy_grant_cost"]) {
        initial_group.insert(
            *field,
            doc! { "$sum": rollup_credit_expr(field, rollup_normalized) },
        );
        partition_group.insert(*field, doc! { "$sum": format!("${field}") });
    }
    let mut unfold = doc! { "_id": { "$mergeObjects": [key, { "$ifNull": ["$part.key", {}] }] }, "tail_rows": 0_i64 };
    if let Some(granularity) = analytics_granularity {
        unfold
            .get_document_mut("_id")
            .expect("unfold key")
            .get_array_mut("$mergeObjects")
            .expect("merge objects")
            .push(
                doc! { "bucket": analytics::bucket_expr(granularity, doc! { "$ifNull": ["$hour", "$day"] }) }
                    .into(),
            );
    }
    for field in MEASURES {
        let value = if COST_FIELDS.contains(field) || *field == "legacy_grant_cost" {
            partition_credit_expr(field, rollup_normalized)
        } else {
            format!("$part.{field}").into()
        };
        unfold.insert(*field, value);
    }
    let parts: Bson = doc! { "$map": { "input": { "$objectToArray": { "$ifNull": ["$cost_partitions", {}] } }, "as": "entry", "in": "$$entry.v" } }.into();
    let mut residual = doc! { "key": {} };
    for field in MEASURES {
        let money = COST_FIELDS.contains(field) || *field == "legacy_grant_cost";
        let root = if money {
            rollup_credit_expr(field, rollup_normalized)
        } else {
            format!("${field}").into()
        };
        let part = if money {
            exact_or_legacy_credit_expr(
                format!("$$entry.{field}").into(),
                format!(
                    "$$entry.{}",
                    crate::services::billing::usage_rollup::legacy_measure(field)
                )
                .into(),
            )
        } else {
            format!("$$entry.{field}").into()
        };
        residual.insert(*field, doc! { "$subtract": [{ "$ifNull": [root, 0_i64] }, { "$sum": { "$map": { "input": parts.clone(), "as": "entry", "in": { "$ifNull": [part, 0_i64] } } } }] });
    }
    // Residual values are already exact; their money expressions read exact keys.
    let partition_pipeline = vec![
        doc! { "$set": { "residual": residual, "parts": parts } },
        doc! { "$set": { "part": { "$concatArrays": ["$parts", { "$cond": [
            { "$gt": ["$residual.rows_folded", 0_i64] }, ["$residual"], [],
        ] }] } } },
        doc! { "$unwind": "$part" },
        doc! { "$set": unfold },
        doc! { "$group": partition_group },
    ];
    let raw_filter = |from: DateTime<Utc>, to: DateTime<Utc>, pending_only: bool| {
        let mut filter = meter_filter(params, false);
        // Keep status/date as one indexable range for historical raw edges.
        filter.remove("$or");
        filter.insert(
            "$expr",
            doc! { "$or": [{ "$eq": ["$status", "finalized"] }, { "$eq": ["$forwarded", true] }] },
        );
        filter.insert("created_at", doc! { "$gte": bson::DateTime::from_chrono(from), "$lt": bson::DateTime::from_chrono(to) });
        if pending_only {
            filter.insert("rollup_pending", doc! { "$in": [true, null] });
        }
        filter
    };
    // The root scan is always the pending tail so the aggregate's explicit
    // index hint applies to it. MongoDB may otherwise choose the old status/date
    // index inside unionWith and fetch every already-folded row in the window.
    // An inverted/empty interior range correctly produces no root documents.
    let mut pipeline = vec![
        doc! { "$match": raw_filter(start.max(params.window.from), end.min(params.window.to), true) },
        meter_flags(),
        doc! { "$group": raw_group.clone() },
    ];
    let first_day = day(start) + chrono::Duration::days(i64::from(day(start) < start));
    let last_day = day(params.window.to).min(day(end));
    let hourly = crate::models::usage_rollup_hourly::COLLECTION_NAME;
    let daily = crate::models::usage_rollup_daily::COLLECTION_NAME;
    let ranges = if daily_ready && first_day < last_day && analytics_granularity != Some("hour") {
        vec![
            (hourly, "hour", start, first_day),
            (daily, "day", first_day, last_day),
            (hourly, "hour", last_day, end),
        ]
    } else {
        vec![(hourly, "hour", start, end)]
    };
    for (collection, bucket, from, to) in ranges {
        if from >= to {
            continue;
        }
        let mut single_filter = source_filter(params, bucket, from, to);
        single_filter.insert("single_display_key", doc! { "$ne": null });
        let mut partition_filter = source_filter(params, bucket, from, to);
        partition_filter.insert("single_display_key", Bson::Null);
        if params.nyxbot {
            // Legacy writers may rebuild the single-key shortcut from a lone
            // new free partition while older root-only measures still exist.
            // Free assistant reports always read partitions plus the residual.
            single_filter.insert("billable", true);
            partition_filter.remove("single_display_key");
            partition_filter.insert(
                "$and",
                vec![doc! { "$or": [{ "billable": false }, { "single_display_key": Bson::Null }] }],
            );
        }
        let mut partitions = vec![doc! { "$match": partition_filter }];
        partitions.extend(partition_pipeline.clone());
        pipeline.extend([
            doc! { "$unionWith": { "coll": collection, "pipeline": [
                doc! { "$match": single_filter }, doc! { "$group": initial_group.clone() },
            ] } },
            doc! { "$unionWith": { "coll": collection, "pipeline": partitions } },
        ]);
    }
    for (from, to) in [
        (params.window.from, start.min(params.window.to)),
        (end.max(params.window.from), params.window.to),
    ] {
        if from < to {
            pipeline.push(doc! { "$unionWith": { "coll": COLLECTION_NAME, "pipeline": [
                doc! { "$match": raw_filter(from, to, false) }, meter_flags(), doc! { "$group": raw_group.clone() },
            ] } });
        }
    }
    pipeline.push(doc! { "$group": regroup });
    if params.nyxbot {
        pipeline.extend(nyxbot::attribution_stages());
    }
    pipeline.extend([
        doc! { "$set": { "rate": { "$ifNull": [
            { "$getField": { "field": { "$concat": ["$_id.code", ":", { "$ifNull": ["$_id.model", "*"] }] }, "input": { "$literal": rates.clone() } } },
            { "$getField": { "field": { "$concat": ["$_id.code", ":*"] }, "input": { "$literal": rates } } }, null,
        ] } } },
    ]);
    let mut price = base_pipeline(params).split_off(6);
    price[0].get_document_mut("$set").expect("price set").insert("unknown", doc! { "$and": ["$_id.billable", { "$gt": ["$legacy_quantity", 0] }, { "$eq": [{ "$ifNull": ["$rate", null] }, null] }] });
    pipeline.extend(price);
    pipeline.push(doc! { "$set": { "_id.model": { "$let": { "vars": { "model": { "$trim": { "input": { "$ifNull": ["$_id.model", ""] } } } }, "in": { "$cond": [{ "$eq": ["$$model", ""] }, null, "$$model"] } } } } });
    if let Some(model) = &params.model {
        pipeline.push(doc! { "$match": { "_id.model": model } });
    }
    if params.unknown_model {
        pipeline.push(doc! { "$match": { "_id.model": Bson::Null } });
    }
    pipeline
}

fn fast_analytics_batch_pipeline(
    params: &UsageParams,
    granularity: &'static str,
    panels: &[analytics::AnalyticsOptions],
    rates: Document,
    folded_before: Option<DateTime<Utc>>,
    daily_ready: bool,
    rollup_normalized: bool,
) -> Vec<Document> {
    let mut pipeline = fast_pipeline_prefix(
        params,
        rates,
        folded_before,
        daily_ready,
        rollup_normalized,
        Some(granularity),
    );
    let selected = selected_stages(params);
    let reduced = |dimensions: &[&str]| reduced_stages(params, dimensions);
    let reduced_trend = |dimensions: &[&str]| reduced_without_distinct(params, dimensions);
    pipeline.push(
        doc! { "$facet": analytics::batch_facets(panels, &selected, &reduced, &reduced_trend) },
    );
    pipeline
}

fn fast_pipeline(
    params: &UsageParams,
    rates: Document,
    operations: Document,
    folded_before: Option<DateTime<Utc>>,
    daily_ready: bool,
    rollup_normalized: bool,
) -> Vec<Document> {
    let mut pipeline = fast_pipeline_prefix(
        params,
        rates,
        folded_before,
        daily_ready,
        rollup_normalized,
        params.analytics.as_ref().map(|options| options.granularity),
    );
    let reduced = |dimensions: &[&str]| reduced_stages(params, dimensions);
    if params.nyxbot {
        pipeline.push(doc! { "$facet": nyxbot::facets(params, &reduced) });
        return pipeline;
    }
    if let Some(options) = &params.analytics {
        let selected = selected_stages(params);
        let reduced_trend = |dimensions: &[&str]| reduced_without_distinct(params, dimensions);
        pipeline.push(doc! { "$facet": options.facets(&selected, &reduced, &reduced_trend) });
        return pipeline;
    }
    let mut ranking = reduced(&["actor", "owner", "service_id", "service_slug"]);
    ranking.extend(ranking_stages(params));
    let mut total = reduced(&["actor", "owner", "service_id", "service_slug"]);
    total.push(doc! { "$count": "count" });
    let mut freshness = selected_stages(params);
    freshness.push(doc! { "$group": { "_id": null, "tail_rows": { "$sum": "$tail_rows" } } });
    // Each operation price has its own Lago metric code, so the existing code
    // dimension identifies operation usage without another rollup field.
    let mut service_operations = selected_stages(params);
    service_operations.extend([
        doc! { "$match": { "_id.code": { "$regex": OPERATION_CODE_PATTERN } } },
        doc! { "$set": { "_id.operation": { "$ifNull": [
            { "$getField": { "field": "$_id.code", "input": { "$literal": operations } } },
            { "$arrayElemAt": [{ "$getField": { "field": "captures", "input": {
                "$regexFind": { "input": "$_id.code", "regex": OPERATION_CODE_PATTERN },
            } } }, 0] },
        ] } } },
    ]);
    service_operations.extend(rollup(&["service_id", "service_slug", "operation"]));
    pipeline.push(doc! { "$facet": {
        "totals": reduced(&[]), "services": reduced(&["service_id", "service_slug"]),
        "classes": reduced(&["class"]), "service_classes": reduced(&["service_id", "service_slug", "class"]),
        "service_operations": service_operations,
        "ranking": ranking, "total": total, "freshness": freshness,
        "options": [ { "$group": { "_id": { "service_id": "$_id.service_id", "service_slug": "$_id.service_slug" } } }, { "$sort": { "_id.service_slug": 1, "_id.service_id": 1 } } ],
    } });
    pipeline
}

/// Operation price codes, `platform_svc_{slug}_{byok|pk}_op_{key}`; the
/// capture is the normalized key of a price that is no longer configured.
const OPERATION_CODE_PATTERN: &str = "^platform_svc_.+?_(?:byok|pk)_op_(.+)$";

/// Configured operation keys by Lago metric code. Codes are normalized keys,
/// so this map restores the exact key that `/billing/usage` reports.
async fn operation_keys(db: &mongodb::Database) -> AppResult<Document> {
    const LANES: [&str; 2] = ["byok_pricing", "platform_key_pricing"];
    let services: Vec<Document> = db
        .collection::<Document>(crate::models::downstream_service::COLLECTION_NAME)
        .find(doc! { "$or": LANES.map(|lane| doc! { format!("billing.{lane}.operations.0"): { "$exists": true } }).to_vec() })
        .projection(LANES.into_iter().map(|lane| (format!("billing.{lane}.operations"), Bson::Int32(1))).collect::<Document>())
        .max_time(QUERY_TIMEOUT)
        .await
        .map_err(query_error)?
        .try_collect()
        .await
        .map_err(query_error)?;
    let mut keys = Document::new();
    for service in &services {
        for lane in LANES {
            let Ok(prices) = service
                .get_document("billing")
                .and_then(|billing| billing.get_document(lane))
                .and_then(|lane| lane.get_array("operations"))
            else {
                continue;
            };
            for price in prices.iter().filter_map(Bson::as_document) {
                if let (Ok(code), Ok(key)) = (
                    price.get_str("lago_metric_code"),
                    price.get_str("operation"),
                ) {
                    keys.insert(code, key);
                }
            }
        }
    }
    Ok(keys)
}

async fn cached_rates(db: &mongodb::Database) -> AppResult<Document> {
    let rows: Vec<Document> = db
        .collection::<Document>("billing_rate_cache")
        .find(doc! {})
        .projection(doc! { "credits_per_unit_micros": 1, "credits_per_unit_pico": 1 })
        .max_time(QUERY_TIMEOUT)
        .await
        .map_err(query_error)?
        .try_collect()
        .await
        .map_err(query_error)?;
    Ok(rows
        .into_iter()
        .filter_map(|row| Some((row.get_str("_id").ok()?.to_owned(), Bson::Document(row))))
        .collect())
}

const MAX_READ_ATTEMPTS: usize = 8;

#[derive(Clone)]
pub(crate) struct RollupReadContext {
    pub(crate) use_snapshot: bool,
    pub(crate) folded_before: Option<DateTime<Utc>>,
    pub(crate) daily_ready: bool,
    pub(crate) rollup_normalized: bool,
    pub(crate) fallback: bool,
}

/// Run a tiered usage read through the same bounded state/snapshot handover
/// driver used by every usage reader. A busy fold may cause a retry, but the
/// final conservative read always returns an answer instead of an internal
/// error. The callback owns only the aggregation; authorization stays outside.
pub(crate) async fn with_rollup_read<T, F, Fut>(
    db: &mongodb::Database,
    window_to: DateTime<Utc>,
    reader: F,
) -> AppResult<(
    T,
    Option<crate::models::usage_rollup_state::UsageRollupState>,
    bool,
)>
where
    F: FnMut(RollupReadContext) -> Fut,
    Fut: Future<Output = AppResult<T>>,
{
    let snapshot = crate::services::billing::usage_rollup::supports_transactions(db).await?;
    with_rollup_read_mode(db, window_to, snapshot, reader).await
}

async fn with_rollup_read_mode<T, F, Fut>(
    db: &mongodb::Database,
    window_to: DateTime<Utc>,
    snapshot: bool,
    mut reader: F,
) -> AppResult<(
    T,
    Option<crate::models::usage_rollup_state::UsageRollupState>,
    bool,
)>
where
    F: FnMut(RollupReadContext) -> Fut,
    Fut: Future<Output = AppResult<T>>,
{
    use crate::services::billing::usage_rollup;
    let mut last_completed = None;
    let mut daily_ready = false;
    for attempt in 0..MAX_READ_ATTEMPTS {
        let before = usage_rollup::state(db).await?;
        let active = before.as_ref().is_some_and(|s| s.batch.is_some());
        if !snapshot && active && attempt + 1 < MAX_READ_ATTEMPTS {
            tokio::time::sleep(Duration::from_millis(10)).await;
            continue;
        }
        // Idle reads validate the journal; active replica-set folds use a
        // snapshot. Neither contention nor a short snapshot history may keep
        // a dashboard request retrying until the complete-request timeout.
        let use_snapshot = snapshot && active;
        let folded_before = before.as_ref().and_then(|s| s.folded_before);
        daily_ready = before.as_ref().is_some_and(|state| state.daily_ready);
        let rollup_normalized = crate::services::billing::exact_migration::rollup_ready(db).await?;
        let context = RollupReadContext {
            use_snapshot,
            folded_before,
            daily_ready,
            rollup_normalized,
            fallback: false,
        };
        let result = reader(context).await;
        let result = match result {
            Err(AppError::DatabaseError(error))
                if use_snapshot
                    && matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(command) if matches!(command.code, 239 | 246)) =>
            {
                continue;
            }
            result => result?,
        };
        let after = usage_rollup::state(db).await?;
        // A later claim can advance the upper bound past the requested end. In
        // that case rebuild with the conservative edge path.
        let range_safe = folded_before.is_none_or(|bound| bound > window_to)
            || after
                .as_ref()
                .and_then(|s| s.folded_before)
                .is_some_and(|bound| bound <= window_to);
        if !range_safe {
            continue;
        }
        let validated = usage_rollup::handover_valid(&before, &after, active, use_snapshot);
        if validated {
            return Ok((result, after, true));
        }
        last_completed = Some((result, after));
    }
    if let Some((result, state)) = last_completed {
        return Ok((result, state, false));
    }
    // Persistent snapshot expiry (or a continually advancing fold) gets one
    // ordinary read with conservative edges. It still returns an answer.
    let context = RollupReadContext {
        use_snapshot: false,
        folded_before: None,
        daily_ready,
        rollup_normalized: crate::services::billing::exact_migration::rollup_ready(db).await?,
        fallback: true,
    };
    let result = reader(context).await?;
    Ok((result, usage_rollup::state(db).await?, false))
}

async fn fast_aggregate(
    db: &mongodb::Database,
    params: &UsageParams,
) -> AppResult<(Document, UsageFreshness)> {
    let snapshot = crate::services::billing::usage_rollup::supports_transactions(db).await?;
    fast_aggregate_with_mode(db, params, snapshot).await
}

async fn fast_aggregate_with_mode(
    db: &mongodb::Database,
    params: &UsageParams,
    snapshot: bool,
) -> AppResult<(Document, UsageFreshness)> {
    let rates = cached_rates(db).await?;
    let operations = if params.analytics.is_none() && !params.nyxbot {
        operation_keys(db).await?
    } else {
        Document::new()
    };
    let (result, state, validated) =
        with_rollup_read_mode(db, params.window.to, snapshot, |context| {
            let folded_before = context.folded_before;
            // Only admin's conservative partial-hour edges require the hourly tier.
            let daily_ready = context.daily_ready && !context.fallback;
            let rollup_normalized = context.rollup_normalized;
            let use_snapshot = context.use_snapshot;
            let rates = rates.clone();
            let operations = operations.clone();
            async move {
                let pipeline = fast_pipeline(
                    params,
                    rates,
                    operations,
                    folded_before,
                    daily_ready,
                    rollup_normalized,
                );
                run_usage_pipeline(db, pipeline, use_snapshot).await
            }
        })
        .await?;
    with_freshness(result, state.as_ref(), validated)
}

pub(super) async fn fast_aggregate_analytics_batch(
    db: &mongodb::Database,
    params: &UsageParams,
    groups: &[(&'static str, Vec<analytics::AnalyticsOptions>)],
) -> AppResult<(Vec<(Document, UsageFreshness)>, UsageFreshness)> {
    let snapshot = crate::services::billing::usage_rollup::supports_transactions(db).await?;
    let rates = cached_rates(db).await?;
    let (results, state, validated) =
        with_rollup_read_mode(db, params.window.to, snapshot, |context| {
            let folded_before = context.folded_before;
            let daily_ready = context.daily_ready && !context.fallback;
            let rollup_normalized = context.rollup_normalized;
            let use_snapshot = context.use_snapshot;
            let rates = rates.clone();
            async move {
                let futures = groups.iter().map(|(granularity, panels)| {
                    let pipeline = fast_analytics_batch_pipeline(
                        params,
                        granularity,
                        panels,
                        rates.clone(),
                        folded_before,
                        daily_ready,
                        rollup_normalized,
                    );
                    run_usage_pipeline(db, pipeline, use_snapshot)
                });
                futures::future::try_join_all(futures).await
            }
        })
        .await?;
    let rolled_up_through = state
        .as_ref()
        .map(|s| s.rolled_up_through)
        .unwrap_or(DateTime::UNIX_EPOCH);
    let mut per_group = Vec::with_capacity(results.len());
    let mut max_tail_rows = 0_i64;
    for result in results {
        let (doc, freshness) = with_freshness(result, state.as_ref(), validated)?;
        max_tail_rows = max_tail_rows.max(freshness.tail_rows);
        per_group.push((doc, freshness));
    }
    Ok((
        per_group,
        UsageFreshness {
            rolled_up_through,
            tail_rows: max_tail_rows,
            validated,
        },
    ))
}

async fn run_usage_pipeline(
    db: &mongodb::Database,
    pipeline: Vec<Document>,
    snapshot: bool,
) -> AppResult<Document> {
    let collection = db.collection::<Document>(COLLECTION_NAME);
    let mut action = collection
        .aggregate(pipeline)
        .hint(mongodb::options::Hint::Name(
            crate::services::billing::usage_rollup::PENDING_INDEX.to_owned(),
        ))
        .max_time(QUERY_TIMEOUT)
        .allow_disk_use(true);
    if snapshot {
        action = action.read_concern(mongodb::options::ReadConcern::snapshot());
    }
    let results = action
        .await
        .map_err(query_error)?
        .try_collect::<Vec<Document>>()
        .await
        .map_err(query_error)?;
    results
        .into_iter()
        .next()
        .ok_or_else(|| AppError::Internal("Missing usage summary".into()))
}

fn with_freshness(
    result: Document,
    state: Option<&crate::models::usage_rollup_state::UsageRollupState>,
    validated: bool,
) -> AppResult<(Document, UsageFreshness)> {
    let tail_rows = documents(&result, "freshness")?
        .first()
        .and_then(|row| row.get_i64("tail_rows").ok())
        .unwrap_or(0);
    Ok((
        result,
        UsageFreshness {
            rolled_up_through: state
                .map(|s| s.rolled_up_through)
                .unwrap_or(DateTime::UNIX_EPOCH),
            tail_rows,
            validated,
        },
    ))
}

#[cfg(test)]
mod tests;

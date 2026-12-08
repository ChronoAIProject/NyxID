//! Bounded chart projections over the same rollup/tail snapshot as usage tables.
use super::*;
use crate::models::credits::Credits;
use chrono::{Datelike, Months};

/// Maximum number of panels accepted in one `/admin/usage/analytics/batch` request.
/// Chosen so the worst-case `$facet` document (`top=20`, 31-day hourly series with
/// 745 buckets across 21 series per panel plus shared trend) stays well under
/// MongoDB's 16 MiB BSON document limit.
pub const MAX_BATCH_PANELS: usize = 12;

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AnalyticsQuery {
    pub period: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    /// Comma-separated service ids/slugs, acting user ids, and billing owner ids.
    pub services: Option<String>,
    pub actors: Option<String>,
    pub owners: Option<String>,
    pub measure: Option<String>,
    pub metric: Option<String>,
    pub breakdown: Option<String>,
    pub top: Option<u32>,
    /// auto (default), hour, day, week (Monday UTC), or calendar month.
    pub interval: Option<String>,
}

#[derive(Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub struct AnalyticsBatchQuery {
    pub period: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    /// Comma-separated service ids/slugs, acting user ids, and billing owner ids.
    pub services: Option<String>,
    pub actors: Option<String>,
    pub owners: Option<String>,
    /// Comma-separated panel specs: `measure:metric:breakdown:top[:interval]` (1 to 12 panels).
    pub panels: Option<String>,
}

#[derive(Default)]
pub struct UsageSelection {
    pub services: Vec<String>,
    pub actors: Vec<String>,
    pub owners: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AnalyticsOptions {
    pub measure: String,
    pub metric: String,
    pub breakdown: String,
    pub top: u32,
    pub granularity: &'static str,
}

pub struct AnalyticsBatchParams {
    pub base: UsageParams,
    pub panels: Vec<AnalyticsOptions>,
}

pub fn filter_values(value: Option<String>, ids: bool) -> AppResult<Vec<String>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let mut values = value
        .split(',')
        .map(str::trim)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if values.len() > 20 || values.iter().any(|v| v.is_empty() || v.len() > 256) {
        return Err(AppError::ValidationError(
            "Choose at most 20 nonempty filter values".into(),
        ));
    }
    if ids {
        for value in &mut values {
            *value = uuid::Uuid::parse_str(value)
                .map_err(|_| AppError::ValidationError("Identity filters must be UUIDs".into()))?
                .to_string();
        }
    }
    values.sort();
    values.dedup();
    Ok(values)
}

fn validate_panel_options(
    measure: &str,
    metric: &str,
    breakdown: &str,
    top: u32,
    interval: Option<&str>,
    window: &UsageWindow,
) -> AppResult<AnalyticsOptions> {
    if ![
        "cost",
        "requests",
        "events",
        "exact_cost_events",
        "legacy_cost_events",
        "unknown_cost_events",
        "total_tokens",
        "prompt_tokens",
        "completion_tokens",
        "cached_tokens",
        "cache_creation_tokens",
        "audio_input_tokens",
        "audio_output_tokens",
        "image_input_tokens",
        "image_output_tokens",
        "quantity",
        "wallet_cost",
        "grant_cost",
        "allowance_cost",
    ]
    .contains(&measure)
    {
        return Err(AppError::ValidationError(
            "Unknown analytics measure".into(),
        ));
    }
    if !BillingMetric::ALL
        .iter()
        .any(|value| value.as_str() == metric)
    {
        return Err(AppError::ValidationError("Unknown ranking metric".into()));
    }
    if !["service", "model", "user", "owner", "credential_class"].contains(&breakdown) {
        return Err(AppError::ValidationError(
            "Unknown analytics breakdown".into(),
        ));
    }
    if ![0, 5, 10, 20].contains(&top) {
        return Err(AppError::ValidationError(
            "top must be 0 (aggregate), 5, 10, or 20".into(),
        ));
    }
    let granularity = match interval.unwrap_or("auto") {
        "auto" => {
            if window.to - window.from <= chrono::Duration::hours(48) {
                "hour"
            } else {
                "day"
            }
        }
        "hour" => "hour",
        "day" => "day",
        "week" => "week",
        "month" => "month",
        _ => {
            return Err(AppError::ValidationError(
                "Choose auto, hour, day, week, or month".into(),
            ));
        }
    };
    Ok(AnalyticsOptions {
        measure: measure.to_owned(),
        metric: metric.to_owned(),
        breakdown: breakdown.to_owned(),
        top,
        granularity,
    })
}

impl AnalyticsQuery {
    pub fn validate(self, now: DateTime<Utc>) -> AppResult<UsageParams> {
        let mut params = AdminUsageQuery {
            period: self.period,
            from: self.from,
            to: self.to,
            metric: self.metric.clone(),
            services: self.services,
            actors: self.actors,
            owners: self.owners,
            ..Default::default()
        }
        .validate(now)?;
        let measure = self.measure.unwrap_or_else(|| "cost".into());
        let breakdown = self.breakdown.unwrap_or_else(|| "service".into());
        let top = self.top.unwrap_or(5);
        params.analytics = Some(validate_panel_options(
            &measure,
            &params.metric,
            &breakdown,
            top,
            self.interval.as_deref(),
            &params.window,
        )?);
        Ok(params)
    }
}

impl AnalyticsBatchQuery {
    pub fn validate(self, now: DateTime<Utc>) -> AppResult<AnalyticsBatchParams> {
        let base = AdminUsageQuery {
            period: self.period,
            from: self.from,
            to: self.to,
            services: self.services,
            actors: self.actors,
            owners: self.owners,
            ..Default::default()
        }
        .validate(now)?;
        let raw = self.panels.ok_or_else(|| {
            AppError::ValidationError(format!("Provide 1 to {MAX_BATCH_PANELS} panels"))
        })?;
        if raw.trim().is_empty() {
            return Err(AppError::ValidationError(format!(
                "Provide 1 to {MAX_BATCH_PANELS} panels"
            )));
        }
        let entries: Vec<&str> = raw.split(',').collect();
        if entries.is_empty() || entries.len() > MAX_BATCH_PANELS {
            return Err(AppError::ValidationError(format!(
                "Provide 1 to {MAX_BATCH_PANELS} panels"
            )));
        }
        let mut panels = Vec::with_capacity(entries.len());
        for entry in entries {
            let parts: Vec<&str> = entry.split(':').collect();
            if parts.len() != 4 && parts.len() != 5 {
                return Err(AppError::ValidationError(
                    "Invalid panel specification".into(),
                ));
            }
            let top = match parts[3] {
                "0" => 0,
                "5" => 5,
                "10" => 10,
                "20" => 20,
                _ => {
                    return Err(AppError::ValidationError(
                        "top must be 0 (aggregate), 5, 10, or 20".into(),
                    ));
                }
            };
            panels.push(validate_panel_options(
                parts[0],
                parts[1],
                parts[2],
                top,
                parts.get(4).copied(),
                &base.window,
            )?);
        }
        Ok(AnalyticsBatchParams { base, panels })
    }
}

impl UsageSelection {
    pub(super) fn filter(&self, filter: &mut Document, actor: &str, owner: &str) {
        if !self.actors.is_empty() {
            filter.insert(actor, doc! { "$in": &self.actors });
        }
        if !self.owners.is_empty() {
            filter.insert(owner, doc! { "$in": &self.owners });
        }
    }
}

pub(super) fn bucket_expr(granularity: &'static str, date: impl Into<Bson>) -> Bson {
    let mut truncate = doc! { "date": date.into(), "unit": granularity, "timezone": "UTC" };
    if granularity == "week" {
        truncate.insert("startOfWeek", "monday");
    }
    doc! { "$dateTrunc": truncate }.into()
}

fn shared_facets(
    reduced: &impl Fn(&[&str]) -> Vec<Document>,
    reduced_trend: &impl Fn(&[&str]) -> Vec<Document>,
) -> Document {
    let mut trend = reduced_trend(&["bucket"]);
    trend.push(doc! { "$sort": { "_id.bucket": 1 } });
    doc! {
        "totals": reduced(&[]),
        "trend": trend,
        "freshness": [{ "$group": { "_id": null, "tail_rows": { "$sum": "$tail_rows" } } }],
    }
}

pub(super) fn batch_facets(
    panels: &[AnalyticsOptions],
    selected: &[Document],
    reduced: &impl Fn(&[&str]) -> Vec<Document>,
    reduced_trend: &impl Fn(&[&str]) -> Vec<Document>,
) -> Document {
    let mut facets = shared_facets(reduced, reduced_trend);
    for (index, options) in panels.iter().enumerate() {
        options.append_panel_facet(&mut facets, &format!("p{index}"), selected);
    }
    facets
}

impl AnalyticsOptions {
    fn cost_field(&self) -> &'static str {
        match self.measure.as_str() {
            "cost" => "gross_cost",
            "wallet_cost" => "wallet_cost",
            "grant_cost" => "grant_cost",
            "allowance_cost" => "allowance_cost",
            _ => "",
        }
    }
    fn is_cost(&self) -> bool {
        self.measure == "cost" || self.measure.ends_with("_cost")
    }
    fn measure_expr(&self) -> Bson {
        if self.is_cost() {
            doc! { "$ifNull": [format!("${}", self.cost_field()), 0_i32] }.into()
        } else if self.measure == "total_tokens" {
            doc! { "$add": [
                { "$ifNull": ["$prompt_tokens", 0_i64] },
                { "$ifNull": ["$completion_tokens", 0_i64] },
            ] }
            .into()
        } else if self.measure == "quantity" {
            doc! { "$cond": [
                { "$eq": ["$_id.metric", &self.metric] },
                { "$ifNull": ["$quantity", 0_i64] },
                0_i64,
            ] }
            .into()
        } else {
            doc! { "$ifNull": [format!("${}", self.measure), 0_i64] }.into()
        }
    }
    /// Emit one compact single-pass facet branch per ranked panel (`top > 0`),
    /// avoiding repeated full `rollup()` passes inside MongoDB's single-threaded
    /// `$facet`. Aggregate panels (`top == 0`) reuse `totals` and `trend` directly.
    fn append_panel_facet(&self, facets: &mut Document, key: &str, selected: &[Document]) {
        if self.top == 0 {
            return;
        }
        let dimensions: &[&str] = match self.breakdown.as_str() {
            "model" => &["model"],
            "user" => &["actor"],
            "owner" => &["owner"],
            "credential_class" => &["class"],
            _ => &["service_id", "service_slug"],
        };
        let mut g1_id: Document = dimensions
            .iter()
            .map(|field| ((*field).to_owned(), Bson::String(format!("$_id.{field}"))))
            .collect();
        g1_id.insert("bucket", "$_id.bucket");
        let entity_id: Document = dimensions
            .iter()
            .map(|field| ((*field).to_owned(), Bson::String(format!("$_id.{field}"))))
            .collect();

        let mut g1 = doc! {
            "_id": g1_id,
            "v": { "$sum": self.measure_expr() },
            "r": { "$sum": "$requests" },
            "u": { "$sum": "$unknown_cost_events" },
        };
        if self.is_cost() {
            let field_ref = format!("${}", self.cost_field());
            let non_null =
                doc! { "$ne": [doc! { "$ifNull": [field_ref, Bson::Null] }, Bson::Null] };
            g1.insert(
                "k",
                doc! { "$sum": doc! { "$cond": [non_null, 1_i64, 0_i64] } },
            );
        }
        // Short internal point keys (b/v/r/u) keep multi-panel `$facet` BSON
        // responses well below MongoDB's 16 MiB document cap; API responses
        // keep their full field names.
        let point_v: Bson = if self.is_cost() {
            doc! { "$cond": [doc! { "$gt": ["$k", 0_i64] }, "$v", Bson::Null] }.into()
        } else {
            doc! { "$toLong": doc! { "$min": [i64::MAX, "$v"] } }.into()
        };
        let point_doc = doc! { "b": "$_id.bucket", "v": point_v, "r": "$r", "u": "$u" };
        let mut g2 = doc! {
            "_id": entity_id,
            "v": { "$sum": "$v" },
            "u": { "$sum": "$u" },
            "p": { "$push": point_doc },
        };
        if self.is_cost() {
            g2.insert("k", doc! { "$sum": "$k" });
        }
        let entity_v: Bson = if self.is_cost() {
            doc! { "$cond": [doc! { "$gt": ["$k", 0_i64] }, "$v", Bson::Null] }.into()
        } else {
            doc! { "$toLong": doc! { "$min": [i64::MAX, "$v"] } }.into()
        };
        let limit = i64::from(self.top);
        let is_top = doc! { "$ne": [doc! { "$type": "$_id.t" }, "missing"] };
        let final_ov: Bson = if self.is_cost() {
            "$ov".into()
        } else {
            doc! { "$toLong": doc! { "$min": [i64::MAX, "$ov"] } }.into()
        };
        let rank_window = doc! { "documents": ["unbounded", "current"] };
        let rank_output = doc! { "rank": doc! { "$sum": 1_i32, "window": rank_window } };
        let window_stage = doc! {
            "$setWindowFields": {
                "sortBy": { "value": -1, "_id": 1 },
                "output": rank_output,
            }
        };
        let top_row = doc! {
            "k": { "t": "$rank" },
            "e": "$_id",
            "v": "$value",
            "u": "$u",
            "p": "$p",
        };
        let other_row = doc! {
            "k": { "o": "$$pt.b" },
            "ov": "$$pt.v",
            "or": "$$pt.r",
            "ou": "$$pt.u",
        };
        let other_map = doc! { "$map": { "input": "$p", "as": "pt", "in": other_row } };
        let rows_expr = doc! {
            "$cond": [
                doc! { "$lte": ["$rank", limit] },
                vec![Bson::Document(top_row)],
                other_map,
            ]
        };
        let split_stage = doc! { "$project": { "_id": 0, "rows": rows_expr } };
        let ov_non_null =
            doc! { "$ne": [doc! { "$ifNull": ["$rows.ov", Bson::Null] }, Bson::Null] };
        let merge_stage = doc! {
            "$group": {
                "_id": "$rows.k",
                "e": { "$first": "$rows.e" },
                "v": { "$first": "$rows.v" },
                "u": { "$first": "$rows.u" },
                "p": { "$first": "$rows.p" },
                "ov": { "$sum": doc! { "$toDecimal": "$rows.ov" } },
                "ok": { "$sum": doc! { "$cond": [ov_non_null, 1_i64, 0_i64] } },
                "or": { "$sum": "$rows.or" },
                "ou": { "$sum": "$rows.ou" },
            }
        };
        let other_v_final =
            doc! { "$cond": [doc! { "$gt": ["$ok", 0_i64] }, final_ov, Bson::Null] };
        let project_stage = doc! {
            "$project": {
                "e": doc! { "$cond": [is_top.clone(), "$e", "$$REMOVE"] },
                "p": doc! { "$cond": [is_top.clone(), "$p", "$$REMOVE"] },
                "v": doc! { "$cond": [is_top.clone(), "$v", other_v_final] },
                "u": doc! { "$cond": [is_top.clone(), "$u", "$ou"] },
                "r": doc! { "$cond": [is_top.clone(), "$$REMOVE", "$or"] },
                "k": doc! { "$cond": [is_top, "$$REMOVE", "$ok"] },
            }
        };
        let mut stages = selected.to_vec();
        stages.extend([
            doc! { "$group": g1 },
            doc! { "$group": g2 },
            doc! { "$set": { "value": entity_v } },
            window_stage,
            split_stage,
            doc! { "$unwind": "$rows" },
            merge_stage,
            project_stage,
        ]);
        facets.insert(key, stages);
    }
    pub(super) fn facets(
        &self,
        selected: &[Document],
        reduced: &impl Fn(&[&str]) -> Vec<Document>,
        reduced_trend: &impl Fn(&[&str]) -> Vec<Document>,
    ) -> Document {
        let mut facets = shared_facets(reduced, reduced_trend);
        self.append_panel_facet(&mut facets, "panel", selected);
        facets
    }
}

#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AnalyticsPoint {
    pub bucket: DateTime<Utc>,
    pub value: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_value: Option<Credits>,
    pub requests: i64,
    pub unknown_cost_events: i64,
}
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AnalyticsSlice {
    pub id: Option<String>,
    pub label: String,
    pub value: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_value: Option<Credits>,
    pub unknown_cost_events: i64,
    pub is_other: bool,
}
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AnalyticsSeries {
    pub label: String,
    pub is_other: bool,
    pub points: Vec<AnalyticsPoint>,
}
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AnalyticsResponse {
    pub window: UsageWindow,
    pub freshness: UsageFreshness,
    pub granularity: String,
    pub unit: String,
    pub total: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exact_total: Option<Credits>,
    pub totals: UsageStats,
    pub points: Vec<AnalyticsPoint>,
    pub slices: Vec<AnalyticsSlice>,
    pub series: Vec<AnalyticsSeries>,
}
#[derive(Debug, Serialize, ToSchema)]
pub struct AnalyticsBatchResponse {
    pub window: UsageWindow,
    pub freshness: UsageFreshness,
    pub results: Vec<AnalyticsResponse>,
}

fn exact_value(stats: &UsageStats, options: &AnalyticsOptions) -> Option<Credits> {
    if stats.unknown_cost_events > 0 {
        return None;
    }
    match options.measure.as_str() {
        "cost" => stats.gross_cost,
        "wallet_cost" => stats.wallet_cost,
        "grant_cost" => stats.grant_cost,
        "allowance_cost" => stats.allowance_cost,
        _ => None,
    }
}

fn document_value(
    row: &Document,
    value_field: &str,
    unknown_field: &str,
    options: &AnalyticsOptions,
) -> AppResult<(Option<i64>, Option<Credits>)> {
    if options.is_cost() {
        if number(row, unknown_field) > 0 {
            return Ok((None, None));
        }
        let exact = row
            .get(value_field)
            .filter(|v| !matches!(v, Bson::Null))
            .map(|v| Credits::from_bson(v.clone(), 1_000_000))
            .transpose()?;
        Ok((exact.map(Credits::display_micros), exact))
    } else {
        Ok((
            match row.get(value_field) {
                Some(Bson::Int64(n)) => Some(*n),
                Some(Bson::Int32(n)) => Some(i64::from(*n)),
                Some(Bson::Decimal128(n)) => n.to_string().parse().ok(),
                _ => None,
            },
            None,
        ))
    }
}

fn value(stats: &UsageStats, options: &AnalyticsOptions) -> Option<i64> {
    // A partial cost is not a total. Preserve a gap; totals still expose the
    // known subtotal and coverage counts for the UI's explicit estimate note.
    if options.is_cost() && stats.unknown_cost_events > 0 {
        return None;
    }
    match options.measure.as_str() {
        "cost" => stats.gross_cost_micros,
        "wallet_cost" => stats.wallet_cost_micros,
        "grant_cost" => stats.grant_cost_micros,
        "allowance_cost" => stats.allowance_cost_micros,
        "requests" => Some(stats.requests),
        "events" => Some(stats.events),
        "exact_cost_events" => Some(stats.exact_cost_events),
        "legacy_cost_events" => Some(stats.legacy_cost_events),
        "unknown_cost_events" => Some(stats.unknown_cost_events),
        "total_tokens" => Some(stats.total_tokens),
        "prompt_tokens" => Some(stats.prompt_tokens),
        "completion_tokens" => Some(stats.completion_tokens),
        "cached_tokens" => Some(stats.cached_tokens),
        "cache_creation_tokens" => Some(stats.cache_creation_tokens),
        "audio_input_tokens" => Some(stats.audio_input_tokens),
        "audio_output_tokens" => Some(stats.audio_output_tokens),
        "image_input_tokens" => Some(stats.image_input_tokens),
        "image_output_tokens" => Some(stats.image_output_tokens),
        "quantity" => Some(*stats.quantities.get(&options.metric).unwrap_or(&0)),
        _ => None,
    }
}

fn bucket_start(at: DateTime<Utc>, granularity: &str) -> DateTime<Utc> {
    use crate::services::billing::usage_rollup::{day, hour};
    match granularity {
        "hour" => hour(at),
        "week" => day(at) - chrono::Duration::days(i64::from(at.weekday().num_days_from_monday())),
        "month" => day(at).with_day(1).expect("first day exists"),
        _ => day(at),
    }
}

fn next_bucket(at: DateTime<Utc>, granularity: &str) -> Option<DateTime<Utc>> {
    match granularity {
        "hour" => at.checked_add_signed(chrono::Duration::hours(1)),
        "week" => at.checked_add_signed(chrono::Duration::weeks(1)),
        "month" => at.checked_add_months(Months::new(1)),
        _ => at.checked_add_signed(chrono::Duration::days(1)),
    }
}

struct RawNames {
    services: HashMap<String, String>,
    identities: HashMap<String, String>,
}

async fn fetch_raw_names(
    db: &mongodb::Database,
    service_refs: &[String],
    identity_refs: &[String],
) -> AppResult<RawNames> {
    let services_fut = async {
        let mut names = HashMap::new();
        if service_refs.is_empty() {
            return Ok(names);
        }
        let labels: Vec<Document> = db
            .collection(crate::models::downstream_service::COLLECTION_NAME)
            .find(doc! { "$or": [{ "_id": { "$in": service_refs } }, { "slug": { "$in": service_refs } }] })
            .projection(doc! { "name": 1, "slug": 1 })
            .max_time(QUERY_TIMEOUT)
            .await
            .map_err(query_error)?
            .try_collect()
            .await
            .map_err(query_error)?;
        for row in labels {
            if let Ok(label) = row.get_str("name") {
                for key in [row.get_str("_id").ok(), row.get_str("slug").ok()]
                    .into_iter()
                    .flatten()
                {
                    names.insert(key.to_owned(), label.to_owned());
                }
            }
        }
        Ok::<_, AppError>(names)
    };
    let identities_fut = async {
        if identity_refs.is_empty() {
            return Ok(HashMap::new());
        }
        let resolved =
            crate::services::reporting_identity_service::resolve(db, identity_refs, QUERY_TIMEOUT)
                .await
                .map_err(query_error)?;
        Ok::<_, AppError>(
            resolved
                .into_iter()
                .map(|(id, identity)| (id, identity.label().to_owned()))
                .collect(),
        )
    };
    let (services, identities) = tokio::try_join!(services_fut, identities_fut)?;
    Ok(RawNames {
        services,
        identities,
    })
}

fn entity_group_key(key: &Document, breakdown: &str) -> Option<String> {
    match breakdown {
        "model" => key.get_str("model").ok().map(str::to_owned),
        "user" => key.get_str("actor").ok().map(str::to_owned),
        "owner" => key.get_str("owner").ok().map(str::to_owned),
        "credential_class" => key.get_str("class").ok().map(str::to_owned),
        _ => {
            let (id, slug) = service_key(key);
            id.or(slug)
        }
    }
}

struct SharedGroup {
    totals_present: bool,
    totals: UsageStats,
    trend_buckets: HashMap<DateTime<Utc>, UsageStats>,
}

fn decode_shared_group(result: &Document) -> AppResult<SharedGroup> {
    let totals_rows = documents(result, "totals")?;
    let totals_present = !totals_rows.is_empty();
    let totals = totals_rows
        .first()
        .map(stats)
        .transpose()?
        .unwrap_or_default();
    let mut trend_buckets = HashMap::new();
    for row in documents(result, "trend")? {
        let bucket = id(&row)?
            .get_datetime("bucket")
            .map_err(|_| AppError::Internal("Invalid analytics bucket".into()))?
            .to_chrono();
        trend_buckets.insert(bucket, stats(&row)?);
    }
    Ok(SharedGroup {
        totals_present,
        totals,
        trend_buckets,
    })
}

#[derive(Default)]
struct ExtractedPanel {
    top_rows: Vec<Document>,
    keys: Vec<Option<String>>,
    refs: Vec<String>,
    other_rows: Vec<Document>,
}

fn extract_panel(
    result: &Document,
    facet_key: &str,
    options: &AnalyticsOptions,
) -> AppResult<ExtractedPanel> {
    if options.top == 0 {
        return Ok(ExtractedPanel::default());
    }
    let mut ranked_top: Vec<(i64, Document)> = Vec::new();
    let mut other_rows: Vec<Document> = Vec::new();
    for row in documents(result, facet_key)? {
        let key = id(&row)?;
        if key.contains_key("t") {
            ranked_top.push((number(key, "t"), row));
        } else {
            other_rows.push(row);
        }
    }
    ranked_top.sort_by_key(|(rank, _)| *rank);
    let top_rows: Vec<Document> = ranked_top.into_iter().map(|(_, row)| row).collect();
    let keys = top_rows
        .iter()
        .map(|row| {
            let entity = row
                .get_document("e")
                .map_err(|error| AppError::Internal(error.to_string()))?;
            Ok(entity_group_key(entity, &options.breakdown))
        })
        .collect::<AppResult<Vec<_>>>()?;
    let refs: Vec<_> = keys.iter().flatten().cloned().collect();
    Ok(ExtractedPanel {
        top_rows,
        keys,
        refs,
        other_rows,
    })
}

fn build_panel_response(
    window: &UsageWindow,
    freshness: UsageFreshness,
    options: &AnalyticsOptions,
    shared: &SharedGroup,
    panel: ExtractedPanel,
    raw_names: &RawNames,
) -> AppResult<AnalyticsResponse> {
    let totals = &shared.totals;
    let mut points = Vec::new();
    let mut bucket = bucket_start(window.from, options.granularity);
    while bucket < window.to {
        let stats = shared.trend_buckets.get(&bucket);
        points.push(AnalyticsPoint {
            bucket,
            exact_value: if options.is_cost() {
                stats.map_or(Some(Credits::ZERO), |stats| exact_value(stats, options))
            } else {
                None
            },
            value: stats.map_or(Some(0), |stats| value(stats, options)),
            requests: stats.map_or(0, |stats| stats.requests),
            unknown_cost_events: stats.map_or(0, |stats| stats.unknown_cost_events),
        });
        let Some(next) = next_bucket(bucket, options.granularity) else {
            break;
        };
        bucket = next;
    }

    let (slices, series) = if options.top == 0 {
        let slices = if shared.totals_present {
            vec![AnalyticsSlice {
                id: None,
                label: "All usage".into(),
                value: value(totals, options),
                exact_value: exact_value(totals, options),
                unknown_cost_events: totals.unknown_cost_events,
                is_other: false,
            }]
        } else {
            Vec::new()
        };
        let series = if !shared.trend_buckets.is_empty() {
            vec![AnalyticsSeries {
                label: "All usage".into(),
                is_other: false,
                points: points.clone(),
            }]
        } else {
            Vec::new()
        };
        (slices, series)
    } else {
        let mut names = HashMap::new();
        match options.breakdown.as_str() {
            "service" => {
                for key in &panel.refs {
                    if let Some(label) = raw_names.services.get(key) {
                        names.insert(key.clone(), label.clone());
                    }
                }
            }
            "user" | "owner" => {
                for key in &panel.refs {
                    if let Some(label) = raw_names.identities.get(key) {
                        names.insert(key.clone(), label.clone());
                    }
                }
            }
            "credential_class" => {
                for (key, label) in [
                    ("user_owned", "User's own key (BYOK)"),
                    ("nyxid_managed_master", "NyxID platform key"),
                    ("agent_override_user_owned", "Own key · agent override"),
                    ("node_managed", "Own key · node-managed"),
                    ("nyxid_platform_oauth_app", "Shared OAuth app"),
                    ("no_auth", "No authentication"),
                    ("unknown", "Unknown credential class"),
                ] {
                    names.insert(key.to_owned(), label.to_owned());
                }
            }
            "model" => {
                for key in &panel.refs {
                    names.insert(
                        key.clone(),
                        if matches!(key.as_str(), "Other" | "Unattributed") {
                            format!("{key} (model)")
                        } else {
                            key.clone()
                        },
                    );
                }
            }
            _ => {}
        }
        // Disambiguate duplicate or reserved labels within this panel's own slices
        // so batch results match single-panel results identically.
        let mut label_counts = HashMap::<String, usize>::new();
        for key in &panel.refs {
            if let Some(label) = names.get(key) {
                *label_counts.entry(label.clone()).or_default() += 1;
            }
        }
        for key in &panel.refs {
            if let Some(label) = names.get_mut(key)
                && (label_counts.get(label).copied().unwrap_or_default() > 1
                    || matches!(label.as_str(), "Other" | "Unattributed"))
            {
                *label = format!("{label} ({key})");
            }
        }
        let fill_points = |mut values: HashMap<DateTime<Utc>, AnalyticsPoint>| {
            points
                .iter()
                .map(|point| {
                    values.remove(&point.bucket).unwrap_or(AnalyticsPoint {
                        bucket: point.bucket,
                        exact_value: options.is_cost().then_some(Credits::ZERO),
                        value: Some(0),
                        requests: 0,
                        unknown_cost_events: 0,
                    })
                })
                .collect::<Vec<_>>()
        };
        let fill_series = |rows: Vec<Document>| -> AppResult<Vec<AnalyticsPoint>> {
            let mut values = HashMap::new();
            for row in rows {
                let at = row
                    .get_datetime("b")
                    .map_err(|_| AppError::Internal("Invalid series bucket".into()))?
                    .to_chrono();
                let unknown = number(&row, "u");
                let (amount, exact) = document_value(&row, "v", "u", options)?;
                values.insert(
                    at,
                    AnalyticsPoint {
                        bucket: at,
                        exact_value: exact,
                        value: if options.is_cost() && unknown > 0 {
                            None
                        } else {
                            amount
                        },
                        requests: number(&row, "r"),
                        unknown_cost_events: unknown,
                    },
                );
            }
            Ok(fill_points(values))
        };
        let mut slices = Vec::with_capacity(panel.top_rows.len() + 1);
        let mut series = Vec::with_capacity(panel.top_rows.len() + 1);
        for (row, key) in panel.top_rows.into_iter().zip(panel.keys) {
            let unknown = number(&row, "u");
            let (slice_value, exact) = document_value(&row, "v", "u", options)?;
            let label = key
                .as_ref()
                .and_then(|key| names.get(key))
                .cloned()
                .unwrap_or_else(|| key.clone().unwrap_or_else(|| "Unattributed".into()));
            slices.push(AnalyticsSlice {
                id: key,
                label: label.clone(),
                value: if options.is_cost() && unknown > 0 {
                    None
                } else {
                    slice_value
                },
                exact_value: exact,
                unknown_cost_events: unknown,
                is_other: false,
            });
            series.push(AnalyticsSeries {
                label,
                is_other: false,
                points: fill_series(documents(&row, "p")?)?,
            });
        }
        if !panel.other_rows.is_empty() {
            let mut other_values = HashMap::with_capacity(panel.other_rows.len());
            let mut other_unknown = 0_i64;
            let mut other_any_known = false;
            let mut other_exact_sum = Credits::ZERO;
            let mut other_int_sum = 0_i128;
            for row in &panel.other_rows {
                let at = id(row)?
                    .get_datetime("o")
                    .map_err(|_| AppError::Internal("Invalid series bucket".into()))?
                    .to_chrono();
                let unknown = number(row, "u");
                other_unknown += unknown;
                if number(row, "k") > 0 {
                    other_any_known = true;
                }
                let (amount, exact) = document_value(row, "v", "u", options)?;
                other_values.insert(
                    at,
                    AnalyticsPoint {
                        bucket: at,
                        exact_value: exact,
                        value: if options.is_cost() && unknown > 0 {
                            None
                        } else {
                            amount
                        },
                        requests: number(row, "r"),
                        unknown_cost_events: unknown,
                    },
                );
                if options.is_cost() {
                    if other_unknown == 0
                        && let Some(raw) = row.get("v")
                        && !matches!(raw, Bson::Null)
                    {
                        let credit = Credits::from_bson(raw.clone(), 1_000_000)?;
                        other_exact_sum = other_exact_sum.checked_add(credit)?;
                    }
                } else if let Some(val) = amount {
                    other_int_sum += i128::from(val);
                }
            }
            let (other_value, other_exact) = if options.is_cost() {
                if other_unknown > 0 || !other_any_known {
                    (None, None)
                } else {
                    (
                        Some(other_exact_sum.display_micros()),
                        Some(other_exact_sum),
                    )
                }
            } else if other_any_known {
                (Some(other_int_sum.min(i128::from(i64::MAX)) as i64), None)
            } else {
                (None, None)
            };
            slices.push(AnalyticsSlice {
                id: None,
                label: "Other".into(),
                exact_value: other_exact,
                value: other_value,
                unknown_cost_events: other_unknown,
                is_other: true,
            });
            series.push(AnalyticsSeries {
                label: "Other".into(),
                is_other: true,
                points: fill_points(other_values),
            });
        }
        (slices, series)
    };
    Ok(AnalyticsResponse {
        exact_total: if options.is_cost() && totals.events == 0 {
            Some(Credits::ZERO)
        } else {
            exact_value(totals, options)
        },
        total: if totals.events == 0 {
            Some(0)
        } else {
            value(totals, options)
        },
        window: window.clone(),
        freshness,
        granularity: options.granularity.into(),
        unit: if options.is_cost() {
            "microcredits".into()
        } else if options.measure == "quantity" {
            options.metric.clone()
        } else if options.measure.ends_with("_tokens") {
            "tokens".into()
        } else if options.measure == "events" || options.measure.ends_with("_events") {
            "events".into()
        } else {
            "requests".into()
        },
        totals: totals.clone(),
        points,
        slices,
        series,
    })
}

pub async fn get_analytics(
    db: &mongodb::Database,
    params: UsageParams,
) -> AppResult<AnalyticsResponse> {
    tokio::time::timeout(
        QUERY_TIMEOUT + Duration::from_secs(2),
        get_inner(db, params),
    )
    .await
    .map_err(|_| AppError::AdminUsageQueryTimeout)?
}

async fn get_inner(db: &mongodb::Database, params: UsageParams) -> AppResult<AnalyticsResponse> {
    let options = params
        .analytics
        .as_ref()
        .ok_or_else(|| AppError::ValidationError("Analytics options required".into()))?;
    let (result, freshness) = fast_aggregate(db, &params).await?;
    let shared = decode_shared_group(&result)?;
    let panel = extract_panel(&result, "panel", options)?;
    let empty: Vec<String> = Vec::new();
    let raw_names = match options.breakdown.as_str() {
        "service" => fetch_raw_names(db, &panel.refs, &empty).await?,
        "user" | "owner" => fetch_raw_names(db, &empty, &panel.refs).await?,
        _ => RawNames {
            services: HashMap::new(),
            identities: HashMap::new(),
        },
    };
    build_panel_response(
        &params.window,
        freshness,
        options,
        &shared,
        panel,
        &raw_names,
    )
}

pub async fn get_analytics_batch(
    db: &mongodb::Database,
    params: AnalyticsBatchParams,
) -> AppResult<AnalyticsBatchResponse> {
    tokio::time::timeout(
        QUERY_TIMEOUT + Duration::from_secs(2),
        get_batch_inner(db, params),
    )
    .await
    .map_err(|_| AppError::AdminUsageQueryTimeout)?
}

async fn get_batch_inner(
    db: &mongodb::Database,
    params: AnalyticsBatchParams,
) -> AppResult<AnalyticsBatchResponse> {
    let mut groups: Vec<(&'static str, Vec<AnalyticsOptions>)> = Vec::new();
    let mut group_index: HashMap<&'static str, usize> = HashMap::new();
    let mut panel_index: HashMap<AnalyticsOptions, (usize, usize)> = HashMap::new();
    let mut request_map: Vec<(usize, usize)> = Vec::with_capacity(params.panels.len());
    for options in params.panels {
        if let Some(&loc) = panel_index.get(&options) {
            request_map.push(loc);
            continue;
        }
        let g_idx = match group_index.get(options.granularity) {
            Some(&idx) => idx,
            None => {
                let idx = groups.len();
                group_index.insert(options.granularity, idx);
                groups.push((options.granularity, Vec::new()));
                idx
            }
        };
        let p_idx = groups[g_idx].1.len();
        panel_index.insert(options.clone(), (g_idx, p_idx));
        groups[g_idx].1.push(options);
        request_map.push((g_idx, p_idx));
    }

    let (group_results, batch_freshness) =
        fast_aggregate_analytics_batch(db, &params.base, &groups).await?;

    let mut shared_groups = Vec::with_capacity(groups.len());
    let mut extracted_groups = Vec::with_capacity(groups.len());
    let mut service_refs = HashSet::new();
    let mut identity_refs = HashSet::new();
    for ((_, panel_specs), (doc, _)) in groups.iter().zip(&group_results) {
        shared_groups.push(decode_shared_group(doc)?);
        let mut extracted_panels = Vec::with_capacity(panel_specs.len());
        for (p_idx, options) in panel_specs.iter().enumerate() {
            let panel = extract_panel(doc, &format!("p{p_idx}"), options)?;
            match options.breakdown.as_str() {
                "service" => service_refs.extend(panel.refs.iter().cloned()),
                "user" | "owner" => identity_refs.extend(panel.refs.iter().cloned()),
                _ => {}
            }
            extracted_panels.push(panel);
        }
        extracted_groups.push(extracted_panels);
    }

    let service_refs: Vec<String> = service_refs.into_iter().collect();
    let identity_refs: Vec<String> = identity_refs.into_iter().collect();
    let raw_names = fetch_raw_names(db, &service_refs, &identity_refs).await?;

    let mut built_groups = Vec::with_capacity(groups.len());
    for (((_, panel_specs), (_, freshness)), (shared, extracted_panels)) in groups
        .iter()
        .zip(&group_results)
        .zip(shared_groups.iter().zip(extracted_groups))
    {
        let mut built_panels = Vec::with_capacity(panel_specs.len());
        for (options, panel) in panel_specs.iter().zip(extracted_panels) {
            built_panels.push(build_panel_response(
                &params.base.window,
                freshness.clone(),
                options,
                shared,
                panel,
                &raw_names,
            )?);
        }
        built_groups.push(built_panels);
    }

    let results = request_map
        .into_iter()
        .map(|(g_idx, p_idx)| built_groups[g_idx][p_idx].clone())
        .collect();
    Ok(AnalyticsBatchResponse {
        window: params.base.window,
        freshness: batch_freshness,
        results,
    })
}

fn number(row: &Document, field: &str) -> i64 {
    match row.get(field) {
        Some(Bson::Int64(n)) => *n,
        Some(Bson::Int32(n)) => i64::from(*n),
        _ => 0,
    }
}

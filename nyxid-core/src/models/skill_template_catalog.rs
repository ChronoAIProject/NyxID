//! Platform Learn bindings and reviewed public source projections.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const COLLECTION_NAME: &str = "assistant_skill_template_catalog";

#[derive(Clone, Serialize, Deserialize)]
pub struct SkillTemplateEntry {
    #[serde(rename = "_id")]
    pub id: String,
    pub slug: String,
    pub revision: i64,
    #[serde(default)]
    pub binding_revision: i64,
    pub status: PublicationStatus,
    pub source: Option<SourceBinding>,
    pub projection: Option<SourceProjection>,
    pub curated: CuratedPresentation,
    pub review: Option<EditorialReview>,
    #[serde(default)]
    pub reconcile: ReconcileState,
    #[serde(default)]
    pub unbound_reason: Option<UnboundReason>,
    #[serde(default)]
    pub staged: Option<StagedRevision>,
    pub created_by: String,
    pub updated_by: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationStatus {
    Draft,
    Published,
    Retired,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnboundReason {
    PlannedSetUnpublished,
    UnsuitableLegacySource,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SourceBinding {
    Skill {
        skill_id: String,
        name: String,
        version: String,
        sha256: String,
    },
    Skillset {
        skillset_id: String,
        name: String,
        version: String,
        digest: String,
        instructions_sha256: String,
        direct_member_ids: Vec<String>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct StagedRevision {
    pub source: Option<SourceBinding>,
    pub projection: Option<SourceProjection>,
    pub curated: CuratedPresentation,
    pub review: Option<EditorialReview>,
    pub reconcile: ReconcileState,
    pub unbound_reason: Option<UnboundReason>,
    pub updated_by: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceProjection {
    pub projection_schema_version: u32,
    pub source_origin: String,
    pub source_digest: String,
    pub name: String,
    pub description: String,
    pub publisher: CatalogPublisher,
    pub outline_available: bool,
    pub overview: Option<String>,
    pub approach_steps: Vec<ProjectedStep>,
    pub needs: Option<String>,
    pub produces: Option<String>,
    pub members: Vec<ProjectedMember>,
    pub transitive_count: usize,
    pub is_deprecated: bool,
    pub compatibility_issues: Vec<CompatibilityIssue>,
    pub advisory_tools: Vec<ToolAdvisory>,
    pub latest_version: Option<String>,
    pub meta_hash: String,
    pub field_hashes: BTreeMap<String, String>,
    pub reader_lane: ReaderLane,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub verified_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub fetched_at: DateTime<Utc>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedMember {
    pub skill_id: String,
    pub name: String,
    pub version: String,
    pub sha256: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectedStep {
    pub title: String,
    pub text: String,
    pub uses: Option<String>,
    pub asks_you: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPublisher {
    pub kind: PublisherKind,
    pub label: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublisherKind {
    Platform,
    Organization,
    ServiceAccount,
    Person,
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReaderLane {
    Write,
    ReconcileNow,
    Scheduled,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityIssue {
    pub code: CompatibilityCode,
    pub skill_id: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompatibilityCode {
    UnsupportedRuntime,
    UnavailableTool,
    MetadataUnreadable,
    SourceDeprecated,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolAdvisory {
    pub tool: String,
    pub skill_id: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CuratedPresentation {
    pub category: Category,
    pub featured: bool,
    pub rank: i32,
    pub locales: BTreeMap<String, CardText>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Research,
    Communications,
    Operations,
    Engineering,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardText {
    pub title: String,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub inputs: Option<Vec<CardInput>>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub override_reason: Option<String>,
    #[serde(default)]
    pub text_hash: String,
    #[serde(default)]
    pub review: Option<LocaleReview>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardInput {
    pub label: String,
    pub help: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocaleReview {
    pub reviewed_text_hash: String,
    pub reviewed_source_digest: String,
    pub reviewed_meta_hash: String,
    pub reviewed_by: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub reviewed_at: DateTime<Utc>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct EditorialReview {
    pub reviewed_source_digest: String,
    pub reviewed_meta_hash: String,
    pub reviewed_curated_hash: String,
    #[serde(default)]
    pub person_publisher_attested: bool,
    pub reviewed_by: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub reviewed_at: DateTime<Utc>,
    pub suitability_note: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct ReconcileState {
    pub mechanical: MechanicalState,
    pub editorial: EditorialState,
    pub drift_signals: Vec<DriftSignal>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub last_attempt_at: Option<DateTime<Utc>>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub last_success_at: Option<DateTime<Utc>>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub reconcile_due_at: Option<DateTime<Utc>>,
    pub attempts: i64,
    pub last_error_code: Option<String>,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MechanicalState {
    #[default]
    Never,
    Verified,
    Failed {
        reason: String,
    },
    Unavailable {
        reason: String,
    },
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum EditorialState {
    #[default]
    Unreviewed,
    Current,
    NeedsReview {
        parts: Vec<String>,
    },
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DriftSignal {
    SourceDigestChanged,
    NameChanged,
    DescriptionChanged,
    OutlineChanged,
    NeedsProducesChanged,
    MembersChanged,
    PublisherChanged,
    SourceDeprecated,
    IncompatibleRuntime,
    UnavailableTool,
    LocaleNeedsReview { locale: String },
    UpdateAvailable { version: String },
}

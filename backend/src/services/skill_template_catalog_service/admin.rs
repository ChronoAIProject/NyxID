//! Human curation with CAS writes and an atomic featured/publish boundary.
use super::{
    MAX_ENTRIES, projection,
    reader::{self, PublicCatalogOrnnReader},
    reconcile,
};
use crate::{
    errors::{AppError, AppResult},
    models::skill_template_catalog::*,
    services::audit_service::{self, AuditActor},
};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, doc},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn invalid(message: &str) -> AppError {
    AppError::ValidationError(message.into())
}
fn conflict() -> AppError {
    AppError::Conflict("Template catalog changed; reload the current revision".into())
}
pub fn valid_slug(slug: &str) -> bool {
    (2..=64).contains(&slug.len())
        && slug
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BindingInput {
    pub kind: String,
    pub id: String,
    pub version: String,
}

#[derive(Default)]
pub enum SourceEdit {
    #[default]
    Unchanged,
    Clear,
    Binding(BindingInput),
}
impl<'de> Deserialize<'de> for SourceEdit {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Option::<BindingInput>::deserialize(deserializer)
            .map(|binding| binding.map_or(Self::Clear, Self::Binding))
    }
}
impl SourceEdit {
    fn is_some(&self) -> bool {
        !matches!(self, Self::Unchanged)
    }
    fn as_ref(&self) -> Option<&BindingInput> {
        if let Self::Binding(binding) = self {
            Some(binding)
        } else {
            None
        }
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CuratedInput {
    pub category: Category,
    pub featured: bool,
    pub rank: i32,
    pub locales: BTreeMap<String, TextInput>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextInput {
    pub title: String,
    pub summary: Option<String>,
    pub inputs: Option<Vec<Input>>,
    pub output: Option<String>,
    pub override_reason: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub label: String,
    pub help: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewInput {
    pub parts: Vec<String>,
    pub suitability_note: String,
    pub person_publisher_attested: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub expected_revision: i64,
    #[serde(default)]
    pub source: SourceEdit,
    pub unbound_reason: Option<UnboundReason>,
    pub curated: Option<CuratedInput>,
    pub review: Option<ReviewInput>,
    pub status: Option<PublicationStatus>,
    pub expect_instructions_sha256: Option<String>,
    pub expect_direct_members: Option<Vec<String>>,
    pub expect_member_versions: Option<BTreeMap<String, String>>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publish {
    pub expected_revision: i64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reconcile {
    pub slug: Option<String>,
}

fn bounded(value: &str, max: usize) -> AppResult<()> {
    if value.chars().count() > max {
        Err(invalid("Catalog text exceeds its field limit"))
    } else {
        Ok(())
    }
}
fn curated(
    input: CuratedInput,
    previous: Option<&CuratedPresentation>,
) -> AppResult<CuratedPresentation> {
    if !input.locales.contains_key("en")
        || input
            .locales
            .keys()
            .any(|key| !matches!(key.as_str(), "en" | "zh-CN" | "zh-TW"))
    {
        return Err(invalid("Provide English and supported catalog locales"));
    }
    let locales = input
        .locales
        .into_iter()
        .map(|(locale, text)| {
            if text.title.trim().is_empty() {
                return Err(invalid("A catalog title is required"));
            }
            bounded(&text.title, 80)?;
            if let Some(value) = &text.summary {
                bounded(value, 400)?;
            }
            if let Some(value) = &text.output {
                bounded(value, 200)?;
            }
            if let Some(value) = &text.override_reason {
                bounded(value, 200)?;
                if value.trim().is_empty() {
                    return Err(invalid("An override reason must explain the exception"));
                }
            }
            if let Some(inputs) = &text.inputs {
                if inputs.len() > 6 {
                    return Err(invalid("At most six catalog inputs are allowed"));
                }
                for input in inputs {
                    bounded(&input.label, 60)?;
                    bounded(&input.help, 200)?;
                }
            }
            let mut result = CardText {
                title: text.title,
                summary: text.summary,
                inputs: text.inputs.map(|inputs| {
                    inputs
                        .into_iter()
                        .map(|input| CardInput {
                            label: input.label,
                            help: input.help,
                        })
                        .collect()
                }),
                output: text.output,
                override_reason: text.override_reason,
                text_hash: String::new(),
                review: previous
                    .and_then(|previous| previous.locales.get(&locale))
                    .and_then(|text| text.review.clone()),
            };
            result.text_hash = reconcile::text_hash(&result);
            Ok((locale, result))
        })
        .collect::<AppResult<_>>()?;
    Ok(CuratedPresentation {
        category: input.category,
        featured: input.featured,
        rank: input.rank,
        locales,
    })
}
fn validate_overrides(
    source: Option<&SourceBinding>,
    projection: Option<&SourceProjection>,
    curated: &CuratedPresentation,
) -> AppResult<()> {
    let english = curated
        .locales
        .get("en")
        .ok_or_else(|| invalid("English catalog text is required"))?;
    if matches!(source, Some(SourceBinding::Skillset { .. }))
        && (english.summary.is_some() || english.inputs.is_some() || english.output.is_some())
    {
        return Err(invalid(
            "Skillsets use their author's English description, needs and produces",
        ));
    }
    if let Some(projection) = projection
        && matches!(source, Some(SourceBinding::Skill { .. }))
    {
        let exception = english.summary.is_some() && !projection.description.is_empty()
            || english.inputs.is_some()
                && projection.outline_available
                && projection.needs.is_some()
            || english.output.is_some()
                && projection.outline_available
                && projection.produces.is_some();
        if exception
            && english
                .override_reason
                .as_deref()
                .is_none_or(|reason| reason.trim().is_empty())
        {
            return Err(invalid(
                "Source text overrides require an explicit override_reason",
            ));
        }
    }
    Ok(())
}
pub(super) async fn resolve(
    reader: &PublicCatalogOrnnReader,
    input: &BindingInput,
) -> AppResult<String> {
    if uuid::Uuid::parse_str(&input.id).is_ok() {
        return Ok(input.id.clone());
    }
    if input.kind != "skill"
        || input.id.len() > 200
        || !input
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        return Err(invalid(
            "Use a skillset GUID or an unambiguous public skill name",
        ));
    }
    let mut ids = std::collections::BTreeSet::new();
    for page in 1..=1000 {
        let data: reader::Search = reader::data(
            reader,
            &format!(
                "/api/v1/skill-search?q={}&scope=public&page={page}",
                input.id
            ),
        )
        .await
        .map_err(read_error)?;
        let count = data.items.len();
        for item in data.items {
            if item.name == input.id && uuid::Uuid::parse_str(&item.guid).is_ok() {
                ids.insert(item.guid);
            }
        }
        if count < 20 {
            break;
        }
        if page == 1000 {
            return Err(invalid("Public skill resolution exceeds its bound"));
        }
    }
    if ids.len() != 1 {
        return Err(invalid(
            "The public skill name is missing or ambiguous; use its GUID",
        ));
    }
    Ok(ids.into_iter().next().expect("one id"))
}
fn read_error(error: reader::ReadFailure) -> AppError {
    match error {
        reader::ReadFailure::Transient(_) => AppError::ServicePoolInfrastructureUnavailable,
        reader::ReadFailure::Unavailable(_) => {
            invalid("The source is unavailable to anonymous public reads")
        }
        reader::ReadFailure::Failed(reason) => {
            invalid(&format!("Source verification failed: {reason}"))
        }
    }
}

async fn inspect_binding(
    db: &Database,
    reader: &PublicCatalogOrnnReader,
    input: &BindingInput,
) -> AppResult<(SourceBinding, SourceProjection)> {
    tokio::time::timeout(std::time::Duration::from_secs(20), async {
        let id = resolve(reader, input).await?;
        projection::inspect(
            db,
            reader,
            reader.origin(),
            &input.kind,
            &id,
            &input.version,
            None,
            ReaderLane::Write,
        )
        .await
        .map_err(read_error)
    })
    .await
    .unwrap_or(Err(AppError::ServicePoolInfrastructureUnavailable))
}

fn review(
    curated: &mut CuratedPresentation,
    current: &mut Option<EditorialReview>,
    projection: &SourceProjection,
    input: ReviewInput,
    actor: &AuditActor,
) -> AppResult<()> {
    bounded(&input.suitability_note, 500)?;
    if input.suitability_note.trim().is_empty() || input.parts.is_empty() || input.parts.len() > 6 {
        return Err(invalid(
            "An explicit suitability note and review parts are required",
        ));
    }
    let now = Utc::now();
    let mut row = current.clone().unwrap_or(EditorialReview {
        reviewed_source_digest: String::new(),
        reviewed_meta_hash: String::new(),
        reviewed_curated_hash: String::new(),
        person_publisher_attested: false,
        reviewed_by: actor.user_id.clone(),
        reviewed_at: now,
        suitability_note: String::new(),
    });
    for part in &input.parts {
        match part.as_str() {
            "source" => row.reviewed_source_digest = projection.source_digest.clone(),
            "meta" => row.reviewed_meta_hash = projection.meta_hash.clone(),
            "curated" => row.reviewed_curated_hash = reconcile::curated_hash(curated),
            part if part.starts_with("locale:") => {
                let locale = &part[7..];
                if !matches!(locale, "zh-CN" | "zh-TW") {
                    return Err(invalid("Unknown review part"));
                }
                let text = curated
                    .locales
                    .get_mut(locale)
                    .ok_or_else(|| invalid("Review locale has no text"))?;
                text.review = Some(LocaleReview {
                    reviewed_text_hash: reconcile::text_hash(text),
                    reviewed_source_digest: projection.source_digest.clone(),
                    reviewed_meta_hash: projection.meta_hash.clone(),
                    reviewed_by: actor.user_id.clone(),
                    reviewed_at: now,
                });
            }
            _ => return Err(invalid("Unknown review part")),
        }
    }
    if let Some(attested) = input.person_publisher_attested {
        row.person_publisher_attested = attested;
    }
    row.reviewed_by = actor.user_id.clone();
    row.reviewed_at = now;
    row.suitability_note = input.suitability_note;
    *current = Some(row);
    Ok(())
}

pub(super) fn guard(
    source: &SourceBinding,
    projection: &SourceProjection,
    request: &Update,
) -> AppResult<()> {
    if let Some(expected) = &request.expect_instructions_sha256
        && !matches!(source,SourceBinding::Skillset {instructions_sha256,..} if instructions_sha256==expected)
    {
        return Err(invalid("Expected master instructions do not match"));
    }
    if let Some(expected) = &request.expect_direct_members {
        let SourceBinding::Skillset {
            direct_member_ids, ..
        } = source
        else {
            return Err(invalid("Direct member guard requires a skillset"));
        };
        let mut expected = expected.clone();
        expected.sort();
        let mut actual = direct_member_ids.clone();
        actual.sort();
        if expected != actual {
            return Err(invalid("Expected direct members do not match"));
        }
    }
    if let Some(expected) = &request.expect_member_versions {
        let actual = projection
            .members
            .iter()
            .map(|member| (member.skill_id.clone(), member.version.clone()))
            .collect::<BTreeMap<_, _>>();
        if expected != &actual {
            return Err(invalid("Expected member versions do not match"));
        }
    }
    Ok(())
}

pub async fn set(
    db: &Database,
    slug: &str,
    actor: &AuditActor,
    mut request: Update,
) -> AppResult<Value> {
    if !valid_slug(slug) || request.expected_revision < 0 {
        return Err(invalid("Invalid catalog slug or revision"));
    }
    if matches!(request.source, SourceEdit::Clear) && request.unbound_reason.is_none() {
        return Err(invalid(
            "Clearing a source requires an explicit unbound_reason",
        ));
    }
    if request.status == Some(PublicationStatus::Published) {
        return Err(invalid("Use the explicit publish action"));
    }
    let previous = super::view::get(db, slug).await?;
    if previous.as_ref().map_or(0, |entry| entry.revision) != request.expected_revision {
        return Err(conflict());
    }
    let now = Utc::now();
    let mut entry = previous.clone().unwrap_or_else(|| SkillTemplateEntry {
        id: uuid::Uuid::new_v4().to_string(),
        slug: slug.into(),
        revision: 0,
        binding_revision: 0,
        status: PublicationStatus::Draft,
        source: None,
        projection: None,
        curated: CuratedPresentation {
            category: Category::Research,
            featured: false,
            rank: 0,
            locales: BTreeMap::new(),
        },
        review: None,
        reconcile: ReconcileState::default(),
        unbound_reason: None,
        staged: None,
        created_by: actor.user_id.clone(),
        updated_by: actor.user_id.clone(),
        created_at: now,
        updated_at: now,
    });
    if request.status == Some(PublicationStatus::Retired) {
        if previous.is_none() {
            return Err(invalid("Unknown template"));
        }
        if request.source.is_some()
            || request.curated.is_some()
            || request.review.is_some()
            || request.unbound_reason.is_some()
            || request.expect_instructions_sha256.is_some()
            || request.expect_direct_members.is_some()
            || request.expect_member_versions.is_some()
        {
            return Err(invalid("Retire uses only status and expected_revision"));
        }
        entry.status = PublicationStatus::Retired;
    } else {
        let mut target = entry.staged.clone().unwrap_or_else(|| StagedRevision {
            source: entry.source.clone(),
            projection: entry.projection.clone(),
            curated: entry.curated.clone(),
            review: entry.review.clone(),
            reconcile: entry.reconcile.clone(),
            unbound_reason: entry.unbound_reason,
            updated_by: actor.user_id.clone(),
            updated_at: now,
        });
        let had_curated = request.curated.is_some();
        if let Some(input) = request.curated.take() {
            target.curated = curated(input, Some(&target.curated))?;
        }
        let reader = PublicCatalogOrnnReader::load(db).await?;
        let binding_changed = request.source.is_some() || request.unbound_reason.is_some();
        if let Some(input) = request.source.as_ref() {
            let (source, projection) = inspect_binding(db, &reader, input).await?;
            if matches!(source, SourceBinding::Skillset { .. })
                && !had_curated
                && let Some(english) = target.curated.locales.get_mut("en")
            {
                english.summary = None;
                english.inputs = None;
                english.output = None;
                english.override_reason = None;
                english.text_hash = reconcile::text_hash(english);
            }
            if target.source.as_ref() != Some(&source) {
                target.review = None;
            }
            target.source = Some(source);
            target.projection = Some(projection);
            target.unbound_reason = None;
        } else if let Some(reason) = request.unbound_reason {
            target.source = None;
            target.projection = None;
            target.review = None;
            target.unbound_reason = Some(reason);
            target.reconcile = ReconcileState::default();
        } else if let Some(source) = &target.source {
            let (kind, id, version) = reconcile::identity(source);
            let (_, projection) = projection::inspect(
                db,
                &reader,
                reader.origin(),
                kind,
                id,
                version,
                Some(source),
                ReaderLane::Write,
            )
            .await
            .map_err(read_error)?;
            target.projection = Some(projection);
        }
        if target.source.is_none() && target.unbound_reason.is_none() {
            return Err(invalid(
                "An unbound draft requires an explicit unbound_reason",
            ));
        }
        if let (Some(source), Some(projection)) = (&target.source, &target.projection) {
            guard(source, projection, &request)?;
        } else if request.expect_instructions_sha256.is_some()
            || request.expect_direct_members.is_some()
            || request.expect_member_versions.is_some()
        {
            return Err(invalid("Expectation guards require a verified source"));
        }
        validate_overrides(
            target.source.as_ref(),
            target.projection.as_ref(),
            &target.curated,
        )?;
        if let Some(input) = request.review.take() {
            review(
                &mut target.curated,
                &mut target.review,
                target
                    .projection
                    .as_ref()
                    .ok_or_else(|| invalid("Unbound entries cannot be reviewed"))?,
                input,
                actor,
            )?;
        }
        if let Some(projection) = target.projection.clone() {
            reconcile::apply_result(
                &mut target.projection,
                &mut target.reconcile,
                &target.curated,
                target.review.as_ref(),
                Ok(projection),
            );
        }
        if !binding_changed && target.source.is_none() {
            target.reconcile = ReconcileState::default();
        }
        target.updated_by = actor.user_id.clone();
        target.updated_at = now;
        if entry.status == PublicationStatus::Published || entry.binding_revision > 0 {
            // Retired, previously published entries retain the last live launch
            // baseline until an explicit publish promotes these pending edits.
            entry.staged = Some(target);
        } else {
            entry.status = PublicationStatus::Draft;
            entry.source = target.source;
            entry.projection = target.projection;
            entry.curated = target.curated;
            entry.review = target.review;
            entry.reconcile = target.reconcile;
            entry.unbound_reason = target.unbound_reason;
            entry.staged = None;
        }
    }
    entry.revision = entry.revision.checked_add(1).ok_or_else(conflict)?;
    entry.updated_by = actor.user_id.clone();
    entry.updated_at = now;
    save_curator(db, previous.as_ref(), &entry, false).await?;
    let _=audit_service::log_actor_event(db.clone(),actor,"assistant_skill_template_updated",Some(json!({"slug":slug,"revision":entry.revision,"source_kind":entry.source.as_ref().map(|source|reconcile::identity(source).0),"retired":entry.status==PublicationStatus::Retired,
        "override_reason":entry.staged.as_ref().map(|staged|&staged.curated).unwrap_or(&entry.curated).locales.get("en").and_then(|text|text.override_reason.as_ref())}))).await;
    Ok(admin_view(&entry))
}

pub(super) fn launch_hash(entry: &SkillTemplateEntry) -> String {
    projection::hash(&(
        &entry.source,
        // Reconciliation may replace or purge display projection before the
        // curator re-reviews it. Live review remains the published baseline.
        entry
            .review
            .as_ref()
            .map(|review| (&review.reviewed_source_digest, &review.reviewed_meta_hash)),
        entry.curated.locales.get("en").map(|text| &text.title),
        entry
            .curated
            .locales
            .iter()
            .map(|(locale, text)| (locale, &text.summary, &text.inputs, &text.output))
            .collect::<Vec<_>>(),
    ))
}
pub async fn publish(
    db: &Database,
    slug: &str,
    actor: &AuditActor,
    request: Publish,
) -> AppResult<Value> {
    let previous = super::view::get(db, slug)
        .await?
        .ok_or_else(|| invalid("Unknown template"))?;
    if previous.revision != request.expected_revision {
        return Err(conflict());
    }
    let reader = PublicCatalogOrnnReader::load(db).await?;
    let mut entry = previous.clone();
    if let Some(staged) = entry.staged.take() {
        entry.source = staged.source;
        entry.projection = staged.projection;
        entry.curated = staged.curated;
        entry.review = staged.review;
        entry.reconcile = staged.reconcile;
        entry.unbound_reason = staged.unbound_reason;
    }
    let source = entry
        .source
        .as_ref()
        .ok_or_else(|| invalid("An explicit source binding is required"))?;
    let (kind, id, version) = reconcile::identity(source);
    let (_, projection) = projection::inspect(
        db,
        &reader,
        reader.origin(),
        kind,
        id,
        version,
        Some(source),
        ReaderLane::Write,
    )
    .await
    .map_err(read_error)?;
    reconcile::apply_result(
        &mut entry.projection,
        &mut entry.reconcile,
        &entry.curated,
        entry.review.as_ref(),
        Ok(projection),
    );
    validate_overrides(
        entry.source.as_ref(),
        entry.projection.as_ref(),
        &entry.curated,
    )?;
    let projection = entry.projection.as_ref().expect("verified projection");
    if matches!(
        projection.publisher.kind,
        PublisherKind::Person | PublisherKind::Unknown
    ) && !entry
        .review
        .as_ref()
        .is_some_and(|review| review.person_publisher_attested)
    {
        return Err(invalid(
            "person_publisher_attested is required for a person or unknown publisher",
        ));
    }
    if entry.reconcile.editorial != EditorialState::Current
        || !projection.compatibility_issues.is_empty()
    {
        return Err(invalid(
            "Verified source and current editorial review are required",
        ));
    }
    if entry
        .curated
        .locales
        .iter()
        .any(|(locale, text)| locale != "en" && !reconcile::locale_current(text, projection))
    {
        return Err(invalid(
            "Every published locale needs a current explicit review",
        ));
    }
    let english = entry
        .curated
        .locales
        .get("en")
        .ok_or_else(|| invalid("English catalog text is required"))?;
    if !projection.outline_available
        && (english.inputs.as_ref().is_none_or(Vec::is_empty)
            || english
                .output
                .as_deref()
                .is_none_or(|output| output.trim().is_empty()))
    {
        return Err(invalid(
            "A skill without an outline needs reviewed inputs and output",
        ));
    }
    entry.status = PublicationStatus::Published;
    if !super::view::listable(&entry, reader.origin(), Utc::now()) {
        return Err(invalid("The template is not eligible for publishing"));
    }
    entry.revision = entry.revision.checked_add(1).ok_or_else(conflict)?;
    if previous.binding_revision == 0 || launch_hash(&entry) != launch_hash(&previous) {
        entry.binding_revision = entry.binding_revision.checked_add(1).ok_or_else(conflict)?;
    }
    entry.updated_by = actor.user_id.clone();
    entry.updated_at = Utc::now();
    save_curator(db, Some(&previous), &entry, true).await?;
    let _=audit_service::log_actor_event(db.clone(),actor,"assistant_skill_template_published",Some(json!({"slug":slug,"revision":entry.revision,"binding_revision":entry.binding_revision,"source_digest":projection.source_digest,"person_publisher_attested":entry.review.as_ref().is_some_and(|review|review.person_publisher_attested)}))).await;
    Ok(admin_view(&entry))
}

pub(super) async fn save_curator(
    db: &Database,
    previous: Option<&SkillTemplateEntry>,
    entry: &SkillTemplateEntry,
    publish: bool,
) -> AppResult<()> {
    let context = (db.clone(), previous.cloned(), entry.clone(), publish);
    super::run_transaction(db, &context, |session, (db, previous, entry, publish)| {
        Box::pin(async move {
            // Shared serialization point prevents write-skew for the count and the
            // single featured entry when two curators publish different slugs.
            db.collection::<bson::Document>(
                crate::services::assistant_access_policy::MIGRATIONS_COLLECTION_NAME,
            )
            .update_one(
                doc! {"_id":"skill-template-catalog-write"},
                doc! {"$inc":{"revision":1_i64}},
            )
            .upsert(true)
            .session(&mut *session)
            .await?;
            let rows = db.collection::<SkillTemplateEntry>(COLLECTION_NAME);
            if previous.is_none()
                && rows.count_documents(doc! {}).session(&mut *session).await? >= MAX_ENTRIES as u64
            {
                return Err(invalid("At most 64 catalog entries are allowed"));
            }
            if *publish
                && entry.curated.featured
                && rows
                    .find_one(
                        doc! {"_id":{"$ne":&entry.id},"status":"published","curated.featured":true},
                    )
                    .session(&mut *session)
                    .await?
                    .is_some()
            {
                return Err(invalid("Only one published template can be featured"));
            }
            if let Some(previous) = previous {
                // Preserve fields that are deliberately outside the curator
                // model, including the first-launch transaction fence token.
                let mut fields = bson::to_document(entry)
                    .map_err(|_| AppError::Internal("Catalog serialization failed".into()))?;
                fields.remove("_id");
                fields.remove("_launch_fence");
                let changed = rows
                    .update_one(
                        doc! {"_id":&previous.id,"revision":previous.revision},
                        doc! {"$set":fields},
                    )
                    .session(&mut *session)
                    .await?;
                if changed.matched_count != 1 {
                    return Err(conflict());
                }
            } else {
                rows.insert_one(entry)
                    .session(&mut *session)
                    .await
                    .map_err(|error| {
                        if crate::services::assistant_team_service::is_duplicate(&error) {
                            conflict()
                        } else {
                            error.into()
                        }
                    })?;
            }
            Ok(())
        })
    })
    .await
}

pub async fn reconcile_now(db: &Database, request: Reconcile) -> AppResult<Value> {
    let reader = PublicCatalogOrnnReader::load(db).await?;
    let filter = if let Some(slug) = request.slug {
        if !valid_slug(&slug) {
            return Err(invalid("Invalid catalog slug"));
        }
        doc! {"slug":slug}
    } else {
        doc! {}
    };
    let rows: Vec<SkillTemplateEntry> = db
        .collection(COLLECTION_NAME)
        .find(filter)
        .sort(doc! {"slug":1})
        .limit(MAX_ENTRIES as i64)
        .await?
        .try_collect()
        .await?;
    let mut output = vec![];
    for entry in rows {
        let entry = reconcile::reconcile_entry(db, &reader, entry, ReaderLane::ReconcileNow).await;
        if reconcile::save_derived(db, &entry).await? {
            output.push(admin_view(&entry));
        }
    }
    Ok(json!({"items":output}))
}

pub async fn list(db: &Database) -> AppResult<Value> {
    let rows: Vec<SkillTemplateEntry> = db
        .collection(COLLECTION_NAME)
        .find(doc! {})
        .sort(doc! {"curated.rank":1,"slug":1})
        .limit(MAX_ENTRIES as i64)
        .await?
        .try_collect()
        .await?;
    Ok(json!({"items":rows.iter().map(admin_view).collect::<Vec<_>>()}))
}
pub async fn source_preview(db: &Database, slug: &str, input: BindingInput) -> AppResult<Value> {
    if !valid_slug(slug) {
        return Err(invalid("Invalid catalog slug"));
    }
    let reader = PublicCatalogOrnnReader::load(db).await?;
    let (source, projection) = inspect_binding(db, &reader, &input).await?;
    let entry = super::view::get(db, slug).await?;
    let diff = entry
        .as_ref()
        .and_then(|entry| entry.projection.as_ref())
        .map(|old| {
            projection
                .field_hashes
                .iter()
                .filter(|(field, value)| old.field_hashes.get(*field) != Some(*value))
                .map(|(field, _)| field.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| projection.field_hashes.keys().cloned().collect());
    Ok(
        json!({"source":source,"projection":projection_view(&projection),"field_diff":diff,"current":entry.as_ref().map(admin_view)}),
    )
}
fn projection_view(p: &SourceProjection) -> Value {
    json!({"projection_schema_version":p.projection_schema_version,"source_origin":p.source_origin,"source_digest":p.source_digest,"name":p.name,"description":p.description,"publisher":p.publisher,
        "outline_available":p.outline_available,"overview":p.overview,"approach_steps":p.approach_steps,"needs":p.needs,"produces":p.produces,"members":p.members,"transitive_count":p.transitive_count,"is_deprecated":p.is_deprecated,
        "compatibility_issues":p.compatibility_issues,"advisory_tools":p.advisory_tools,"latest_version":p.latest_version,"meta_hash":p.meta_hash,"field_hashes":p.field_hashes,"reader_lane":p.reader_lane,"verified_at":p.verified_at,"fetched_at":p.fetched_at})
}
fn curated_view(curated: &CuratedPresentation) -> Value {
    let locales=curated.locales.iter().map(|(locale,text)|(locale.clone(),json!({
        "title":text.title,"summary":text.summary,"inputs":text.inputs,"output":text.output,"override_reason":text.override_reason,"text_hash":text.text_hash,
        "review":text.review.as_ref().map(|review|json!({"reviewed_text_hash":review.reviewed_text_hash,"reviewed_source_digest":review.reviewed_source_digest,"reviewed_meta_hash":review.reviewed_meta_hash,"reviewed_by":review.reviewed_by,"reviewed_at":review.reviewed_at}))
    }))).collect::<BTreeMap<_,_>>();
    json!({"category":curated.category,"featured":curated.featured,"rank":curated.rank,"locales":locales})
}
fn review_view(review: &EditorialReview) -> Value {
    json!({"reviewed_source_digest":review.reviewed_source_digest,"reviewed_meta_hash":review.reviewed_meta_hash,"reviewed_curated_hash":review.reviewed_curated_hash,
        "person_publisher_attested":review.person_publisher_attested,"reviewed_by":review.reviewed_by,"reviewed_at":review.reviewed_at,"suitability_note":review.suitability_note})
}
fn reconcile_view(state: &ReconcileState) -> Value {
    json!({"mechanical":state.mechanical,"editorial":state.editorial,"drift_signals":state.drift_signals,
        "last_attempt_at":state.last_attempt_at,"last_success_at":state.last_success_at,"reconcile_due_at":state.reconcile_due_at,"attempts":state.attempts,"last_error_code":state.last_error_code})
}
pub(super) fn admin_view(entry: &SkillTemplateEntry) -> Value {
    json!({"id":entry.id,"slug":entry.slug,"revision":entry.revision,"binding_revision":entry.binding_revision,"status":entry.status,"source":entry.source,"projection":entry.projection.as_ref().map(projection_view),
        "curated":curated_view(&entry.curated),"review":entry.review.as_ref().map(review_view),"reconcile":reconcile_view(&entry.reconcile),"unbound_reason":entry.unbound_reason,
        "staged":entry.staged.as_ref().map(|staged|json!({"source":staged.source,"projection":staged.projection.as_ref().map(projection_view),"curated":curated_view(&staged.curated),"review":staged.review.as_ref().map(review_view),"reconcile":reconcile_view(&staged.reconcile),"unbound_reason":staged.unbound_reason,"updated_by":staged.updated_by,"updated_at":staged.updated_at})),
        "created_by":entry.created_by,"updated_by":entry.updated_by,"created_at":entry.created_at,"updated_at":entry.updated_at})
}

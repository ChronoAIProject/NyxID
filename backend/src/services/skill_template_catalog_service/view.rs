//! One eligibility rule and card builder for every catalog consumer.
use super::{MAX_ENTRIES, reader::PublicCatalogOrnnReader, reconcile};
use crate::{
    errors::{AppError, AppResult},
    models::skill_template_catalog::*,
};
use chrono::{DateTime, Duration, Utc};
use futures::TryStreamExt;
use mongodb::{Database, bson::doc};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    Fresh,
    Stale,
}

pub fn listable(entry: &SkillTemplateEntry, origin: &str, now: DateTime<Utc>) -> bool {
    let (Some(source), Some(projection)) = (&entry.source, &entry.projection) else {
        return false;
    };
    let digest = match source {
        SourceBinding::Skill { sha256, .. } => sha256,
        SourceBinding::Skillset { digest, .. } => digest,
    };
    entry.status == PublicationStatus::Published
        && projection.source_origin == origin
        && &projection.source_digest == digest
        && entry.reconcile.mechanical == MechanicalState::Verified
        && entry.reconcile.editorial == EditorialState::Current
        && reconcile::editorial(&entry.curated, entry.review.as_ref(), projection)
            == EditorialState::Current
        && projection.compatibility_issues.is_empty()
        && entry.reconcile.last_success_at.is_some_and(|success| {
            success <= now + Duration::minutes(5) && now - success <= Duration::days(7)
        })
}

#[derive(Clone, Serialize)]
pub struct CardInputView {
    pub label: String,
    pub help: String,
}
#[derive(Clone, Serialize)]
pub struct CardLocaleView {
    pub title: String,
    pub summary: String,
    pub inputs: Vec<CardInputView>,
    pub output: String,
}
#[derive(Serialize)]
pub struct ProjectionSummary {
    pub name: String,
    pub description: String,
    pub outline_available: bool,
    pub overview: Option<String>,
    pub needs: Option<String>,
    pub produces: Option<String>,
    pub member_count: usize,
    pub transitive_count: usize,
}
#[derive(Serialize)]
pub struct CardView {
    pub slug: String,
    pub kind: &'static str,
    pub category: Category,
    pub featured: bool,
    pub rank: i32,
    pub binding_revision: i64,
    pub freshness: Freshness,
    pub projection: ProjectionSummary,
    pub locales: BTreeMap<String, CardLocaleView>,
}
#[derive(Serialize)]
pub struct PublicLocaleView {
    pub title: String,
    pub summary: String,
}
#[derive(Serialize)]
pub struct PublicCardView {
    pub slug: String,
    pub kind: &'static str,
    pub category: Category,
    pub featured: bool,
    pub rank: i32,
    pub locales: BTreeMap<String, PublicLocaleView>,
}
impl From<CardView> for PublicCardView {
    fn from(card: CardView) -> Self {
        Self {
            slug: card.slug,
            kind: card.kind,
            category: card.category,
            featured: card.featured,
            rank: card.rank,
            locales: card
                .locales
                .into_iter()
                .map(|(locale, text)| {
                    (
                        locale,
                        PublicLocaleView {
                            title: text.title,
                            summary: text.summary,
                        },
                    )
                })
                .collect(),
        }
    }
}

pub fn catalog_card_view(
    entry: &SkillTemplateEntry,
    origin: &str,
    now: DateTime<Utc>,
) -> Option<CardView> {
    if !listable(entry, origin, now) {
        return None;
    }
    let projection = entry.projection.as_ref()?;
    let english = entry.curated.locales.get("en")?;
    let effective = |text: &CardText| CardLocaleView {
        title: text.title.clone(),
        summary: text
            .summary
            .clone()
            .unwrap_or_else(|| projection.description.clone()),
        inputs: text
            .inputs
            .as_ref()
            .map(|inputs| {
                inputs
                    .iter()
                    .map(|input| CardInputView {
                        label: input.label.clone(),
                        help: input.help.clone(),
                    })
                    .collect()
            })
            .unwrap_or_else(|| {
                projection
                    .needs
                    .as_ref()
                    .map(|needs| {
                        vec![CardInputView {
                            label: needs.clone(),
                            help: String::new(),
                        }]
                    })
                    .unwrap_or_default()
            }),
        output: text
            .output
            .clone()
            .or_else(|| projection.produces.clone())
            .unwrap_or_default(),
    };
    let mut locales = BTreeMap::from([("en".into(), effective(english))]);
    for (locale, text) in &entry.curated.locales {
        if locale != "en" && reconcile::locale_current(text, projection) {
            // A partial translation falls back to the actual English promises.
            let fallback = locales["en"].clone();
            locales.insert(
                locale.clone(),
                CardLocaleView {
                    title: text.title.clone(),
                    summary: text.summary.clone().unwrap_or(fallback.summary),
                    inputs: text
                        .inputs
                        .as_ref()
                        .map(|inputs| {
                            inputs
                                .iter()
                                .map(|input| CardInputView {
                                    label: input.label.clone(),
                                    help: input.help.clone(),
                                })
                                .collect()
                        })
                        .unwrap_or(fallback.inputs),
                    output: text.output.clone().unwrap_or(fallback.output),
                },
            );
        }
    }
    let (kind, member_count) = match entry.source.as_ref()? {
        SourceBinding::Skill { .. } => ("skill", 0),
        SourceBinding::Skillset {
            direct_member_ids, ..
        } => ("skillset", direct_member_ids.len()),
    };
    Some(CardView {
        slug: entry.slug.clone(),
        kind,
        category: entry.curated.category,
        featured: entry.curated.featured,
        rank: entry.curated.rank,
        binding_revision: entry.binding_revision,
        freshness: if now - entry.reconcile.last_success_at? < Duration::hours(24) {
            Freshness::Fresh
        } else {
            Freshness::Stale
        },
        projection: ProjectionSummary {
            name: projection.name.clone(),
            description: projection.description.clone(),
            outline_available: projection.outline_available,
            overview: projection.overview.clone(),
            needs: projection.needs.clone(),
            produces: projection.produces.clone(),
            member_count,
            transitive_count: projection.transitive_count,
        },
        locales,
    })
}

pub async fn get(db: &Database, slug: &str) -> AppResult<Option<SkillTemplateEntry>> {
    db.collection(COLLECTION_NAME)
        .find_one(doc! {"slug":slug})
        .await
        .map_err(|_| AppError::ServicePoolInfrastructureUnavailable)
}
pub async fn list(db: &Database) -> AppResult<Vec<CardView>> {
    let reader = PublicCatalogOrnnReader::load(db)
        .await
        .map_err(|_| AppError::ServicePoolInfrastructureUnavailable)?;
    let rows: Vec<SkillTemplateEntry> = db
        .collection(COLLECTION_NAME)
        .find(doc! {"status":"published"})
        .sort(doc! {"curated.featured":-1,"curated.category":1,"curated.rank":1,"slug":1})
        .limit(MAX_ENTRIES as i64)
        .await
        .map_err(|_| AppError::ServicePoolInfrastructureUnavailable)?
        .try_collect()
        .await
        .map_err(|_| AppError::ServicePoolInfrastructureUnavailable)?;
    let now = Utc::now();
    Ok(rows
        .iter()
        .filter_map(|entry| catalog_card_view(entry, reader.origin(), now))
        .collect())
}

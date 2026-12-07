//! Labelled offline catalog fixtures for launch-transaction tests. They use the
//! curator CAS/publish writer; real-reader and full-stack tests prove Ornn IO.
use super::{admin, projection, reconcile};
use crate::{errors::AppResult, models::skill_template_catalog::*};
use chrono::Utc;
use mongodb::{Database, bson::doc};
use std::collections::BTreeMap;

pub(crate) async fn publish(
    db: &Database,
    slug: &str,
    source: SourceBinding,
    title: &str,
) -> AppResult<SkillTemplateEntry> {
    super::ensure_indexes(db).await?;
    let services = db.collection::<crate::models::downstream_service::DownstreamService>(
        crate::models::downstream_service::COLLECTION_NAME,
    );
    if services
        .find_one(doc! {"slug":"ornn-api","is_active":true})
        .await?
        .is_none()
    {
        let mut service = crate::test_utils::test_auto_connected_catalog_service();
        service.slug = "ornn-api".into();
        services.insert_one(service).await?;
    }
    let origin = super::active_origin(db).await?;
    let now = Utc::now();
    let (name, digest, outline) = match &source {
        SourceBinding::Skill { name, sha256, .. } => (name.clone(), sha256.clone(), false),
        SourceBinding::Skillset { name, digest, .. } => (name.clone(), digest.clone(), true),
    };
    let mut p = SourceProjection {
        projection_schema_version: super::PROJECTION_SCHEMA_VERSION,
        source_origin: origin,
        source_digest: digest,
        name,
        description: "TEST FIXTURE: source projection for transaction coverage.".into(),
        publisher: CatalogPublisher {
            kind: PublisherKind::Unknown,
            label: None,
        },
        outline_available: outline,
        overview: outline.then(|| "TEST FIXTURE: overview.".into()),
        approach_steps: vec![],
        needs: Some("Fixture input".into()),
        produces: Some("Fixture output".into()),
        members: vec![],
        transitive_count: 0,
        is_deprecated: false,
        compatibility_issues: vec![],
        advisory_tools: vec![],
        latest_version: None,
        meta_hash: String::new(),
        field_hashes: BTreeMap::new(),
        reader_lane: ReaderLane::Write,
        verified_at: now,
        fetched_at: now,
    };
    projection::stamp_hashes(&mut p);
    let mut text = CardText {
        title: title.into(),
        summary: None,
        inputs: (!outline).then(|| {
            vec![CardInput {
                label: "Fixture input".into(),
                help: "TEST DATA ONLY.".into(),
            }]
        }),
        output: (!outline).then(|| "Fixture output".into()),
        override_reason: None,
        text_hash: String::new(),
        review: None,
    };
    text.text_hash = reconcile::text_hash(&text);
    let curated = CuratedPresentation {
        category: Category::Research,
        featured: false,
        rank: 0,
        locales: BTreeMap::from([("en".into(), text)]),
    };
    let curator = uuid::Uuid::from_u128(1000).to_string();
    let review = EditorialReview {
        reviewed_source_digest: p.source_digest.clone(),
        reviewed_meta_hash: p.meta_hash.clone(),
        reviewed_curated_hash: reconcile::curated_hash(&curated),
        person_publisher_attested: true,
        reviewed_by: curator.clone(),
        reviewed_at: now,
        suitability_note: "TEST FIXTURE ONLY: not live Ornn verification.".into(),
    };
    let previous = super::get(db, slug).await?;
    let mut entry = SkillTemplateEntry {
        id: previous
            .as_ref()
            .map(|entry| entry.id.clone())
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
        slug: slug.into(),
        revision: previous.as_ref().map_or(1, |entry| entry.revision + 1),
        binding_revision: previous.as_ref().map_or(0, |entry| entry.binding_revision),
        status: PublicationStatus::Published,
        source: Some(source),
        projection: Some(p),
        curated,
        review: Some(review),
        reconcile: ReconcileState::default(),
        unbound_reason: None,
        staged: None,
        created_by: curator.clone(),
        updated_by: curator,
        created_at: now,
        updated_at: now,
    };
    if previous
        .as_ref()
        .is_none_or(|old| admin::launch_hash(old) != admin::launch_hash(&entry))
    {
        entry.binding_revision += 1;
    }
    let current = entry.projection.clone().unwrap();
    reconcile::apply_result(
        &mut entry.projection,
        &mut entry.reconcile,
        &entry.curated,
        entry.review.as_ref(),
        Ok(current),
    );
    admin::save_curator(db, previous.as_ref(), &entry, true).await?;
    Ok(entry)
}

/// Test-only reconciliation uses the production derived-data CAS writer.
pub(crate) async fn hide(db: &Database, slug: &str) -> AppResult<()> {
    let mut entry = super::get(db, slug).await?.unwrap();
    entry.projection = None;
    entry.reconcile.mechanical = MechanicalState::Unavailable {
        reason: "not_public".into(),
    };
    assert!(reconcile::save_derived(db, &entry).await?);
    Ok(())
}

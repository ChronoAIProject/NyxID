use super::{projection, reconcile, verification_tests::fixture, view::*};
use crate::models::skill_template_catalog::*;
use chrono::{Duration, Utc};
use mongodb::bson::doc;

#[tokio::test]
async fn listability_matrix_freshness_locale_currency_and_schema_restamp() {
    let db = crate::test_utils::connect_test_database("catalog_card_matrix")
        .await
        .unwrap();
    super::seed_if_needed(&db).await.unwrap();
    let mut entry = db
        .collection::<SkillTemplateEntry>(COLLECTION_NAME)
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    let (reader, source) = fixture();
    let (kind, id, version) = reconcile::identity(&source);
    let origin = "https://catalog-fixture.example.invalid";
    let (_, projection) = projection::inspect(
        &db,
        &reader,
        origin,
        kind,
        id,
        version,
        Some(&source),
        ReaderLane::Write,
    )
    .await
    .unwrap();
    entry.source = Some(source);
    entry.status = PublicationStatus::Published;
    entry.curated.locales.retain(|locale, _| locale == "en");
    let english = entry.curated.locales.get_mut("en").unwrap();
    english.summary = None;
    english.text_hash = reconcile::text_hash(english);
    entry.review = Some(EditorialReview {
        reviewed_source_digest: projection.source_digest.clone(),
        reviewed_meta_hash: projection.meta_hash.clone(),
        reviewed_curated_hash: reconcile::curated_hash(&entry.curated),
        person_publisher_attested: true,
        reviewed_by: uuid::Uuid::new_v4().to_string(),
        reviewed_at: Utc::now(),
        suitability_note: "TEST DATA ONLY: card matrix.".into(),
    });
    reconcile::apply_result(
        &mut entry.projection,
        &mut entry.reconcile,
        &entry.curated,
        entry.review.as_ref(),
        Ok(projection.clone()),
    );
    let now = Utc::now();
    assert!(listable(&entry, origin, now));
    assert!(matches!(
        catalog_card_view(&entry, origin, now).unwrap().freshness,
        Freshness::Fresh
    ));
    for status in [PublicationStatus::Draft, PublicationStatus::Retired] {
        let mut bad = entry.clone();
        bad.status = status;
        assert!(!listable(&bad, origin, now));
    }
    for state in [
        MechanicalState::Never,
        MechanicalState::Failed {
            reason: "pin_mismatch".into(),
        },
        MechanicalState::Unavailable {
            reason: "private".into(),
        },
    ] {
        let mut bad = entry.clone();
        bad.reconcile.mechanical = state;
        assert!(!listable(&bad, origin, now));
    }
    for part in ["source", "meta", "curated"] {
        let mut bad = entry.clone();
        bad.reconcile.editorial = EditorialState::NeedsReview {
            parts: vec![part.into()],
        };
        assert!(!listable(&bad, origin, now));
    }
    let mut bad = entry.clone();
    bad.projection = None;
    assert!(!listable(&bad, origin, now));
    let mut bad = entry.clone();
    bad.source = None;
    assert!(!listable(&bad, origin, now));
    let mut bad = entry.clone();
    bad.review = None;
    assert!(!listable(&bad, origin, now));
    assert!(!listable(&entry, "https://different-origin.invalid", now));
    let mut bad = entry.clone();
    bad.projection
        .as_mut()
        .unwrap()
        .compatibility_issues
        .push(CompatibilityIssue {
            code: CompatibilityCode::UnavailableTool,
            skill_id: "fixture".into(),
        });
    assert!(!listable(&bad, origin, now));
    let mut boundary = entry.clone();
    boundary.reconcile.last_success_at = Some(now - Duration::hours(24));
    assert!(matches!(
        catalog_card_view(&boundary, origin, now).unwrap().freshness,
        Freshness::Stale
    ));
    boundary.reconcile.last_success_at = Some(now - Duration::days(7));
    assert!(listable(&boundary, origin, now));
    boundary.reconcile.last_success_at = Some(now + Duration::seconds(1));
    assert!(
        listable(&boundary, origin, now),
        "Replica clock skew is tolerated"
    );
    boundary.reconcile.last_success_at = Some(now + Duration::minutes(5));
    assert!(listable(&boundary, origin, now));
    boundary.reconcile.last_success_at =
        Some(now + Duration::minutes(5) + Duration::milliseconds(1));
    assert!(
        !listable(&boundary, origin, now),
        "Far-future proof is refused"
    );
    boundary.reconcile.last_success_at = Some(now - Duration::days(7) - Duration::milliseconds(1));
    assert!(!listable(&boundary, origin, now));
    assert!(boundary.projection.is_some());
    reconcile::apply_result(
        &mut boundary.projection,
        &mut boundary.reconcile,
        &boundary.curated,
        boundary.review.as_ref(),
        Err(super::reader::ReadFailure::Transient("outage")),
    );
    assert!(
        !listable(&boundary, origin, Utc::now()) && boundary.projection.is_some(),
        "An outage ages to hidden without purging"
    );
    let mut translated = entry.curated.locales["en"].clone();
    translated.title = "合成测试标题".into();
    translated.summary = Some("合成来源说明".into());
    translated.text_hash = reconcile::text_hash(&translated);
    translated.review = None;
    entry
        .curated
        .locales
        .insert("zh-CN".into(), translated.clone());
    assert!(
        !catalog_card_view(&entry, origin, now)
            .unwrap()
            .locales
            .contains_key("zh-CN"),
        "Stale translation falls back to English"
    );
    translated.review = Some(LocaleReview {
        reviewed_text_hash: reconcile::text_hash(&translated),
        reviewed_source_digest: projection.source_digest.clone(),
        reviewed_meta_hash: projection.meta_hash.clone(),
        reviewed_by: uuid::Uuid::new_v4().to_string(),
        reviewed_at: now,
    });
    entry.curated.locales.insert("zh-CN".into(), translated);
    assert_eq!(
        catalog_card_view(&entry, origin, now).unwrap().locales["zh-CN"].summary,
        "合成来源说明"
    );
    let mut restamped = projection.clone();
    restamped.projection_schema_version += 1;
    restamped.overview = Some("A newly parsed outline.".into());
    projection::stamp_hashes(&mut restamped);
    reconcile::apply_result(
        &mut entry.projection,
        &mut entry.reconcile,
        &entry.curated,
        entry.review.as_ref(),
        Ok(restamped),
    );
    assert!(
        listable(&entry, origin, Utc::now()),
        "A schema-only projection change preserves core review"
    );
    let mut changed = projection;
    changed.description = "Different authored description.".into();
    projection::stamp_hashes(&mut changed);
    reconcile::apply_result(
        &mut entry.projection,
        &mut entry.reconcile,
        &entry.curated,
        entry.review.as_ref(),
        Ok(changed),
    );
    assert!(
        entry
            .reconcile
            .drift_signals
            .contains(&DriftSignal::DescriptionChanged)
    );
    assert!(!listable(&entry, origin, Utc::now()));
    crate::test_utils::drop_test_database(&db).await;
}

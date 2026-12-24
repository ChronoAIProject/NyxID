//! Insert-only platform migration. External Ornn IO never blocks startup.
use super::super::assistant_access_policy::MIGRATIONS_COLLECTION_NAME;
use crate::{
    errors::{AppError, AppResult},
    models::skill_template_catalog::{
        COLLECTION_NAME, CuratedPresentation, PublicationStatus, ReconcileState,
        SkillTemplateEntry, SourceBinding, UnboundReason,
    },
};
use chrono::Utc;
use mongodb::{
    Database,
    bson::{self, doc},
};
use serde::Deserialize;
use uuid::Uuid;

const MARKER: &str = "skill-template-catalog-v2";
// This file is migration input only; runtime listing never reads it.
const BOOTSTRAP: &str = include_str!("seed.json");

#[derive(Deserialize)]
struct Seed {
    slug: String,
    source: Option<SourceBinding>,
    unbound_reason: Option<UnboundReason>,
    curated: CuratedPresentation,
}

fn entries() -> Vec<SkillTemplateEntry> {
    let now = Utc::now();
    serde_json::from_str::<Vec<Seed>>(BOOTSTRAP)
        .expect("checked-in template seed")
        .into_iter()
        .map(|entry| SkillTemplateEntry {
            id: Uuid::new_v4().to_string(),
            slug: entry.slug,
            revision: 0,
            binding_revision: 0,
            status: PublicationStatus::Draft,
            source: entry.source,
            projection: None,
            curated: entry.curated,
            review: None,
            reconcile: ReconcileState::default(),
            unbound_reason: entry.unbound_reason,
            staged: None,
            created_by: "system".into(),
            updated_by: "system".into(),
            created_at: now,
            updated_at: now,
        })
        .collect()
}

pub async fn seed_if_needed(db: &Database) -> AppResult<()> {
    let markers = db.collection::<bson::Document>(MIGRATIONS_COLLECTION_NAME);
    if markers.find_one(doc! {"_id":MARKER}).await?.is_some() {
        return Ok(());
    }
    let collection = db.collection::<bson::Document>(COLLECTION_NAME);
    for entry in entries() {
        let slug = entry.slug.clone();
        let document = bson::to_document(&entry)
            .map_err(|_| AppError::Internal("Template seed serialization failed".into()))?;
        let result = collection
            .update_one(doc! {"slug":&slug}, doc! {"$setOnInsert":document})
            .upsert(true)
            .await;
        if let Err(error) = result {
            // Concurrent insert-only seeders converge on the unique slug.
            if !super::super::assistant_team_service::is_duplicate(&error) {
                return Err(error.into());
            }
            if collection.find_one(doc! {"slug":slug}).await?.is_none() {
                return Err(error.into());
            }
        }
    }
    markers
        .update_one(
            doc! {"_id":MARKER},
            doc! {"$setOnInsert":{"completed_at":bson::DateTime::now()}},
        )
        .upsert(true)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::skill_template_catalog::{EditorialState, MechanicalState};

    #[test]
    fn seed_has_real_bindings_and_unreviewed_drafts() {
        let entries = entries();
        assert_eq!(entries.len(), 15);
        for (index, entry) in entries.iter().enumerate() {
            assert!(entry.status == PublicationStatus::Draft);
            assert!(entry.projection.is_none() && entry.review.is_none() && entry.staged.is_none());
            assert!(entry.reconcile.mechanical == MechanicalState::Never);
            assert!(entry.reconcile.editorial == EditorialState::Unreviewed);
            assert_eq!(entry.curated.locales.len(), 3);
            for locale in entry.curated.locales.values() {
                assert!(locale.review.is_none() && locale.text_hash.is_empty());
            }
            if index < 4 || index >= 7 {
                assert!(matches!(entry.source, Some(SourceBinding::Skill { .. })));
                assert!(entry.unbound_reason.is_none());
            } else {
                assert!(entry.source.is_none());
                assert!(entry.unbound_reason == Some(UnboundReason::UnsuitableLegacySource));
                assert!(
                    entry
                        .curated
                        .locales
                        .values()
                        .all(|text| text.summary.is_none()
                            && text.inputs.is_none()
                            && text.output.is_none())
                );
            }
        }
    }

    #[test]
    fn persisted_catalog_is_bson_dated_and_accepts_additive_fields() {
        let entry = entries().remove(0);
        let mut doc = bson::to_document(&entry).unwrap();
        assert!(doc.get_datetime("created_at").is_ok());
        assert_eq!(
            doc.get_document("reconcile")
                .unwrap()
                .get_document("mechanical")
                .unwrap()
                .get_str("state")
                .unwrap(),
            "never"
        );
        doc.insert("future_catalog_field", true);
        doc.get_document_mut("curated")
            .unwrap()
            .insert("future_curated_field", true);
        let restored: SkillTemplateEntry = bson::from_document(doc).unwrap();
        assert_eq!(restored.slug, entry.slug);
        assert!(restored.projection.is_none());
    }

    #[tokio::test]
    async fn seed_resumes_partial_inserts_preserves_curators_and_marks_last() {
        let db = crate::test_utils::connect_test_database("catalog_seed")
            .await
            .unwrap();
        super::super::ensure_indexes(&db).await.unwrap();
        // Existing deployments with the first migration still receive new slugs.
        db.collection::<bson::Document>(MIGRATIONS_COLLECTION_NAME)
            .insert_one(doc! {"_id":"skill-template-catalog-v1"})
            .await
            .unwrap();
        let rows = db.collection::<bson::Document>(COLLECTION_NAME);
        let indexes = rows.list_index_names().await.unwrap();
        for name in [
            "skill_template_catalog_slug",
            "skill_template_catalog_listing",
            "skill_template_catalog_due",
        ] {
            assert!(indexes.iter().any(|index| index == name));
        }
        let mut first = bson::to_document(&entries().remove(0)).unwrap();
        first.insert("updated_by", "curator");
        first.insert("revision", 8_i64);
        rows.insert_one(first).await.unwrap();
        let markers = db.collection::<bson::Document>(MIGRATIONS_COLLECTION_NAME);
        assert!(
            markers
                .find_one(doc! {"_id":MARKER})
                .await
                .unwrap()
                .is_none()
        );
        seed_if_needed(&db).await.unwrap();
        let before = rows.find(doc! {}).sort(doc! {"slug":1}).await.unwrap();
        use futures::TryStreamExt;
        let before: Vec<bson::Document> = before.try_collect().await.unwrap();
        assert_eq!(before.len(), 15);
        assert_eq!(
            before
                .iter()
                .find(|row| row.get_str("updated_by") == Ok("curator"))
                .unwrap()
                .get_i64("revision")
                .unwrap(),
            8
        );
        assert!(
            markers
                .find_one(doc! {"_id":MARKER})
                .await
                .unwrap()
                .is_some()
        );
        seed_if_needed(&db).await.unwrap();
        let after: Vec<bson::Document> = rows
            .find(doc! {})
            .sort(doc! {"slug":1})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(before, after);
        let mut duplicate = after[0].clone();
        duplicate.insert("_id", Uuid::new_v4().to_string());
        assert!(
            rows.insert_one(duplicate).await.is_err(),
            "slug must remain unique"
        );
        crate::test_utils::drop_test_database(&db).await;
    }

    #[tokio::test]
    async fn concurrent_seeders_converge_without_overwriting_rows() {
        let db = crate::test_utils::connect_test_database("catalog_seed_race")
            .await
            .unwrap();
        super::super::ensure_indexes(&db).await.unwrap();
        let (first, second) = tokio::join!(seed_if_needed(&db), seed_if_needed(&db));
        first.unwrap();
        second.unwrap();
        assert_eq!(
            db.collection::<bson::Document>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            15
        );
        assert_eq!(
            db.collection::<bson::Document>(MIGRATIONS_COLLECTION_NAME)
                .count_documents(doc! {"_id":MARKER})
                .await
                .unwrap(),
            1
        );
        crate::test_utils::drop_test_database(&db).await;
    }
}

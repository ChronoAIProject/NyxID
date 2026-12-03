use super::{projection::*, reader::*, reconcile::*};
use crate::{
    errors::AppResult,
    models::skill_template_catalog::*,
    services::agent_skill_service::{OrnnCode, OrnnOutcome, OrnnReader},
};
use mongodb::bson::{self, doc};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Cursor, Write},
};

const ID: &str = "30000000-0000-4000-8000-000000000001";
pub(super) const PERSON: &str = "30000000-0000-4000-8000-000000000002";
const DEP: &str = "30000000-0000-4000-8000-000000000003";
const SET: &str = "30000000-0000-4000-8000-000000000004";
const ORIGIN: &str = "https://catalog-fixture.example.invalid";
pub(super) const PRIVATE: &str = "fixture-person-private@example.invalid";

#[derive(Clone)]
pub(super) struct Fixture {
    pub(super) replies: BTreeMap<String, Vec<u8>>,
    refused: Option<(String, u16)>,
}
#[async_trait::async_trait]
impl OrnnReader for Fixture {
    async fn get(&self, path: &str) -> AppResult<Vec<u8>> {
        self.classified(http::Method::GET, path, vec![])
            .await
            .into_skill_read_result()
    }
    async fn classified(&self, _: http::Method, path: &str, _: Vec<u8>) -> OrnnOutcome {
        if let Some((refused, status)) = &self.refused
            && refused == path
        {
            return OrnnOutcome::Response {
                status: *status,
                code: OrnnCode::Unknown,
                rules: vec![],
            };
        }
        match self.replies.get(path) {
            Some(bytes) => OrnnOutcome::Ok(bytes.clone()),
            None => OrnnOutcome::Response {
                status: 404,
                code: OrnnCode::Unknown,
                rules: vec![],
            },
        }
    }
}
impl Fixture {
    fn put(&mut self, path: &str, value: Value) {
        self.replies.insert(
            path.into(),
            serde_json::to_vec(&json!({"data":value})).unwrap(),
        );
    }
    fn mutate(&mut self, path: &str, edit: impl FnOnce(&mut Value)) {
        let mut value: Value = serde_json::from_slice(&self.replies[path]).unwrap();
        edit(&mut value["data"]);
        self.put(path, value["data"].clone());
    }
    fn skill(&mut self, id: &str, name: &str, md: &str) -> String {
        let mut archive = zip::ZipWriter::new(Cursor::new(vec![]));
        archive
            .start_file("SKILL.md", zip::write::SimpleFileOptions::default())
            .unwrap();
        archive.write_all(md.as_bytes()).unwrap();
        let raw = archive.finish().unwrap().into_inner();
        let hash = hex::encode(Sha256::digest(&raw));
        self.put(&format!("/api/v1/skills/{id}?version=1.0"),json!({"guid":id,"name":name,"version":"1.0","skillHash":hash,"isPrivate":false,"isDeprecated":false,"description":"Source-authored description.","metadata":{"runtimes":null,"tools":[{"tool":"shell"}]},"createdBy":PERSON,"createdByEmail":PRIVATE,"createdByDisplayName":"Private fixture person","sharedWithUsers":[PRIVATE],"grants":[PRIVATE]}));
        self.put(
            &format!("/api/v1/skills/{id}/closure?version=1.0"),
            json!({"items":[]}),
        );
        self.put(&format!("/api/v1/skills/{id}/versions"),json!({"items":[{"version":"2.0","createdByEmail":PRIVATE},{"version":"1.0","createdByEmail":PRIVATE}]}));
        self.replies
            .insert(format!("/api/v1/skills/{id}/versions/1.0/download"), raw);
        hash
    }
}
pub(super) fn fixture() -> (Fixture, SourceBinding) {
    let mut reader = Fixture {
        replies: BTreeMap::new(),
        refused: None,
    };
    let hash=reader.skill(ID,"catalog-root","---\nname: catalog-root\nmetadata:\n  runtime: null\n  tool-list: [filesystem, shell, web-search]\n---\nGuidance.");
    let dep_hash = reader.skill(DEP, "catalog-member", "Dependency guidance.");
    reader.put(&format!("/api/v1/skills/{ID}/closure?version=1.0"),json!({"items":[{"guid":DEP,"name":"catalog-member","version":"1.0","skillHash":dep_hash}]}));
    (
        reader,
        SourceBinding::Skill {
            skill_id: ID.into(),
            name: "catalog-root".into(),
            version: "1.0".into(),
            sha256: hash,
        },
    )
}
async fn inspect_fixture(
    db: &mongodb::Database,
    reader: &Fixture,
    source: &SourceBinding,
) -> ReadResult<SourceProjection> {
    let (kind, id, version) = identity(source);
    inspect(
        db,
        reader,
        ORIGIN,
        kind,
        id,
        version,
        Some(source),
        ReaderLane::Write,
    )
    .await
    .map(|(_, projection)| projection)
}

#[tokio::test]
async fn whole_skill_closure_checks_visibility_echo_pin_archive_metadata_and_privacy() {
    let db = crate::test_utils::connect_test_database("catalog_public_projection")
        .await
        .unwrap();
    db.collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
        .insert_one(doc! {"_id":PERSON,"user_type":"person"})
        .await
        .unwrap();
    let (reader, source) = fixture();
    let projection = inspect_fixture(&db, &reader, &source).await.unwrap();
    assert!(
        projection.publisher.kind == PublisherKind::Person && projection.publisher.label.is_none()
    );
    assert!(!projection.outline_available && projection.compatibility_issues.is_empty());
    assert_eq!(projection.description, "Source-authored description.");
    assert_eq!(projection.latest_version.as_deref(), Some("2.0"));
    assert_eq!(projection.members.len(), 1);
    let serialized = serde_json::to_string(&projection).unwrap();
    for forbidden in [
        PRIVATE,
        PERSON,
        "Private fixture person",
        "createdBy",
        "sharedWith",
        "grants",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "projection leaked {forbidden}"
        );
    }
    let stored = bson::to_document(&projection).unwrap();
    assert!(stored.get_datetime("verified_at").is_ok());
    for id in [ID, DEP] {
        let path = format!("/api/v1/skills/{id}?version=1.0");
        let mut missing = reader.clone();
        missing.mutate(&path, |detail| {
            detail.as_object_mut().unwrap().remove("isPrivate");
        });
        assert!(matches!(
            inspect_fixture(&db, &missing, &source).await,
            Err(ReadFailure::Failed("visibility_unverified"))
        ));
        let mut private = reader.clone();
        private.mutate(&path, |detail| detail["isPrivate"] = json!(true));
        assert!(matches!(
            inspect_fixture(&db, &private, &source).await,
            Err(ReadFailure::Unavailable(_))
        ));
        let mut mismatch = reader.clone();
        mismatch.mutate(&path, |detail| detail["skillHash"] = json!("f".repeat(64)));
        assert!(matches!(
            inspect_fixture(&db, &mismatch, &source).await,
            Err(ReadFailure::Failed("pin_mismatch"))
        ));
        let mut malformed = reader.clone();
        malformed.mutate(&path, |detail| detail["metadata"]["tools"] = json!(42));
        let p = inspect_fixture(&db, &malformed, &source).await.unwrap();
        assert!(
            p.compatibility_issues
                .iter()
                .any(|issue| issue.code == CompatibilityCode::MetadataUnreadable)
        );
    }
    for (status, transient) in [(404, false), (408, true), (429, true), (503, true)] {
        let mut error = reader.clone();
        error.refused = Some((format!("/api/v1/skills/{DEP}?version=1.0"), status));
        let result = inspect_fixture(&db, &error, &source).await;
        assert!(if transient {
            matches!(result, Err(ReadFailure::Transient(_)))
        } else {
            matches!(result, Err(ReadFailure::Unavailable(_)))
        });
    }
    let mut too_large = reader.clone();
    too_large.mutate(&format!("/api/v1/skills/{ID}?version=1.0"), |detail| {
        detail["description"] = json!("x".repeat(1537))
    });
    assert!(matches!(
        inspect_fixture(&db, &too_large, &source).await,
        Err(ReadFailure::Failed("too_large"))
    ));
    crate::test_utils::drop_test_database(&db).await;
}

#[tokio::test]
async fn skillset_checks_uncapped_public_members_and_master_outline() {
    let db = crate::test_utils::connect_test_database("catalog_public_set")
        .await
        .unwrap();
    let (mut reader, _) = fixture();
    let mut items = vec![];
    for index in 10..28 {
        let id = uuid::Uuid::from_u128(index).to_string();
        let name = format!("member-{index}");
        let hash = reader.skill(&id, &name, "Member guidance.");
        items.push(json!({"guid":id,"name":name,"version":"1.0","skillHash":hash,"depth":if index<12 {0} else {1}}));
    }
    let instructions = "## Overview\nRead public guidance.\n\n## Approach\n1. **Inspect.** Read source.\n\n## Needs and produces\nNeeds: A request.\nProduces: A response.\n\n## Details\nKeep all procedure text.";
    reader.put(&format!("/api/v1/skillsets/{SET}?version=1.0"),json!({"guid":SET,"name":"public-set","version":"1.0","description":"Public set description.","instructions":instructions,"members":["member-10@1.0","member-11@1.0"],"memberVisibilityState":"all-public","createdByEmail":PRIVATE,"createdByDisplayName":"Private fixture person","createdBy":PERSON}));
    reader.put(
        &format!("/api/v1/skillsets/{SET}/closure?version=1.0"),
        json!({"instructions":instructions,"items":items}),
    );
    reader.put(
        &format!("/api/v1/skillsets/{SET}/versions"),
        json!({"items":[{"version":"1.0","createdByEmail":PRIVATE}]}),
    );
    let (source, projection) = inspect(
        &db,
        &reader,
        ORIGIN,
        "skillset",
        SET,
        "1.0",
        None,
        ReaderLane::Write,
    )
    .await
    .unwrap();
    assert!(projection.outline_available);
    assert_eq!(projection.members.len(), 18);
    let last = uuid::Uuid::from_u128(27).to_string();
    let mut private = reader.clone();
    private.mutate(&format!("/api/v1/skills/{last}?version=1.0"), |detail| {
        detail["isPrivate"] = json!(true)
    });
    assert!(matches!(
        inspect_fixture(&db, &private, &source).await,
        Err(ReadFailure::Unavailable(_))
    ));
    let mut missing = reader.clone();
    missing.mutate(&format!("/api/v1/skillsets/{SET}?version=1.0"), |detail| {
        detail
            .as_object_mut()
            .unwrap()
            .remove("memberVisibilityState");
    });
    assert!(matches!(
        inspect_fixture(&db, &missing, &source).await,
        Err(ReadFailure::Failed("visibility_unverified"))
    ));
    let mut restricted = reader.clone();
    restricted.mutate(&format!("/api/v1/skillsets/{SET}?version=1.0"), |detail| {
        detail["memberVisibilityState"] = json!("restricted")
    });
    assert!(matches!(
        inspect_fixture(&db, &restricted, &source).await,
        Err(ReadFailure::Unavailable(_))
    ));
    let mut master = reader.clone();
    master.mutate(
        &format!("/api/v1/skillsets/{SET}/closure?version=1.0"),
        |detail| detail["instructions"] = json!("different master"),
    );
    assert!(matches!(
        inspect_fixture(&db, &master, &source).await,
        Err(ReadFailure::Failed("master_mismatch"))
    ));
    for path in [
        format!("/api/v1/skillsets/{SET}?version=1.0"),
        format!("/api/v1/skillsets/{SET}/closure?version=1.0"),
    ] {
        reader.mutate(&path, |detail| {
            detail["instructions"] = json!("No structured outline.")
        });
    }
    assert!(matches!(
        inspect(
            &db,
            &reader,
            ORIGIN,
            "skillset",
            SET,
            "1.0",
            None,
            ReaderLane::Write
        )
        .await,
        Err(ReadFailure::Failed("outline_invalid"))
    ));
    crate::test_utils::drop_test_database(&db).await;
}

#[tokio::test]
async fn reconcile_outcomes_preserve_transient_content_purge_private_and_fence_curator_writes() {
    let db = crate::test_utils::connect_test_database("catalog_reconcile_fence")
        .await
        .unwrap();
    super::ensure_indexes(&db).await.unwrap();
    super::seed_if_needed(&db).await.unwrap();
    let (reader, source) = fixture();
    let projection = inspect_fixture(&db, &reader, &source).await.unwrap();
    let rows = db.collection::<SkillTemplateEntry>(COLLECTION_NAME);
    let mut entry = rows.find_one(doc! {}).await.unwrap().unwrap();
    entry.source = Some(source);
    entry.projection = Some(projection.clone());
    let mut state = ReconcileState::default();
    let mut previous = None;
    apply_result(
        &mut previous,
        &mut state,
        &entry.curated,
        None,
        Ok(projection.clone()),
    );
    assert!(state.mechanical == MechanicalState::Verified && previous.is_some());
    let success = state.last_success_at;
    apply_result(
        &mut previous,
        &mut state,
        &entry.curated,
        None,
        Err(ReadFailure::Transient("ornn_timeout")),
    );
    assert!(state.mechanical == MechanicalState::Verified && previous.is_some());
    assert_eq!(state.last_success_at, success);
    for (status, reason) in [(408, "ornn_timeout"), (429, "ornn_rate_limited")] {
        let mut refused = reader.clone();
        refused.refused = Some((format!("/api/v1/skills/{ID}?version=1.0"), status));
        let result = inspect_fixture(&db, &refused, entry.source.as_ref().unwrap()).await;
        assert!(matches!(&result, Err(ReadFailure::Transient(code)) if *code == reason));
        let before = chrono::Utc::now();
        let retained = serde_json::to_value(&previous).unwrap();
        apply_result(&mut previous, &mut state, &entry.curated, None, result);
        assert_eq!(state.mechanical, MechanicalState::Verified);
        assert_eq!(state.last_success_at, success);
        assert_eq!(state.last_error_code.as_deref(), Some(reason));
        assert_eq!(serde_json::to_value(&previous).unwrap(), retained);
        let due = state.reconcile_due_at.unwrap();
        assert!(due >= before + chrono::Duration::minutes(5));
        assert!(due <= chrono::Utc::now() + chrono::Duration::minutes(5));
    }
    apply_result(
        &mut previous,
        &mut state,
        &entry.curated,
        None,
        Err(ReadFailure::Failed("hash_mismatch")),
    );
    assert!(matches!(state.mechanical, MechanicalState::Failed { .. }) && previous.is_some());
    apply_result(
        &mut previous,
        &mut state,
        &entry.curated,
        None,
        Err(ReadFailure::Unavailable("source_private")),
    );
    assert!(matches!(state.mechanical, MechanicalState::Unavailable { .. }) && previous.is_none());
    entry.reconcile = state;
    entry.revision += 1;
    assert!(
        !save_derived(&db, &entry).await.unwrap(),
        "curator revision wins"
    );
    entry.revision -= 1;
    assert!(save_derived(&db, &entry).await.unwrap());
    let stored = rows
        .find_one(doc! {"_id":&entry.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.revision, entry.revision);
    assert_eq!(stored.binding_revision, entry.binding_revision);
    let before = stored.reconcile.mechanical.clone();
    bring_forward(&db, &stored.slug).await.unwrap();
    let after = rows
        .find_one(doc! {"_id":&stored.id})
        .await
        .unwrap()
        .unwrap();
    assert!(after.reconcile.mechanical == before);
    let runtime = crate::services::coordination_service::cluster_lease_runtime();
    let token = runtime
        .acquire(&db, "assistant:skill-template-catalog:reconcile")
        .await
        .unwrap()
        .unwrap();
    assert!(
        runtime
            .acquire(&db, "assistant:skill-template-catalog:reconcile")
            .await
            .unwrap()
            .is_none()
    );
    crate::services::coordination_service::LeaseStore::release(&db, &token)
        .await
        .unwrap();
    crate::test_utils::drop_test_database(&db).await;
}

#[tokio::test]
async fn worker_pages_due_entries_and_refuses_writes_after_lease_loss_or_shutdown() {
    use crate::services::{
        coordination_service::{LeaseStore, cluster_lease_runtime},
        shutdown,
    };
    use futures::TryStreamExt;
    let db = crate::test_utils::connect_test_database("catalog_worker_paging")
        .await
        .unwrap();
    super::ensure_indexes(&db).await.unwrap();
    super::seed_if_needed(&db).await.unwrap();
    let rows = db.collection::<SkillTemplateEntry>(COLLECTION_NAME);
    let template = rows.find_one(doc! {}).await.unwrap().unwrap();
    for index in 0..40 {
        let mut entry = template.clone();
        entry.id = uuid::Uuid::new_v4().to_string();
        entry.slug = format!("page-{index:02}");
        entry.source = None;
        entry.projection = None;
        rows.insert_one(entry).await.unwrap();
    }
    rows.update_many(doc! {}, doc! {"$set":{"source":null,"projection":null}})
        .await
        .unwrap();
    let mut service = crate::test_utils::test_auto_connected_catalog_service();
    service.slug = "ornn-api".into();
    // Unbound drafts do no network IO; the worker only needs the active origin.
    db.collection::<crate::models::downstream_service::DownstreamService>(
        crate::models::downstream_service::COLLECTION_NAME,
    )
    .insert_one(service)
    .await
    .unwrap();
    let runtime = shutdown::Runtime::default();
    sweep_with_shutdown(&db, &runtime).await.unwrap();
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 47);
    assert_eq!(
        rows.count_documents(doc! {"reconcile.reconcile_due_at":{"$gt":bson::DateTime::now()}})
            .await
            .unwrap(),
        47,
        "Both 32-row pages must settle"
    );
    let before: Vec<bson::Document> = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find(doc! {})
        .sort(doc! {"slug":1})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    sweep_with_shutdown(&db, &runtime).await.unwrap();
    let after: Vec<bson::Document> = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find(doc! {})
        .sort(doc! {"slug":1})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(before, after, "An immediate duplicate pass is idempotent");
    let (reader, source) = fixture();
    let cached = inspect_fixture(&db, &reader, &source).await.unwrap();
    db.collection::<bson::Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&template.id},
            doc! {"$set":{"projection":bson::to_bson(&cached).unwrap()}},
        )
        .await
        .unwrap();
    assert!(
        mark_origin_changes_due(&db, "https://different-registry.invalid")
            .await
            .unwrap()
    );
    assert_eq!(
        rows.count_documents(doc! {"reconcile.reconcile_due_at":{"$lte":bson::DateTime::now()}})
            .await
            .unwrap(),
        47,
        "One mismatch makes every entry due, including future-scheduled unbound drafts"
    );
    db.collection::<bson::Document>(COLLECTION_NAME)
        .update_one(doc! {"_id":&template.id}, doc! {"$set":{"projection":null}})
        .await
        .unwrap();
    sweep_with_shutdown(&db, &runtime).await.unwrap();
    assert_eq!(
        rows.count_documents(doc! {"reconcile.reconcile_due_at":{"$gt":bson::DateTime::now()}})
            .await
            .unwrap(),
        47
    );
    let mut entry = rows.find_one(doc! {}).await.unwrap().unwrap();
    entry.reconcile.last_error_code = Some("must_not_write".into());
    let lease_runtime = cluster_lease_runtime();
    let token = lease_runtime
        .acquire(&db, "assistant:skill-template-catalog:reconcile")
        .await
        .unwrap()
        .unwrap();
    let mut stale = entry.clone();
    stale.revision += 1;
    assert_eq!(
        save_if_active(&db, &token, &stale, &runtime).await.unwrap(),
        SaveOutcome::RevisionSkipped
    );
    let mut next = rows
        .find_one(doc! {"_id":{"$ne":&entry.id}})
        .await
        .unwrap()
        .unwrap();
    next.reconcile.last_error_code = Some("next_entry_saved".into());
    assert_eq!(
        save_if_active(&db, &token, &next, &runtime).await.unwrap(),
        SaveOutcome::Saved,
        "A curator revision skip leaves the lease usable for the next entry"
    );
    assert_eq!(
        rows.find_one(doc! {"_id":&next.id})
            .await
            .unwrap()
            .unwrap()
            .reconcile
            .last_error_code,
        next.reconcile.last_error_code
    );
    LeaseStore::release(&db, &token).await.unwrap();
    assert_eq!(
        save_if_active(&db, &token, &entry, &runtime).await.unwrap(),
        SaveOutcome::Stop
    );
    let token = lease_runtime
        .acquire(&db, "assistant:skill-template-catalog:reconcile")
        .await
        .unwrap()
        .unwrap();
    runtime.begin_drain();
    assert_eq!(
        save_if_active(&db, &token, &entry, &runtime).await.unwrap(),
        SaveOutcome::Stop
    );
    assert!(
        rows.find_one(doc! {"_id":&entry.id})
            .await
            .unwrap()
            .unwrap()
            .reconcile
            .last_error_code
            .is_none()
    );
    LeaseStore::release(&db, &token).await.unwrap();
    crate::test_utils::drop_test_database(&db).await;
}

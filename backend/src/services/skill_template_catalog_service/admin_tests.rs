use super::{
    admin::*,
    verification_tests::{PERSON, PRIVATE, fixture},
    view,
};
use crate::{
    errors::AppError, models::skill_template_catalog::*, services::audit_service::AuditActor,
};
use mongodb::bson::{self, doc};
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

#[test]
fn admin_dtos_reject_supplied_server_fields_at_every_level() {
    for request in [
        json!({"expected_revision":0,"projection":{}}),
        json!({"expected_revision":0,"source":{"kind":"skill","id":"id","version":"1.0","sha256":"untrusted"}}),
        json!({"expected_revision":0,"review":{"parts":["source"],"suitability_note":"test","reviewed_by":"forged"}}),
        json!({"expected_revision":0,"curated":{"category":"research","featured":false,"rank":0,"locales":{"en":{"title":"test","text_hash":"forged"}}}}),
        json!({"expected_revision":0,"curated":{"category":"research","featured":false,"rank":0,"locales":{"en":{"title":"test","inputs":[{"label":"input","help":"text","hidden":"untrusted"}]}}}}),
    ] {
        assert!(serde_json::from_value::<Update>(request).is_err());
    }
    for value in [
        "Valid",
        "x",
        "../unsafe",
        "bad_slug",
        "-start",
        &"x".repeat(65),
    ] {
        assert!(!valid_slug(value));
    }
    assert!(valid_slug("a1-template"));
}

fn presentation(rank: i32, featured: bool) -> Value {
    json!({"category":"research","featured":featured,"rank":rank,"locales":{"en":{"title":"Fixture test guidance","summary":null,"inputs":[{"label":"Request","help":"Labelled local test input."}],"output":"Labelled test response."}}})
}
fn explicit_review(attested: bool) -> Value {
    json!({"parts":["source","meta","curated"],"suitability_note":"TEST DATA ONLY: controlled local fixture suitability review.","person_publisher_attested":attested})
}
fn update(value: Value) -> Update {
    serde_json::from_value(value).unwrap()
}

#[tokio::test]
async fn retire_unknown_template_refuses_without_creating_a_row() {
    let db = crate::test_utils::connect_test_database("catalog_retire_unknown")
        .await
        .unwrap();
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(
        &uuid::Uuid::new_v4().to_string(),
    ));
    let result = set(
        &db,
        "unknown-template",
        &actor,
        update(json!({"expected_revision":0,"status":"retired"})),
    )
    .await;
    assert!(
        matches!(result, Err(AppError::ValidationError(ref message)) if message == "Unknown template")
    );
    assert_eq!(
        db.collection::<SkillTemplateEntry>(COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    crate::test_utils::drop_test_database(&db).await;
}

#[tokio::test]
async fn human_review_attestation_staging_cas_atomic_featured_and_redaction() {
    let db = crate::test_utils::connect_test_database("catalog_admin_publish")
        .await
        .unwrap();
    super::ensure_indexes(&db).await.unwrap();
    super::seed_if_needed(&db).await.unwrap();
    db.collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
        .insert_one(doc! {"_id":PERSON,"user_type":"person"})
        .await
        .unwrap();
    let server = MockServer::start().await;
    let (fixture, source) = fixture();
    for (route, bytes) in fixture.replies.clone() {
        let url = url::Url::parse(&format!("https://fixture.invalid{route}")).unwrap();
        Mock::given(method("GET"))
            .and(path(url.path()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .mount(&server)
            .await;
    }
    let mut service = crate::test_utils::test_auto_connected_catalog_service();
    service.slug = "ornn-api".into();
    service.base_url = server.uri();
    db.collection::<crate::models::downstream_service::DownstreamService>(
        crate::models::downstream_service::COLLECTION_NAME,
    )
    .insert_one(service)
    .await
    .unwrap();
    let actor = AuditActor {
        user_id: uuid::Uuid::new_v4().to_string(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let SourceBinding::Skill {
        skill_id, version, ..
    } = &source
    else {
        unreachable!()
    };
    Mock::given(method("GET"))
        .and(path("/api/v1/skill-search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"items":[
            {"guid":skill_id,"name":"catalog-root","createdByEmail":PRIVATE,"createdByDisplayName":"Private fixture person"},
            {"guid":skill_id,"name":"catalog-root"}
        ]}})))
        .mount(&server).await;
    let preview = source_preview(
        &db,
        "research-paper-writing-rigor",
        BindingInput {
            kind: "skill".into(),
            id: "catalog-root".into(),
            version: version.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(preview["source"]["skill_id"], skill_id.as_str());
    assert_eq!(preview["source"]["version"], version.as_str());
    assert!(!serde_json::to_string(&preview).unwrap().contains(PRIVATE));
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .any(
                |request| request.url.path() == format!("/api/v1/skills/{skill_id}")
                    && request.url.query() == Some("version=1.0")
            )
    );
    assert!(
        source_preview(
            &db,
            "research-paper-writing-rigor",
            BindingInput {
                kind: "skill".into(),
                id: "catalog-root".into(),
                version: "9.0".into(),
            }
        )
        .await
        .is_err(),
        "Name resolution never substitutes an available version for the literal pin"
    );
    let slug = "research-paper-writing-rigor";
    // The active registry has none of the production seed pins, as on staging.
    // This is a real anonymous HTTP 404, not a seeded verified projection.
    reconcile_now(&db, Reconcile { slug: None }).await.unwrap();
    assert_eq!(db.collection::<SkillTemplateEntry>(COLLECTION_NAME).count_documents(doc! {"source.kind":"skill","status":"draft","reconcile.mechanical.state":"unavailable","projection":null}).await.unwrap(),11);
    assert!(view::list(&db).await.unwrap().is_empty());
    let row=set(&db,slug,&actor,update(json!({"expected_revision":0,"source":{"kind":"skill","id":skill_id,"version":version},"curated":presentation(0,false),"review":explicit_review(false),"expect_member_versions":{"30000000-0000-4000-8000-000000000003":"1.0"}}))).await.unwrap();
    assert_eq!(row["source"]["skill_id"], skill_id.as_str());
    assert_eq!(row["source"]["version"], "1.0");
    let before_seed = super::view::get(&db, slug).await.unwrap().unwrap();
    db.collection::<bson::Document>(
        crate::services::assistant_access_policy::MIGRATIONS_COLLECTION_NAME,
    )
    .delete_one(doc! {"_id":"skill-template-catalog-v2"})
    .await
    .unwrap();
    super::seed_if_needed(&db).await.unwrap();
    assert_eq!(
        bson::to_document(&before_seed).unwrap(),
        bson::to_document(&super::view::get(&db, slug).await.unwrap().unwrap()).unwrap(),
        "setOnInsert never overwrites the curator's new GUID/version/review"
    );
    assert_eq!(row["reconcile"]["mechanical"]["state"], "verified");
    assert_eq!(row["reconcile"]["editorial"]["state"], "current");
    assert_eq!(row["projection"]["publisher"]["kind"], "person");
    assert!(row["projection"]["publisher"]["label"].is_null());
    assert!(row["review"]["reviewed_at"].is_string());
    assert!(row["reconcile"]["last_success_at"].is_string());
    assert!(
        publish(
            &db,
            slug,
            &actor,
            Publish {
                expected_revision: 1
            }
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("person_publisher_attested")
    );
    assert!(
        view::list(&db).await.unwrap().is_empty(),
        "A mechanically verified draft is never listed"
    );
    let row = set(
        &db,
        slug,
        &actor,
        update(json!({"expected_revision":1,"review":explicit_review(true)})),
    )
    .await
    .unwrap();
    assert_eq!(row["revision"], 2);
    let live = publish(
        &db,
        slug,
        &actor,
        Publish {
            expected_revision: 2,
        },
    )
    .await
    .unwrap();
    assert_eq!(live["binding_revision"], 1);
    let cards = view::list(&db).await.unwrap();
    assert_eq!(cards.len(), 1);
    let card = serde_json::to_value(&cards[0]).unwrap();
    assert_eq!(
        card["locales"]["en"]["summary"],
        "Source-authored description."
    );
    let public = serde_json::to_value(view::PublicCardView::from(
        cards.into_iter().next().unwrap(),
    ))
    .unwrap();
    for value in [&card, &public] {
        let output = value.to_string();
        for forbidden in [
            PRIVATE,
            PERSON,
            "Private fixture person",
            "createdBy",
            "reviewed_by",
            "suitability_note",
            "source_origin",
            "sharedWith",
            "grants",
        ] {
            assert!(!output.contains(forbidden), "Card leaked {forbidden}");
        }
    }
    let before = super::view::get(&db, slug).await.unwrap().unwrap();
    db.collection::<bson::Document>(COLLECTION_NAME)
        .update_one(
            doc! {"slug":slug},
            doc! {"$set":{"_launch_fence":"fixture-internal-launch-fence"}},
        )
        .await
        .unwrap();
    let calls = server.received_requests().await.unwrap().len();
    assert!(
        set(
            &db,
            slug,
            &actor,
            update(json!({"expected_revision":3,"source":null}))
        )
        .await
        .is_err(),
        "An explicit null source must never silently keep and publish the old binding"
    );
    assert_eq!(server.received_requests().await.unwrap().len(), calls);
    assert!(
        set(
            &db,
            slug,
            &actor,
            update(json!({"expected_revision":0,"curated":presentation(5,false)}))
        )
        .await
        .is_err()
    );
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        calls,
        "CAS refusal precedes source IO"
    );
    let after = super::view::get(&db, slug).await.unwrap().unwrap();
    assert_eq!(
        bson::to_document(&before).unwrap(),
        bson::to_document(&after).unwrap()
    );
    let staged = set(
        &db,
        slug,
        &actor,
        update(json!({"expected_revision":3,"curated":presentation(22,false)})),
    )
    .await
    .unwrap();
    assert_eq!(staged["curated"]["rank"], 0);
    assert_eq!(staged["staged"]["curated"]["rank"], 22);
    assert_eq!(
        view::list(&db).await.unwrap()[0].rank,
        0,
        "Staged changes are never served"
    );
    let ranked = publish(
        &db,
        slug,
        &actor,
        Publish {
            expected_revision: 4,
        },
    )
    .await
    .unwrap();
    assert_eq!(ranked["binding_revision"], 1);
    assert!(!ranked.to_string().contains("_launch_fence"));
    assert!(!ranked.to_string().contains("fixture-internal-launch-fence"));
    assert_eq!(
        db.collection::<bson::Document>(COLLECTION_NAME)
            .find_one(doc! {"slug":slug})
            .await
            .unwrap()
            .unwrap()
            .get_str("_launch_fence")
            .unwrap(),
        "fixture-internal-launch-fence",
        "Curator set/publish preserves the hidden field without changing it"
    );
    assert_eq!(view::list(&db).await.unwrap()[0].rank, 22);
    for name in ["first-featured", "second-featured"] {
        set(&db,name,&actor,update(json!({"expected_revision":0,"source":{"kind":"skill","id":skill_id,"version":version},"curated":presentation(0,true),"review":explicit_review(true)}))).await.unwrap();
    }
    let (a, b) = tokio::join!(
        publish(
            &db,
            "first-featured",
            &actor,
            Publish {
                expected_revision: 1
            }
        ),
        publish(
            &db,
            "second-featured",
            &actor,
            Publish {
                expected_revision: 1
            }
        )
    );
    assert_ne!(a.is_ok(), b.is_ok(), "Exactly one featured publish wins");
    assert_eq!(
        db.collection::<SkillTemplateEntry>(COLLECTION_NAME)
            .count_documents(doc! {"status":"published","curated.featured":true})
            .await
            .unwrap(),
        1
    );
    set(
        &db,
        slug,
        &actor,
        update(json!({"expected_revision":5,"status":"retired"})),
    )
    .await
    .unwrap();
    assert!(
        view::list(&db)
            .await
            .unwrap()
            .iter()
            .all(|card| card.slug != slug)
    );
    // A retired edit keeps the old publication baseline until publish. Otherwise
    // an old observed revision could silently launch a new GUID after republish.
    let retired = admin_view(&super::view::get(&db, slug).await.unwrap().unwrap());
    let rebound_id = "30000000-0000-4000-8000-000000000003";
    let pending = set(
        &db,
        slug,
        &actor,
        update(json!({
            "expected_revision":retired["revision"],
            "source":{"kind":"skill","id":rebound_id,"version":"1.0"},
            "curated":presentation(22,false),"review":explicit_review(true)
        })),
    )
    .await
    .unwrap();
    assert_eq!(pending["status"], "retired");
    assert_eq!(pending["source"], retired["source"]);
    assert_eq!(pending["staged"]["source"]["skill_id"], rebound_id);
    assert!(
        view::list(&db)
            .await
            .unwrap()
            .iter()
            .all(|card| card.slug != slug)
    );
    let rebound = publish(
        &db,
        slug,
        &actor,
        Publish {
            expected_revision: pending["revision"].as_i64().unwrap(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        rebound["binding_revision"].as_i64().unwrap(),
        retired["binding_revision"].as_i64().unwrap() + 1
    );
    assert_eq!(rebound["source"]["skill_id"], rebound_id);
    // Metadata is outside the source digest. A reconcile updates the projection
    // before review/publish, but must not erase the old launch revision baseline.
    // Keep the published archive pin when changing metadata. A new ZIP can
    // carry a different timestamp when the CLI enables zip's time feature.
    let mut detail: Value = serde_json::from_slice(
        &fixture.replies[&format!("/api/v1/skills/{rebound_id}?version=1.0")],
    )
    .unwrap();
    let description = "TEST DATA ONLY: revised full source description. ".repeat(18);
    detail["data"]["description"] = json!(description);
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/skills/{rebound_id}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(detail))
        .with_priority(1)
        .mount(&server)
        .await;
    let reconciled = reconcile_now(
        &db,
        Reconcile {
            slug: Some(slug.into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        reconciled["items"][0]["projection"]["description"],
        description
    );
    assert_eq!(
        reconciled["items"][0]["reconcile"]["editorial"]["state"],
        "needs_review"
    );
    assert_eq!(
        reconciled["items"][0]["binding_revision"],
        rebound["binding_revision"]
    );
    assert!(
        view::list(&db)
            .await
            .unwrap()
            .iter()
            .all(|card| card.slug != slug)
    );
    let reviewed = set(&db,slug,&actor,update(json!({
        "expected_revision":rebound["revision"],
        "review":{"parts":["meta"],"suitability_note":"TEST DATA ONLY: explicit metadata drift review.","person_publisher_attested":true}
    }))).await.unwrap();
    let republished = publish(
        &db,
        slug,
        &actor,
        Publish {
            expected_revision: reviewed["revision"].as_i64().unwrap(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        republished["binding_revision"].as_i64().unwrap(),
        rebound["binding_revision"].as_i64().unwrap() + 1
    );
    assert!(
        view::list(&db)
            .await
            .unwrap()
            .iter()
            .any(|card| card.slug == slug && card.projection.description == description)
    );
    use futures::TryStreamExt;
    let stored: Vec<bson::Document> = db
        .collection::<bson::Document>(COLLECTION_NAME)
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let audits: Vec<bson::Document> = db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
        .find(doc! {"event_type":{"$regex":"^assistant_skill_template_"}})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(!audits.is_empty());
    for rows in [stored, audits] {
        let serialized = serde_json::to_string(&rows).unwrap();
        for forbidden in [
            PRIVATE,
            PERSON,
            "Private fixture person",
            "createdBy",
            "sharedWith",
        ] {
            assert!(
                !serialized.contains(forbidden),
                "Storage/audit leaked {forbidden}"
            );
        }
    }
    crate::test_utils::drop_test_database(&db).await;
}

#[tokio::test]
async fn expectation_guards_refuse_other_master_direct_members_and_member_versions() {
    let db = crate::test_utils::connect_test_database("catalog_expectations")
        .await
        .unwrap();
    let (reader, root) = fixture();
    let (kind, id, version) = super::reconcile::identity(&root);
    let (_, mut projection) = super::projection::inspect(
        &db,
        &reader,
        "https://fixture.invalid",
        kind,
        id,
        version,
        Some(&root),
        ReaderLane::Write,
    )
    .await
    .unwrap();
    let SourceBinding::Skill {
        skill_id,
        name,
        version,
        sha256,
    } = root
    else {
        unreachable!()
    };
    projection.members.push(ProjectedMember {
        skill_id: skill_id.clone(),
        name,
        version,
        sha256,
    });
    let direct = projection
        .members
        .iter()
        .map(|member| member.skill_id.clone())
        .collect::<Vec<_>>();
    let source = SourceBinding::Skillset {
        skillset_id: uuid::Uuid::from_u128(88).to_string(),
        name: "fixture-set".into(),
        version: "1.0".into(),
        digest: "b".repeat(64),
        instructions_sha256: "a".repeat(64),
        direct_member_ids: direct.clone(),
    };
    let versions = projection
        .members
        .iter()
        .map(|member| (member.skill_id.clone(), member.version.clone()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut reverse = direct;
    reverse.reverse();
    let good = update(
        json!({"expected_revision":0,"expect_instructions_sha256":"a".repeat(64),"expect_direct_members":reverse,"expect_member_versions":versions}),
    );
    guard(&source, &projection, &good).unwrap();
    for request in [
        json!({"expected_revision":0,"expect_instructions_sha256":"f".repeat(64)}),
        json!({"expected_revision":0,"expect_direct_members":[skill_id]}),
        json!({"expected_revision":0,"expect_member_versions":{skill_id:"99.0"}}),
    ] {
        assert!(guard(&source, &projection, &update(request)).is_err());
    }
    crate::test_utils::drop_test_database(&db).await;
}

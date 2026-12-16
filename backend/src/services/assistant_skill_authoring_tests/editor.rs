use super::*;
use crate::models::assistant_settings::AccessMode;
use axum::{
    Json,
    extract::{Path, State},
};

#[path = "editor_wire.rs"]
mod wire;

async fn attached_fixture(name: &str, mode: AccessMode) -> (Fixture, MockServer, String) {
    let f = fixture(name).await;
    let server = setup_ornn(&f).await;
    let (row, card) = make(&f, input(&f.chat.agent_id)).await;
    let skill_id = Uuid::new_v4().to_string();
    mount_publication(&f, &server, &row, &skill_id, "POST").await;
    finish(&f, card, true).await.unwrap();
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/skills/{skill_id}/versions")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data":{"items":[{"version":"1.0"}]}})),
        )
        .mount(&server)
        .await;
    crate::services::assistant_settings_service::update(
        &f.state.db,
        &f.owner,
        crate::services::assistant_settings_service::Update {
            access_mode: Some(mode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    (f, server, skill_id)
}

async fn open(f: &Fixture, skill_id: &str) -> AppResult<Value> {
    let agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id).await?;
    let pin = agent
        .skills
        .iter()
        .find(|pin| pin.skill_id == skill_id)
        .unwrap();
    let Json(response) = crate::handlers::agent_skill_drafts::open(
        State(f.state.clone()),
        crate::test_utils::test_auth_user(&f.owner),
        Path((f.chat.agent_id.clone(), skill_id.to_owned())),
        Json(DraftSelection {
            expected_revision: agent.skills_revision,
            version: pin.version.clone(),
            sha256: pin.sha256.clone(),
        }),
    )
    .await?;
    Ok(serde_json::to_value(response).unwrap())
}

async fn selection(f: &Fixture, skill_id: &str) -> DraftSelection {
    let agent = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    let pin = agent
        .skills
        .iter()
        .find(|pin| pin.skill_id == skill_id)
        .unwrap();
    DraftSelection {
        expected_revision: agent.skills_revision,
        version: pin.version.clone(),
        sha256: pin.sha256.clone(),
    }
}

async fn proposal(f: &Fixture, id: &str) -> AssistantAgentLearningProposal {
    f.state
        .db
        .collection(PROPOSALS_COLLECTION_NAME)
        .find_one(doc! {"_id": id})
        .await
        .unwrap()
        .unwrap()
}

async fn save(f: &Fixture, row: &AssistantAgentLearningProposal) -> AppResult<Value> {
    let bytes = record::body(&f.state.encryption_keys, row).await?;
    let mut draft: GeneratedProposal = serde_json::from_slice(&bytes).unwrap();
    draft.skill_md.push_str("\nReview the updated checklist.");
    let Json(response) = crate::handlers::assistant_agent_learning::edit_draft(
        State(f.state.clone()),
        crate::test_utils::test_auth_user(&f.owner),
        Path((f.chat.agent_id.clone(), row.id.clone())),
        Json(serde_json::from_value(json!({"revision": row.revision, "draft": draft})).unwrap()),
    )
    .await?;
    Ok(response)
}

async fn publication_writes(server: &MockServer) -> usize {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| {
            matches!(request.method.as_str(), "POST" | "PUT")
                && request.url.path().starts_with("/api/v1/skills")
        })
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_editor_open_and_save_never_publish_in_any_access_mode() {
    for mode in [
        AccessMode::Autopilot,
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
    ] {
        let (f, server, skill_id) = attached_fixture("owner_editor_no_publish", mode).await;
        let before = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
            .await
            .unwrap();
        let writes = publication_writes(&server).await;
        let opened = open(&f, &skill_id).await;
        assert_eq!(
            publication_writes(&server).await,
            writes,
            "opening an editor dispatched publication in {mode:?}"
        );
        let opened = opened.unwrap();
        let row = proposal(&f, opened["proposal_id"].as_str().unwrap()).await;
        assert_eq!(row.status, "pending");
        let card = f
            .state
            .db
            .collection::<AssistantAcknowledgement>(ACKNOWLEDGEMENTS_COLLECTION_NAME)
            .find_one(doc! {"authored_skill.proposal_id": &row.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card.status, "pending");
        let saved = save(&f, &row).await;
        assert_eq!(
            publication_writes(&server).await,
            writes,
            "saving a draft dispatched publication in {mode:?}"
        );
        saved.unwrap();
        let after = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
            .await
            .unwrap();
        assert_eq!(after.skills, before.skills);
        assert_eq!(after.skills_revision, before.skills_revision);
        let saved = proposal(&f, &row.id).await;
        assert_eq!(saved.revision, 1);
        assert_eq!(saved.status, "pending");
        let card = f
            .state
            .db
            .collection::<AssistantAcknowledgement>(ACKNOWLEDGEMENTS_COLLECTION_NAME)
            .find_one(
                doc! {"authored_skill.proposal_id": &row.id, "authored_skill.revision": 1_i64},
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(card.status, "pending");
        mount_publication(&f, &server, &saved, &skill_id, "PUT").await;
        finish(&f, card, true).await.unwrap();
        assert_eq!(publication_writes(&server).await, writes + 1);
        let published = proposal(&f, &row.id).await;
        assert_eq!(published.status, "pinned");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_editor_reopens_saved_revision_without_replacing_text_or_card() {
    let (f, server, skill_id) = attached_fixture("owner_editor_resume", AccessMode::Nyxmode).await;
    let opened = open(&f, &skill_id).await.unwrap();
    let row = proposal(&f, opened["proposal_id"].as_str().unwrap()).await;
    save(&f, &row).await.unwrap();
    let saved = proposal(&f, &row.id).await;
    let body = record::body(&f.state.encryption_keys, &saved)
        .await
        .unwrap();
    let cards = f
        .state
        .db
        .collection::<bson::Document>(ACKNOWLEDGEMENTS_COLLECTION_NAME)
        .count_documents(doc! {"authored_skill.proposal_id": &row.id})
        .await
        .unwrap();
    let writes = publication_writes(&server).await;
    let reopened = open(&f, &skill_id).await.unwrap();
    assert_eq!(reopened["proposal_id"], row.id);
    let reopened = proposal(&f, &row.id).await;
    assert_eq!(reopened.revision, saved.revision);
    assert_eq!(
        record::body(&f.state.encryption_keys, &reopened)
            .await
            .unwrap(),
        body
    );
    assert_eq!(
        f.state
            .db
            .collection::<bson::Document>(ACKNOWLEDGEMENTS_COLLECTION_NAME)
            .count_documents(doc! {"authored_skill.proposal_id": &row.id})
            .await
            .unwrap(),
        cards
    );
    assert_eq!(publication_writes(&server).await, writes);
    assert!(matches!(save(&f, &row).await, Err(AppError::Conflict(_))));
    assert_eq!(
        record::body(&f.state.encryption_keys, &proposal(&f, &row.id).await)
            .await
            .unwrap(),
        body
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_editor_recovers_missing_review_without_publishing_or_replacing_edits() {
    let (f, server, skill_id) =
        attached_fixture("owner_editor_review_recovery", AccessMode::Autopilot).await;
    let opened = open(&f, &skill_id).await.unwrap();
    let row = proposal(&f, opened["proposal_id"].as_str().unwrap()).await;
    save(&f, &row).await.unwrap();
    let saved = proposal(&f, &row.id).await;
    let body = record::body(&f.state.encryption_keys, &saved)
        .await
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>(ACKNOWLEDGEMENTS_COLLECTION_NAME)
        .delete_many(
            doc! {"authored_skill.proposal_id": &row.id, "authored_skill.revision": saved.revision},
        )
        .await
        .unwrap();
    let writes = publication_writes(&server).await;
    assert_eq!(open(&f, &skill_id).await.unwrap()["proposal_id"], row.id);
    let reopened = proposal(&f, &row.id).await;
    assert_eq!(reopened.revision, saved.revision);
    assert_eq!(
        record::body(&f.state.encryption_keys, &reopened)
            .await
            .unwrap(),
        body
    );
    let card = f
        .state
        .db
        .collection::<AssistantAcknowledgement>(ACKNOWLEDGEMENTS_COLLECTION_NAME)
        .find_one(
            doc! {"authored_skill.proposal_id": &row.id, "authored_skill.revision": saved.revision},
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(card.status, "pending");
    assert_eq!(publication_writes(&server).await, writes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_editor_rejects_changed_pins_without_publication() {
    let (f, server, skill_id) =
        attached_fixture("owner_editor_pin_fence", AccessMode::Autopilot).await;
    let writes = publication_writes(&server).await;
    for changed in ["revision", "version", "hash"] {
        let mut selected = selection(&f, &skill_id).await;
        match changed {
            "revision" => selected.expected_revision += 1,
            "version" => selected.version = "99.0".into(),
            _ => selected.sha256 = "0".repeat(64),
        }
        let result = crate::handlers::agent_skill_drafts::open(
            State(f.state.clone()),
            crate::test_utils::test_auth_user(&f.owner),
            Path((f.chat.agent_id.clone(), skill_id.clone())),
            Json(selected),
        )
        .await;
        assert!(matches!(result, Err(AppError::Conflict(_))), "{changed}");
    }
    let selected = selection(&f, &skill_id).await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &f.chat.agent_id},
            doc! {"$set": {"skills.0.disabled": true}},
        )
        .await
        .unwrap();
    assert!(matches!(
        crate::handlers::agent_skill_drafts::open(
            State(f.state.clone()),
            crate::test_utils::test_auth_user(&f.owner),
            Path((f.chat.agent_id.clone(), skill_id)),
            Json(selected),
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    assert_eq!(publication_writes(&server).await, writes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_editor_requires_first_party_human_and_authoring_flag() {
    use crate::mw::auth::AuthMethod;
    let (f, server, skill_id) =
        attached_fixture("owner_editor_authority", AccessMode::Autopilot).await;
    let writes = publication_writes(&server).await;
    for (method, credential) in [
        (AuthMethod::ApiKey, "api_key"),
        (AuthMethod::Delegated, "delegated"),
        (AuthMethod::ServiceAccount, "service_account"),
        (AuthMethod::AccessToken, "oauth_client"),
    ] {
        let mut auth = crate::test_utils::test_auth_user(&f.owner);
        if matches!(method, AuthMethod::AccessToken) {
            auth.oauth_client_id = Some("third-party-client".into());
        }
        auth.auth_method = method;
        let error = crate::handlers::agent_skill_drafts::open(
            State(f.state.clone()),
            auth,
            Path((f.chat.agent_id.clone(), skill_id.clone())),
            Json(selection(&f, &skill_id).await),
        )
        .await
        .err()
        .expect("non-human credentials must be refused");
        assert_eq!(error.status_code(), axum::http::StatusCode::FORBIDDEN);
        let body = serde_json::to_value(error.response_body()).unwrap();
        assert_eq!(body["error"], "forbidden");
        assert_eq!(body["details"]["reason"], "credential_type_unsupported");
        assert_eq!(body["details"]["credential_type"], credential);
    }
    let other = Uuid::new_v4().to_string();
    f.state
        .db
        .collection(crate::models::user::COLLECTION_NAME)
        .insert_one(crate::test_utils::test_user(
            &other,
            crate::models::user::UserType::Person,
        ))
        .await
        .unwrap();
    feature_flag_service::set_platform_override(
        &f.state.db,
        learning::FLAG_KEY,
        &FlagTarget::User(other.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
    assert!(matches!(
        crate::handlers::agent_skill_drafts::open(
            State(f.state.clone()),
            crate::test_utils::test_auth_user(&other),
            Path((f.chat.agent_id.clone(), skill_id.clone())),
            Json(selection(&f, &skill_id).await),
        )
        .await,
        Err(AppError::Forbidden(_) | AppError::NotFound(_))
    ));
    feature_flag_service::set_platform_override(
        &f.state.db,
        learning::FLAG_KEY,
        &FlagTarget::User(f.owner.clone()),
        false,
        &f.owner,
    )
    .await
    .unwrap();
    assert!(matches!(
        open(&f, &skill_id).await,
        Err(AppError::Forbidden(_))
    ));
    assert_eq!(publication_writes(&server).await, writes);
}

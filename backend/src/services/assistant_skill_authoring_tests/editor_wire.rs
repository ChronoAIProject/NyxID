use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use tower::ServiceExt;

fn bearer(f: &Fixture) -> zeroize::Zeroizing<String> {
    let token = zeroize::Zeroizing::new(
        crate::crypto::jwt::generate_access_token(
            &f.state.jwt_keys,
            &f.state.config,
            &Uuid::parse_str(&f.owner).unwrap(),
            "read write",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap(),
    );
    zeroize::Zeroizing::new(format!("Bearer {}", token.as_str()))
}

fn request(f: &Fixture, row: &AssistantAgentLearningProposal, raw_draft: &str) -> Request<Body> {
    Request::put(format!(
        "/api/v1/assistant/nyxagent/agents/{}/learning/proposals/{}/draft",
        f.chat.agent_id, row.id,
    ))
    .header("authorization", bearer(f).as_str())
    .header("content-type", "application/json")
    .body(Body::from(format!(
        r#"{{"revision":{},"draft":{raw_draft}}}"#,
        row.revision,
    )))
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_editor_wire_rejects_duplicates_before_saving() {
    let (f, server, skill_id) =
        attached_fixture("editor_wire_duplicates", AccessMode::Autopilot).await;
    let opened = open(&f, &skill_id).await.unwrap();
    let row = proposal(&f, opened["proposal_id"].as_str().unwrap()).await;
    let original = record::body(&f.state.encryption_keys, &row).await.unwrap();
    let mut draft: GeneratedProposal = serde_json::from_slice(&original).unwrap();
    assert!(draft.base_skill.is_some());
    assert!(!draft.files.is_empty());
    draft
        .skill_md
        .push_str("\nCheck the schedule. 保留 [brackets] and {braces} as text.");
    let encoded = serde_json::to_string(&draft).unwrap();
    let name = serde_json::to_string(&draft.name).unwrap();
    let path = format!(
        r#""path":{}"#,
        serde_json::to_string(&draft.files[0].path).unwrap()
    );
    let repeated_file_path = encoded.replacen(&path, &format!("{path},{path}"), 1);
    assert_ne!(repeated_file_path, encoded);
    let malformed = [
        format!(r#"{{"name":{name},{}"#, &encoded[1..]),
        format!(r#"{{"na\u006de":{name},{}"#, &encoded[1..]),
        repeated_file_path,
    ];
    let writes = publication_writes(&server).await;
    let pin = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    let (_, router) = crate::routes::build_router_with_state(f.state.clone());
    let app = router.with_state(f.state.clone());
    for raw in malformed {
        let response = app.clone().oneshot(request(&f, &row, &raw)).await.unwrap();
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "repeated draft members must be refused at HTTP ingress"
        );
        let error: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(error["details"]["rule"], "invalid_shape");
        assert_eq!(error["details"]["field"], "draft");
        let unchanged = proposal(&f, &row.id).await;
        assert_eq!(unchanged.revision, row.revision);
        assert_eq!(
            record::body(&f.state.encryption_keys, &unchanged)
                .await
                .unwrap(),
            original
        );
    }
    let response = app.oneshot(request(&f, &row, &encoded)).await.unwrap();
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "the valid four-container HTTP envelope must remain accepted"
    );
    let saved = proposal(&f, &row.id).await;
    assert_eq!(saved.revision, row.revision + 1);
    let saved: GeneratedProposal = serde_json::from_slice(
        &record::body(&f.state.encryption_keys, &saved)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(saved.skill_md, draft.skill_md);
    assert_eq!(publication_writes(&server).await, writes);
    let after = team::agent(&f.state.db, &f.owner, &f.chat.agent_id)
        .await
        .unwrap();
    assert_eq!(after.skills, pin.skills);
    assert_eq!(after.skills_revision, pin.skills_revision);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn owner_editor_wire_bounds_raw_draft_before_conversion() {
    let (f, server, skill_id) = attached_fixture("editor_wire_bounds", AccessMode::Nyxmode).await;
    let opened = open(&f, &skill_id).await.unwrap();
    let row = proposal(&f, opened["proposal_id"].as_str().unwrap()).await;
    let original = record::body(&f.state.encryption_keys, &row).await.unwrap();
    let draft: Value = serde_json::from_slice(&original).unwrap();
    let (_, router) = crate::routes::build_router_with_state(f.state.clone());
    let app = router.with_state(f.state.clone());
    let writes = publication_writes(&server).await;
    let mut oversized = draft.clone();
    oversized["skill_md"] = json!("x".repeat(validation::MAX_BYTES));
    let mut nested = draft;
    nested["files"][0]["content"] = json!({"text":"not a string"});
    for (value, expected_unit) in [(oversized, Some("bytes")), (nested, None)] {
        let response = app
            .clone()
            .oneshot(request(&f, &row, &value.to_string()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let error: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(error["details"]["field"], "draft");
        if let Some(unit) = expected_unit {
            assert_eq!(error["details"]["unit"], unit);
        } else {
            assert_eq!(error["details"]["rule"], "invalid_shape");
        }
        assert_eq!(proposal(&f, &row.id).await.revision, row.revision);
    }
    assert_eq!(publication_writes(&server).await, writes);
}

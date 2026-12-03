use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use tower::ServiceExt;

async fn request(
    app: &Router,
    method: Method,
    url: &str,
    token: &str,
    body: Value,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(url)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 32 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn group_task_owner_routes_create_read_edit_cancel_and_remove_private_work() {
    let (state, _, server) = setup("group_task_owner_routes").await;
    let coordinator = team::ensure_nyxbot(&state.db, OWNER).await.unwrap();
    let writer = specialist(&state).await;
    let group = crate::services::assistant_group_service::create(
        &state.db,
        OWNER,
        "Weekly brief",
        &[writer.id.clone(), coordinator.id.clone()],
        "user",
    )
    .await
    .unwrap();
    let (_, router) = crate::routes::build_router_with_state(state.clone());
    let app = router.with_state(state.clone());
    let token = crate::services::token_service::create_session_and_issue_tokens(
        &state.db,
        &state.config,
        &state.jwt_keys,
        OWNER,
        None,
        None,
    )
    .await
    .unwrap()
    .access_token;
    let outsider_id = Uuid::new_v4().to_string();
    state
        .db
        .collection(USERS)
        .insert_one(test_user(&outsider_id, UserType::Person))
        .await
        .unwrap();
    let outsider = crate::services::token_service::create_session_and_issue_tokens(
        &state.db,
        &state.config,
        &state.jwt_keys,
        &outsider_id,
        None,
        None,
    )
    .await
    .unwrap()
    .access_token;
    let root = format!("/api/v1/assistant/nyxagent/groups/{}/tasks", group.id);
    let input = json!({"request_id": Uuid::new_v4(), "assignee_agent_ids": [writer.id],
        "reviewer_agent_id": coordinator.id, "deliverables": ["Synthetic brief"],
        "completion_criteria": "Approve both sections", "due_at": Utc::now() + Duration::minutes(114),
        "timezone": "Asia/Singapore"});
    let (status, created) = request(&app, Method::POST, &root, &token, input.clone()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["status"], "assigned");
    assert!(created["source_message_id"].is_string());
    assert!(created["due_at"].as_str().is_some());
    assert!(created.get("create_digest").is_none());
    assert!(created["assignees"][0].get("binding").is_none());
    let id = created["id"].as_str().unwrap();
    let task_url = format!("{root}/{id}");
    assert_eq!(
        request(&app, Method::GET, &root, &token, Value::Null)
            .await
            .1["tasks"][0],
        created
    );
    assert_eq!(
        request(&app, Method::GET, &task_url, &token, Value::Null)
            .await
            .1,
        created
    );
    for (method, url, body) in [
        (Method::GET, &task_url, Value::Null),
        (Method::PATCH, &task_url, json!({"action": "complete"})),
        (Method::POST, &root, input),
    ] {
        let (status, _) = request(&app, method, url, &outsider, body).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    let edit = json!({"due_at": Utc::now() + Duration::minutes(120), "timezone": "UTC"});
    let (status, edited) = request(&app, Method::PATCH, &task_url, &token, edit).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(edited["timezone"], "UTC");
    let (status, closed) = request(
        &app,
        Method::PATCH,
        &task_url,
        &token,
        json!({"action":"cancel"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(closed["status"], "cancelled");
    assert_eq!(closed["terminal_actor"], "owner");
    assert!(closed["deadline_checked_at"].is_null());
    assert_eq!(
        state
            .db
            .collection::<Document>(schedules::WORK)
            .count_documents(doc! {"task_id":id})
            .await
            .unwrap(),
        0
    );
    crate::services::assistant_group_service::delete(&state.db, OWNER, &group.id)
        .await
        .unwrap();
    assert_eq!(
        state
            .db
            .collection::<Document>(crate::models::assistant_group_task::COLLECTION_NAME)
            .count_documents(doc! {"_id":id})
            .await
            .unwrap(),
        0
    );
    server.abort();
}

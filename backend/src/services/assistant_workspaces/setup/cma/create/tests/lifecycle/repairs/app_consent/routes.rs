use super::*;
use crate::test_utils::post_cma_consent;
use wiremock::matchers::method;

const CREATIONS: &str = "workspaces/cma-creations";

async fn signed_in_case() -> (Case, String) {
    let mut t = Box::pin(Case::new()).await;
    let login = token_service::create_session(&t.state.db, &t.p.user.to_string(), None, None)
        .await
        .unwrap();
    t.p.sid = login.session_id.parse().unwrap();
    (t, login.session_token)
}

async fn browser_case() -> (Case, String) {
    let (t, cookie) = signed_in_case().await;
    t.require(json!(["model"]));
    Mock::given(method("POST"))
        .and(path("/api/v1/nyxid-access"))
        .respond_with(ResponseTemplate::new(204))
        .with_priority(1)
        .expect(1)
        .mount(&t.server)
        .await;
    (t, cookie)
}

// Use the same live session for both requests. Read with the token first,
// while the personal connection is still missing.
async fn review_gets(
    t: &Case,
    cookie: &str,
    suffix: &str,
    token_status: StatusCode,
) -> (Value, Value) {
    use crate::crypto::jwt;
    use axum::{
        body::{Body, to_bytes},
        http::{HeaderName, Request as HttpRequest, header},
    };
    use tower::ServiceExt;

    t.register_caller().await;
    t.require(json!(["cma"]));
    let token = jwt::generate_access_token(
        &t.state.jwt_keys,
        &t.state.config,
        &t.p.user,
        "openid",
        Some(&jwt::RbacClaimData {
            roles: None,
            groups: None,
            permissions: None,
            sid: Some(t.p.sid.to_string()),
        }),
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let (_, private) = crate::routes::build_router_with_state(t.state.clone());
    let app = private.with_state(t.state.clone());
    let read = async |name: HeaderName, value: String, expected: StatusCode| -> Value {
        let request = HttpRequest::get(format!("/api/v1/assistant/nyxagent/{CREATIONS}{suffix}"))
            .header(name, value)
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    };
    let bearer = read(
        header::AUTHORIZATION,
        format!("Bearer {token}"),
        token_status,
    )
    .await;
    let rows = t
        .state
        .db
        .collection::<Document>(user_service::COLLECTION_NAME);
    let owner = t.p.user.to_string();
    assert_eq!(
        rows.count_documents(doc! {"user_id":&owner}).await.unwrap(),
        0
    );
    let browser = read(
        header::COOKIE,
        format!("nyx_session={cookie}"),
        StatusCode::OK,
    )
    .await;
    (bearer, browser)
}

async fn check_connected_service(t: &Case, consent: &Value) {
    let row = t
        .state
        .db
        .collection::<Document>(user_service::COLLECTION_NAME)
        .find_one(doc! {"user_id":t.p.user.to_string(),"slug":"cma","is_active":true})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(consent["services"].as_array().unwrap().len(), 1);
    assert_eq!(consent["services"][0]["id"], row.get_str("_id").unwrap());
    assert_eq!(consent["services"][0]["slug"], "cma");
    assert!(consent["review"].is_string());
}

async fn check_choice_get(suffix: &str, parent: &str) {
    let (t, cookie) = signed_in_case().await;
    let (bearer, browser) = review_gets(&t, &cookie, suffix, StatusCode::PRECONDITION_FAILED).await;
    assert_eq!(bearer, json!({"error":"changed"}));
    assert_eq!(browser["choices"][0]["parent"]["kind"], parent);
    check_connected_service(&t, &browser["choices"][0]["consent"]).await;
    t.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn creation_options_connects_missing_services_only_with_a_cookie() {
    check_choice_get(&format!("?workspace={WS}"), "new").await;
}

#[tokio::test]
async fn creation_places_connects_missing_services_only_with_a_cookie() {
    check_choice_get(&format!("/places?workspace={WS}&sandbox=box"), "workspace").await;
}

#[tokio::test]
async fn creation_get_connects_missing_services_only_with_a_cookie() {
    let (t, cookie) = signed_in_case().await;
    t.refuse_credentials(409, true, 1).await;
    let id = Box::pin(t.submit_existing()).await;
    let (bearer, browser) = review_gets(&t, &cookie, &format!("/{id}"), StatusCode::OK).await;
    assert_eq!(bearer["job"], id);
    assert_eq!(bearer["action"], "sign_in");
    assert!(bearer.get("consent").is_none());
    assert_eq!(browser["job"], id);
    assert_eq!(browser["action"], "allow");
    check_connected_service(&t, &browser["consent"]).await;
    t.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_creation_sends_the_access_request_on_approval() {
    let (t, cookie) = browser_case().await;
    t.enable_consent().await;
    let created = post_cma_consent(
        &t.state,
        &cookie,
        CREATIONS,
        t.choice_body().await,
        StatusCode::ACCEPTED,
        Some("ready"),
    )
    .await;
    let id = created["job"].as_str().unwrap();
    t.wait(id, |h| parts(h).unwrap().1.operation.is_some())
        .await;
    t.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn allowing_a_waiting_workspace_job_sends_the_access_request() {
    let (t, cookie) = browser_case().await;
    t.refuse_credentials(409, true, 1).await;
    let id = Box::pin(t.submit_existing()).await;
    t.register_caller().await;
    t.require(json!(["cma"]));
    let view = open_review(&t.state, t.p, &id).await.unwrap();
    assert_eq!(view["consent"]["services"][0]["slug"], "cma");
    assert_eq!(view["action"], "allow");
    let resumed = post_cma_consent(
        &t.state,
        &cookie,
        &format!("{CREATIONS}/{id}/consent"),
        json!({"review":view["consent"]["review"]}),
        StatusCode::OK,
        Some("ready"),
    )
    .await;
    assert_eq!(resumed["job"], id);
    t.wait(&id, |h| parts(h).unwrap().1.operation.is_some())
        .await;
    t.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn allowing_from_the_waiting_sandbox_panel_sends_the_access_request() {
    let (t, cookie) = browser_case().await;
    let id = Box::pin(t.new_box()).await;
    t.remote.lock().unwrap().waiting = true;
    t.tick(&id).await;
    let row = t.creation_row(&id).await;
    assert!(row.waiting_for_cma_credentials);
    t.register_caller().await;
    t.require(json!(["cma"]));
    let route = format!("sandboxes/{}/consent", row.sandbox_ref_id);
    let mut body = json!({"generation":row.sandbox_generation});
    let review = post_cma_consent(
        &t.state,
        &cookie,
        &route,
        body.clone(),
        StatusCode::OK,
        None,
    )
    .await;
    assert_eq!(review["services"][0]["slug"], "cma");
    body["review"] = review["review"].clone();
    post_cma_consent(
        &t.state,
        &cookie,
        &route,
        body,
        StatusCode::NO_CONTENT,
        Some("ready"),
    )
    .await;
    t.state.db.drop().await.unwrap();
}

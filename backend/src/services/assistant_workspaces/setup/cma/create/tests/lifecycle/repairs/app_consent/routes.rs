use super::*;
use crate::test_utils::post_cma_consent;
use wiremock::matchers::method;

const CREATIONS: &str = "workspaces/cma-creations";

async fn browser_case() -> (Case, String) {
    let mut t = Box::pin(Case::new()).await;
    let login = token_service::create_session(&t.state.db, &t.p.user.to_string(), None, None)
        .await
        .unwrap();
    t.p.sid = login.session_id.parse().unwrap();
    t.require(json!(["model"]));
    Mock::given(method("POST"))
        .and(path("/api/v1/nyxid-access"))
        .respond_with(ResponseTemplate::new(204))
        .with_priority(1)
        .expect(1)
        .mount(&t.server)
        .await;
    (t, login.session_token)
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

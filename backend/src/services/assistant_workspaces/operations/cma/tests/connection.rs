use super::*;
use crate::models::workspace_cma_link::{COLLECTION_NAME, Receipt};

fn row(delivery: &str, scopes: Value) -> Value {
    json!({"runtime_id":RUNTIME, "delivery_state":delivery, "scopes":scopes})
}

#[tokio::test]
async fn page_connects_before_linking_and_preserves_existing_scopes() {
    for (items, expected) in [
        (json!([]), json!(["agents_manage", "work_perform"])),
        (
            json!([row("healthy", json!(["workspace_read", "work_perform"]))]),
            json!(["agents_manage", "work_perform", "workspace_read"]),
        ),
    ] {
        let t = Test::new(true, true).await;
        t.connection("admin", items, 200).await;
        let page = list(&t.state, &t.auth, query()).await.unwrap();
        assert_eq!(page["connection"], "connect");
        let request = t.request("link").await;
        assert!(t.puts().is_empty());
        let response = crate::handlers::assistant_workspaces::cma_change(
            axum::extract::State(t.state.clone()),
            t.auth.clone(),
            Ok(axum::Json(serde_json::from_value(request).unwrap())),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(t.puts(), [json!({"scopes":expected})]);
        assert_eq!(t.grants(), 1);
    }
}

#[tokio::test]
async fn a_member_can_reuse_a_sufficient_connection_without_writing_it() {
    let t = Test::new(true, true).await;
    t.connection(
        "member",
        json!([row(
            "retrying",
            json!(["work_create", "work_perform", "agents_manage"])
        )]),
        403,
    )
    .await;
    assert!(list(&t.state, &t.auth, query()).await.unwrap()["connection"].is_null());
    t.send(t.request("link").await).await.unwrap();
    assert!(t.puts().is_empty());
    assert_eq!(t.grants(), 1);
}

#[tokio::test]
async fn preview_and_submit_refuse_missing_authority_or_disabled_delivery() {
    for (role, items, reason) in [
        ("member", json!([]), "connection_admin"),
        (
            "member",
            json!([row("healthy", json!(["agents_manage"]))]),
            "connection_admin",
        ),
        (
            "owner",
            json!([row("suspended", json!(["agents_manage", "work_perform"]))]),
            "connection_disabled",
        ),
        (
            "admin",
            json!([row("disabled", json!(["agents_manage"]))]),
            "connection_disabled",
        ),
        (
            "owner",
            json!([row("healthy", json!(["future"]))]),
            "connection_failed",
        ),
    ] {
        let t = Test::new(true, true).await;
        t.connection(role, items, 200).await;
        let page = list(&t.state, &t.auth, query()).await.unwrap();
        assert_eq!(page["connection"], reason);
        for body in [
            t.request("link").await,
            json!({"workspace":WS,"action":"connect"}),
        ] {
            assert!(matches!(t.send(body).await, Err(Error::Reason(_, r)) if r == reason));
        }
        assert!(t.puts().is_empty());
        assert!(t.stub.lock().unwrap().share.is_none());
        assert_eq!(t.grants(), 0);
    }
}

#[tokio::test]
async fn refused_connection_saves_no_share_grant_or_receipt() {
    let t = Test::new(true, true).await;
    t.connection("owner", json!([]), 403).await;
    assert!(matches!(
        t.send(t.request("link").await).await,
        Err(Error::Reason(_, "connection_failed"))
    ));
    assert_eq!(t.puts().len(), 1);
    assert!(t.stub.lock().unwrap().share.is_none());
    assert_eq!(t.grants(), 0);
    assert_eq!(t.stub.lock().unwrap().cancels, 0);
    assert_eq!(
        t.state
            .db
            .collection::<Receipt>(COLLECTION_NAME)
            .count_documents(mongodb::bson::doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn missing_runtime_blocks_new_permission_but_keeps_withdrawal() {
    let mut t = Test::new(true, true).await;
    t.send(t.request("link").await).await.unwrap();
    t.state.workspaces.as_mut().unwrap().cma_runtime = None;
    assert_eq!(
        list(&t.state, &t.auth, query()).await.unwrap()["connection"],
        "cma_not_available"
    );
    t.send(t.request("stop").await).await.unwrap();
    t.send(t.request("unlink").await).await.unwrap();
    t.stopped();
    assert!(matches!(
        t.send(t.request("renew").await).await,
        Err(Error::Reason(_, "cma_not_available"))
    ));
    assert_eq!(t.read().await.unwrap()["share"]["state"], "cancelled");
    assert_eq!(t.grants(), 1);
    let mut fresh = Test::new(true, true).await;
    fresh.state.workspaces.as_mut().unwrap().cma_runtime = None;
    assert!(matches!(
        fresh.send(fresh.request("link").await).await,
        Err(Error::Reason(_, "cma_not_available"))
    ));
    assert!(fresh.stub.lock().unwrap().share.is_none());
}

#[tokio::test]
async fn connect_alone_leaves_an_old_grant_in_place_for_registration() {
    let t = Test::new(true, true).await;
    let original = t.send(t.request("link").await).await.unwrap();
    t.connection("admin", json!([]), 200).await;
    let stub = t.stub.clone();
    Mock::given(path(format!("/v1/workspaces/{WS}/agents")))
        .respond_with(move |_: &Request| {
            let items = if stub.lock().unwrap().puts.is_empty() {
                json!([])
            } else {
                json!([{"external_id":SHARE,"owner":{"type":"member","id":MEMBER},
                    "access":"owner","state":"active","enabled":true,"name":"CMA Agent 111111"}])
            };
            ResponseTemplate::new(200).set_body_json(json!({"items":items}))
        })
        .with_priority(1)
        .mount(&t._ws)
        .await;
    let waiting = t.read().await.unwrap();
    assert!(waiting["registration"].is_null());
    assert!(t.puts().is_empty());
    t.send(json!({"workspace":WS,"action":"connect"}))
        .await
        .unwrap();
    assert_eq!(
        t.puts(),
        [json!({"scopes":["agents_manage","work_perform"]})]
    );
    let page = list(&t.state, &t.auth, query()).await.unwrap();
    assert!(page["connection"].is_null());
    let after = &page["items"][0];
    assert_eq!(after["registration"]["name"], "CMA Agent 111111");
    assert_eq!(after["share"], original["share"]);
    assert_eq!(after["grant"], original["grant"]);
    assert_eq!(t.grants(), 1);
    assert_eq!(t.stub.lock().unwrap().cancels, 0);
}

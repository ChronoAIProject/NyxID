use super::*;

#[tokio::test]
async fn parallel_confirms_share_the_last_place() {
    let t = Box::pin(Case::new()).await;
    let other = "wsp_00000000000000000000000001";
    let memberships:Vec<_>=[WS,other].into_iter().enumerate().map(|(i,id)|json!({"workspace_id":id,"member_id":format!("mem_{:026}",i+1),"role":"member"})).collect();
    for (route, body) in [
        (
            "/v1/me".into(),
            json!({"subject":t.p.user,"person_present":true,"memberships":memberships}),
        ),
        (
            format!("/v1/workspaces/{other}"),
            json!({"id":other,"name":"Other","state":"active","revision":1,"owner":{"type":"person","id":t.p.user}}),
        ),
        (
            format!("/v1/workspaces/{other}/runtimes"),
            json!({"items":[{"runtime_id":RUNTIME,"delivery_state":"healthy","scopes":["agents_manage","work_perform"]}]}),
        ),
    ] {
        Mock::given(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .with_priority(1)
            .mount(&t._ws)
            .await;
    }
    let mut body = form();
    body["review"] = t.place().await["choices"][0]["review"].clone();
    let q = serde_json::from_value(json!({"workspace":other,"sandbox":"box"})).unwrap();
    let choices = Box::pin(options(&t.state, t.p, q, true, true))
        .await
        .unwrap();
    let mut second = body.clone();
    second["workspace"] = json!(other);
    second["review"] = choices["choices"][0]["review"].clone();
    let keys: Vec<_> = (0..4).map(|_| Uuid::new_v4().to_string()).collect();
    let post = |i: usize| {
        Box::pin(confirm(
            &t.state,
            t.p,
            &keys[i],
            serde_json::from_value(if i.is_multiple_of(2) {
                body.clone()
            } else {
                second.clone()
            })
            .unwrap(),
        ))
    };
    let (_, first, _) = post(0).await.unwrap();
    post(1).await.unwrap();
    let (a, b) = tokio::join!(post(2), post(3));
    let (ok, denied) = if a.is_ok() { (a, b) } else { (b, a) };
    assert!(ok.unwrap().0);
    assert_eq!(
        denied,
        Err(Error::Reason(
            StatusCode::CONFLICT,
            "cma_creation_limit_reached"
        ))
    );
    assert_eq!(post(0).await.unwrap().1["job"], first["job"]);
    assert_eq!(
        t.rows()
            .count_documents(doc! {"phase":PHASE})
            .await
            .unwrap(),
        3
    );
    let messages = t
        .state
        .db
        .collection::<Document>(crate::models::assistant_message::COLLECTION_NAME);
    assert_eq!(
        messages
            .count_documents(doc! {"text":"Follow agent setup in the workspace."})
            .await
            .unwrap(),
        3
    );
    let open = || {
        Box::pin(jobs(
            &t.state,
            t.p,
            serde_json::from_value(json!({"open":true})).unwrap(),
        ))
    };
    let list = open().await.unwrap();
    assert_eq!(list["limit"], 3);
    let rows = list["jobs"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().any(|v| v["workspace"] == other
        && v["workspace_name"] == "Other"
        && v["can_cancel"] == true));
    let key = first["job"].as_str().unwrap();
    t.wait(key, |h| parts(h).unwrap().1.operation.is_some())
        .await;
    Box::pin(get(&t.state, t.p, key, true)).await.unwrap();
    assert_eq!(open().await.unwrap()["jobs"].as_array().unwrap().len(), 2);
    let (_, outsider) =
        crate::services::assistant_workspaces::setup::tests::template_recipient(&t.state).await;
    let view = jobs(
        &t.state,
        outsider,
        serde_json::from_value(json!({"open":true})).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(view["jobs"], json!([]));
}

#[tokio::test]
async fn sweep_bounds_each_phase_and_skips_a_bad_candidate() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    let before = t.leased(&id, doc! {}).await;
    let docs = t.state.db.collection::<Document>(COLLECTION_NAME);
    for phase in [PHASE, "head"] {
        for i in (0..5).rev() {
            let mut row = bson::to_document(&before).unwrap();
            row.insert("phase", phase);
            row.insert("proposal_id", Uuid::new_v4().to_string());
            if i == 0 {
                row.remove("_id");
            } else {
                row.insert("_id", format!("{phase}-{i}"));
            }
            row.get_document_mut("creation")
                .unwrap()
                .insert("due_at", apply::later(i - 20));
            docs.insert_one(row).await.unwrap();
        }
    }
    assert_eq!(apply::sweep(&t.state).await, Err(Error::Changed));
    let epoch = parts(&before).unwrap().0.epoch;
    for phase in [PHASE, "head"] {
        for i in 1..=3 {
            t.wait(&format!("{phase}-{i}"), |h| {
                parts(h).unwrap().0.epoch > epoch
            })
            .await;
        }
        let last = t
            .rows()
            .find_one(doc! {"_id":format!("{phase}-4")})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(parts(&last).unwrap().0.epoch, epoch);
    }
}

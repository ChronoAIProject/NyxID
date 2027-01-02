use super::*;

async fn granted(t: &Case) -> String {
    let id = Box::pin(t.start()).await;
    t.registration(json!([]), true).await;
    t.receipt(&id).await;
    t.tick(&id).await;
    let h = t
        .wait(&id, |h| {
            let (r, _) = parts(h).unwrap();
            r.complete || r.steps[3].retry.is_some()
        })
        .await;
    assert!(!parts(&h).unwrap().0.complete);
    assert!(parts(&h).unwrap().1.grant.is_some());
    id
}

#[tokio::test]
async fn missing_agent_waits_until_the_saved_share_closes_at_a_newer_version() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(granted(&t)).await;
    Mock::given(path("/api/v1/agents/writer"))
        .respond_with(ResponseTemplate::new(404))
        .with_priority(1)
        .mount(&t.server)
        .await;
    assert_eq!(t.tick(&id).await["status"], "running");
    {
        let mut r = t.remote.lock().unwrap();
        let share = r.share.as_mut().unwrap();
        share["state"] = json!("closed");
        share["mapping_version"] = json!(4);
    }
    let v = t.tick(&id).await;
    assert_eq!(v["status"], "failed");
    assert_eq!(v["reason"], LINK_CHANGED);
    assert_eq!(v["permission"], "none");
    assert!(v["expires_at"].is_null());
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
}

#[tokio::test]
async fn newer_active_or_reassigned_share_does_not_prove_absence() {
    for agent in ["writer", "other"] {
        let t = Box::pin(Case::new()).await;
        let id = Box::pin(granted(&t)).await;
        {
            let mut r = t.remote.lock().unwrap();
            let share = r.share.as_mut().unwrap();
            share["mapping_version"] = json!(3);
            share["current_agent_id"] = json!(agent);
        }
        let v = t.tick(&id).await;
        assert_eq!(v["status"], "failed");
        assert_eq!(v["reason"], LINK_CHANGED);
        assert_eq!(v["permission"], "unknown");
        assert_eq!(v["check_first"], true);
        assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
    }
}

#[tokio::test]
async fn partial_old_and_inconsistent_shares_wait_for_the_exact_active_mapping() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(granted(&t)).await;
    let active = t.remote.lock().unwrap().share.clone().unwrap();
    let mut ended = active.clone();
    ended["state"] = json!("cancelled");
    ended["mapping_version"] = json!(4);
    Mock::given(path("/api/v1/guild-shares"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"items":[ended],"partial":true})),
        )
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&t.server)
        .await;
    assert_eq!(t.tick(&id).await["status"], "running");
    ended["mapping_version"] = json!(1);
    t.remote.lock().unwrap().share = Some(ended);
    assert_eq!(t.tick(&id).await["status"], "running");
    t.remote.lock().unwrap().share = Some(active);
    let h = t
        .leased(
            &id,
            doc! {"cma.spent.version":2_i64,"cma.grant_version":2_i64},
        )
        .await;
    Box::pin(drive(&t.state, &h)).await.unwrap();
    assert_eq!(
        get(&t.state, t.p, &id, false).await.unwrap()["status"],
        "running"
    );
    let h = t
        .leased(
            &id,
            doc! {"cma.spent.version":1_i64,"cma.grant_version":1_i64},
        )
        .await;
    Box::pin(drive(&t.state, &h)).await.unwrap();
    assert_eq!(t.settled(&id).await["status"], "ready");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
}

#[tokio::test]
async fn deleted_agent_after_spend_ends_the_job_without_repeating_permission() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    t.receipt(&id).await;
    {
        let mut remote = t.remote.lock().unwrap();
        remote.lost = true;
        remote.hide_grant = true;
    }
    assert_eq!(t.tick(&id).await["permission"], "unknown");
    t.remote.lock().unwrap().agent_status = Some("deleted");
    let v = t.tick(&id).await;
    assert_eq!(v["status"], "failed");
    assert_eq!(v["reason"], AGENT_DELETED);
    assert_eq!(v["permission"], "unknown");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
}

#[tokio::test]
async fn full_workspace_is_final_only_on_first_dispatch() {
    for replay in [false, true] {
        let t = Box::pin(Case::new()).await;
        let earlier = if replay {
            t.remote.lock().unwrap().lose_creation = true;
            Some(Box::pin(t.start()).await)
        } else {
            None
        };
        let problem = json!({"status":429,"code":"agent_limit_reached",
            "type":"https://spec.chrono-ai.fun/cma/1.0/problems/agent-limit-reached"});
        Mock::given(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(429).set_body_json(problem))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&t.server)
            .await;
        if let Some(id) = earlier {
            let v = t.tick(&id).await;
            assert_eq!(v["status"], "running");
            assert_eq!(v["check_first"], true);
            t.tick(&id).await;
            t.tick(&id).await;
            assert_eq!(t.settled(&id).await["status"], "ready");
            assert_eq!(t.remote.lock().unwrap().created.len(), 1);
        } else {
            let mut body = form();
            body["review"] = t.place().await["choices"][0]["review"].clone();
            let (_, v, _) = Box::pin(confirm(
                &t.state,
                t.p,
                &Uuid::new_v4().to_string(),
                serde_json::from_value(body).unwrap(),
            ))
            .await
            .unwrap();
            let v = t.settled(v["job"].as_str().unwrap()).await;
            assert_eq!(v["status"], "failed");
            assert_eq!(v["reason"], PARENT);
            assert_eq!(v["check_first"], false);
            assert_eq!(t.remote.lock().unwrap().grant_calls, 0);
        }
    }
}

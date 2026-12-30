use super::*;

impl Case {
    async fn submit_existing(&self) -> String {
        let mut body = form();
        body["review"] = self.place().await["choices"][0]["review"].clone();
        self.confirm_and_wait(body).await
    }

    fn assert_no_permission(&self) {
        let remote = self.remote.lock().unwrap();
        assert!(remote.share.is_none());
        assert_eq!(remote.grant_calls, 0);
    }
}

#[tokio::test]
async fn review_reads_renamed_agents_at_the_cma_character_limit() {
    for (field, title) in [("title", "文".repeat(64)), ("owner_title", "📝".repeat(64))] {
        let t = Box::pin(Case::new()).await;
        let id = Box::pin(t.start()).await;
        t.receipt(&id).await;
        let mut agent = json!({"id":"writer","owner_id":t.p.user.to_string(),"status":"ready",
            "sandbox_id":"box","workspace_id":"tools","profile":{"permission_level":"guarded"}});
        agent[field] = json!(title);
        Mock::given(path("/api/v1/agents/writer"))
            .respond_with(ResponseTemplate::new(200).set_body_json(agent))
            .with_priority(1)
            .mount(&t.server)
            .await;
        assert_eq!(t.tick(&id).await["action"], "review");
        let view = Box::pin(review(&t.state, t.p, &id, None)).await.unwrap();
        assert_eq!(view["name"], title);
        assert_eq!(view["can_confirm"], true);
        t.assert_no_permission();
    }
}

#[tokio::test]
async fn failed_operations_keep_only_a_display_id() {
    for status in [409, 429, 200] {
        for outcome in ["failed", "cancelled"] {
            let t = Box::pin(Case::new()).await;
            let mut body = json!({"id":"job","status":outcome,"agent_id":"writer"});
            if status == 429 {
                body["failure"] = json!({"code":LIMIT});
            }
            let route = if status == 200 {
                "/api/v1/agent-lifecycle/job"
            } else {
                "/api/v1/agents"
            };
            Mock::given(path(route))
                .respond_with(ResponseTemplate::new(status).set_body_json(body))
                .with_priority(1)
                .mount(&t.server)
                .await;
            let id = if status == 200 {
                let id = Box::pin(t.start()).await;
                t.tick(&id).await;
                id
            } else {
                Box::pin(t.submit_existing()).await
            };
            let h = t.rows().find_one(doc! {"_id":&id}).await.unwrap().unwrap();
            let v = progress(&t.state, &h).await.unwrap();
            assert_eq!(v["status"], "failed");
            assert_eq!(v["agent_id"], "writer");
            assert_eq!(v["check_first"], true);
            assert_eq!(v["permission"], "none");
            let (run, c) = parts(&h).unwrap();
            assert!(run.steps[1].result.is_none());
            assert!(c.agent.is_none());
            assert!(c.spent.is_none());
            t.assert_no_permission();
        }
    }
}

fn assert_deleted(v: &Value) {
    assert_eq!(v["status"], "failed");
    assert_eq!(v["reason"], AGENT_DELETED);
    assert_eq!(v["agent_id"], "writer");
    assert_eq!(v["permission"], "none");
    assert_eq!(v["check_first"], true);
    assert!(v["action"].is_null());
    assert!(v["poll_after_seconds"].is_null());
}

#[tokio::test]
async fn deletion_at_receipt_or_before_permission_ends_setup() {
    for status in ["deleting", "deleted"] {
        for after_receipt in [false, true] {
            let t = Box::pin(Case::new()).await;
            let id = Box::pin(t.start()).await;
            if after_receipt {
                t.receipt(&id).await;
            }
            t.remote.lock().unwrap().agent_status = Some(status);
            assert_deleted(&t.tick(&id).await);
            t.assert_no_permission();
        }
    }
}

#[tokio::test]
async fn deleted_without_parent_ends_a_new_sandbox_job_before_registration() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.new_box()).await;
    let agent = json!({"id":"writer","owner_id":t.p.user.to_string(),"status":"deleted"});
    Mock::given(path("/api/v1/agents/writer"))
        .respond_with(ResponseTemplate::new(200).set_body_json(agent))
        .with_priority(1)
        .mount(&t.server)
        .await;
    assert_deleted(&t.tick(&id).await);
    t.assert_no_permission();
}

#[tokio::test]
async fn deletion_while_opening_or_accepting_review_closes_the_job() {
    for status in ["deleting", "deleted"] {
        for accepting in [false, true] {
            let t = Box::pin(Case::new()).await;
            let id = Box::pin(t.start()).await;
            t.receipt(&id).await;
            let h = t
                .leased(&id, doc! {"approved_at":apply::later(-1801)})
                .await;
            Box::pin(drive(&t.state, &h)).await.unwrap();
            assert_eq!(t.settled(&id).await["reason"], "permission_expired");
            let accept = if accepting {
                let view = Box::pin(review(&t.state, t.p, &id, None)).await.unwrap();
                Some(
                    serde_json::from_value(json!({"review":view["review"],"duration_days":7}))
                        .unwrap(),
                )
            } else {
                None
            };
            t.remote.lock().unwrap().agent_status = Some(status);
            assert_eq!(
                Box::pin(review(&t.state, t.p, &id, accept)).await,
                Err(Error::Reason(StatusCode::CONFLICT, AGENT_DELETED))
            );
            assert_deleted(&get(&t.state, t.p, &id, false).await.unwrap());
            t.assert_no_permission();
        }
    }
}

#[tokio::test]
async fn credential_refusals_wait_and_retry_identical_creation() {
    for (status, mut body) in [
        (409, json!({"code":SIGN_IN})),
        (409, json!({"error":SIGN_IN})),
        (
            422,
            json!({"code":"connection_required","services":["cma-credentials"]}),
        ),
    ] {
        body["login_url"] = json!("https://untrusted.invalid/login");
        for placement in ["existing", "new", "covered"] {
            let mut t = Box::pin(Case::new()).await;
            if placement == "covered" {
                t.state.config.cma_creation_outcome_epoch = Some("e".repeat(32));
            }
            Mock::given(path("/api/v1/agents"))
                .respond_with(ResponseTemplate::new(status).set_body_json(body.clone()))
                .with_priority(1)
                .up_to_n_times(1)
                .mount(&t.server)
                .await;
            let id = if placement == "existing" {
                Box::pin(t.submit_existing()).await
            } else {
                Box::pin(t.new_box()).await
            };
            let wait = get(&t.state, t.p, &id, false).await.unwrap();
            assert_eq!(wait["status"], "waiting", "{status} {placement}");
            assert_eq!(wait["action"], "sign_in");
            assert_eq!(wait["reason"], SIGN_IN);
            assert_eq!(wait["login_url"], format!("{}/auth/login", t.server.uri()));
            assert!(wait["poll_after_seconds"].as_u64().is_some_and(|n| n > 0));
            assert_eq!(wait["can_cancel"], true);
            assert_eq!(wait["check_first"], false);
            t.assert_no_permission();
            let sent = t.tick(&id).await;
            assert_eq!(sent["status"], "running");
            assert!(sent["action"].is_null());
            assert!(sent["login_url"].is_null());
            assert_eq!(sent["started_at"], wait["started_at"]);
            let requests = t.server.received_requests().await.unwrap();
            let posts: Vec<_> = requests
                .iter()
                .filter(|r| r.url.path() == "/api/v1/agents")
                .collect();
            assert_eq!(posts.len(), 2, "{status} {placement}");
            assert!(posts[0].headers["idempotency-key"] == posts[1].headers["idempotency-key"]);
            assert!(posts[0].body == posts[1].body);
            let h = t.rows().find_one(doc! {"_id":&id}).await.unwrap().unwrap();
            let (_, c) = parts(&h).unwrap();
            assert_eq!(c.operation.as_deref(), Some("job"));
            assert!(!c.credential_retry);
        }
    }
}

#[tokio::test]
async fn legacy_sign_in_after_a_lost_reply_keeps_the_original_request() {
    let t = Box::pin(Case::new()).await;
    t.remote.lock().unwrap().lose_creation = true;
    let id = Box::pin(t.new_box()).await;
    Mock::given(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({"error":SIGN_IN})))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&t.server)
        .await;
    let wait = t.tick(&id).await;
    assert_eq!(wait["action"], "sign_in");
    assert_eq!(wait["check_first"], true);
    let sent = t.tick(&id).await;
    assert_eq!(sent["status"], "running");
    assert!(sent["action"].is_null());
    let remote = t.remote.lock().unwrap();
    // The one-shot 409 above sits between the two calls handled by Remote.
    assert_eq!(remote.creations.len(), 2);
    assert!(remote.creations[0] == remote.creations[1]);
    assert_eq!(remote.created.len(), 1);
    assert_eq!(remote.grant_calls, 0);
}

#[tokio::test]
async fn another_connection_is_not_a_cma_sign_in() {
    let t = Box::pin(Case::new()).await;
    Mock::given(path("/api/v1/agents"))
        .respond_with(
            ResponseTemplate::new(422)
                .set_body_json(json!({"code":"connection_required","services":["other"]})),
        )
        .with_priority(1)
        .mount(&t.server)
        .await;
    let id = Box::pin(t.submit_existing()).await;
    let view = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(view["status"], "failed");
    assert_eq!(view["reason"], "cma_refused");
    assert!(view["login_url"].is_null());
    t.assert_no_permission();
}

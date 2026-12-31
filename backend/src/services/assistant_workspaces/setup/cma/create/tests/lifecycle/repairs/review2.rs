use super::*;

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
        for (outcome, agent_status, final_start) in [
            ("failed", "failed", true),
            ("failed", "deleting", true),
            ("failed", "deleted", true),
            ("failed", "starting", false),
            ("failed", "stopped", false),
            ("failed", "ready", false),
            ("failed", "unavailable", false),
            ("failed", "missing", false),
            ("cancelled", "failed", false),
        ] {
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
            let agent = match agent_status {
                "unavailable" => ResponseTemplate::new(503),
                "missing" => ResponseTemplate::new(404),
                _ => ResponseTemplate::new(200).set_body_json(json!({
                    "id":"writer","owner_id":t.p.user.to_string(),"status":agent_status,
                    "workspace":{"id":"tools"},"sandbox":{"id":"box"}
                })),
            };
            Mock::given(path("/api/v1/agents/writer"))
                .respond_with(agent)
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
            let reason = if final_start {
                "cma_agent_start_failed"
            } else if status == 429 {
                LIMIT
            } else {
                "cma_creation_failed"
            };
            assert_eq!(v["reason"], reason, "{status} {outcome} {agent_status}");
            let requests = t.server.received_requests().await.unwrap();
            let reads = requests
                .iter()
                .filter(|r| r.method.as_str() == "GET" && r.url.path() == "/api/v1/agents/writer")
                .count();
            assert_eq!(reads, usize::from(outcome == "failed"));
            assert_eq!(v["step"], "cma_agent");
            assert!(v["poll_after_seconds"].is_null());
            assert!(v["registration_id"].is_null());
            assert_eq!(v["check_first"], true);
            assert_eq!(v["permission"], "none");
            let (run, c) = parts(&h).unwrap();
            assert!(run.complete && run.steps[1].retry.is_none());
            assert!(run.steps[1].result.is_none());
            assert!(c.agent.is_none());
            assert!(c.spent.is_none());
            t.assert_no_permission();
        }
    }
}

#[tokio::test]
async fn an_expired_agent_check_deadline_keeps_the_operation_failure() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    Mock::given(path("/api/v1/agent-lifecycle/job"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":"job","status":"failed","agent_id":"writer","failure":{"code":LIMIT}
        })))
        .with_priority(1)
        .mount(&t.server)
        .await;
    t.remote.lock().unwrap().agent_status = Some("failed");
    let h = t.leased(&id, doc! {}).await;
    let (_, payload) = store::open(&t.state, &h, 1).await.unwrap();
    let form = serde_json::from_value(payload["form"].clone()).unwrap();
    let mut set = Document::new();
    let result = Box::pin(worker::create(
        &t.state,
        t.p,
        &h,
        &form,
        &payload,
        tokio::time::Instant::now(),
        &mut set,
    ))
    .await;
    assert_eq!(result, Err(Error::Reason(StatusCode::CONFLICT, LIMIT)));
    assert_eq!(set.get_str("cma.failed_agent").unwrap(), "writer");
    t.assert_no_permission();
}

#[tokio::test]
async fn an_unverified_agent_cannot_confirm_a_failed_start() {
    for mismatch in [
        "id",
        "owner_id",
        "workspace",
        "sandbox",
        "receipt",
        "journal",
    ] {
        let t = Box::pin(Case::new()).await;
        let id = if mismatch == "journal" {
            let id = Box::pin(t.new_box()).await;
            let row = t.creation_row(&id).await;
            t.state
                .db
                .collection::<AssistantCmaCreation>(assistant_cma_creation::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":row.id},
                    doc! {"$set":{"cma_sandbox_id":"other"}},
                )
                .await
                .unwrap();
            id
        } else {
            Box::pin(t.start()).await
        };
        let mut operation = json!({"id":"job","status":"failed","agent_id":"writer"});
        let mut agent = json!({"id":"writer","owner_id":t.p.user.to_string(),"status":"failed",
            "workspace":{"id":"tools"},"sandbox":{"id":"box"}});
        match mismatch {
            "journal" => {}
            "receipt" => operation["sandbox_id"] = json!("other"),
            "workspace" | "sandbox" => agent[mismatch]["id"] = json!("other"),
            _ => agent[mismatch] = json!("other"),
        }
        for (route, body) in [
            ("/api/v1/agent-lifecycle/job", operation),
            ("/api/v1/agents/writer", agent),
        ] {
            Mock::given(path(route))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .with_priority(1)
                .mount(&t.server)
                .await;
        }
        let v = t.tick(&id).await;
        assert_eq!(v["status"], "failed");
        assert_eq!(v["reason"], "cma_creation_failed", "{mismatch}");
        assert_eq!(v["check_first"], true);
        assert_eq!(v["agent_id"], "writer");
        t.assert_no_permission();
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
    for placement in ["existing", "new", "covered"] {
        for (status, mut body) in [
            (409, json!({"code":SIGN_IN})),
            (409, json!({"error":SIGN_IN})),
            (422, connection_required(placement == "existing")),
        ] {
            body["login_url"] = json!("https://untrusted.invalid/login");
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
    let mut body = connection_required(true);
    body["services"] = json!(["other"]);
    Mock::given(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(422).set_body_json(body))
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

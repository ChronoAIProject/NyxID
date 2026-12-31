use super::*;

impl Case {
    pub(super) async fn refuse_credentials(&self, status: u16, existing: bool, times: u64) {
        let body = match status {
            409 => json!({"error":SIGN_IN}),
            422 => connection_required(existing),
            _ => unreachable!(),
        };
        Mock::given(path("/api/v1/agents"))
            .respond_with(ResponseTemplate::new(status).set_body_json(body))
            .with_priority(1)
            .up_to_n_times(times)
            .mount(&self.server)
            .await;
    }

    async fn submit_at(&self, existing: bool) -> String {
        if existing {
            Box::pin(self.submit_existing()).await
        } else {
            Box::pin(self.new_box()).await
        }
    }

    pub(super) async fn agent_posts(&self) -> Vec<Request> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() == "POST" && r.url.path() == "/api/v1/agents")
            .collect()
    }

    async fn cancel_wait(&self, id: &str) -> Value {
        let wait = Box::pin(get(&self.state, self.p, id, false)).await.unwrap();
        assert_eq!(wait["status"], "waiting");
        assert_eq!(wait["action"], "sign_in");
        assert_eq!(wait["can_cancel"], true);
        let v = Box::pin(get(&self.state, self.p, id, true)).await.unwrap();
        assert_eq!(v["status"], "cancelled");
        assert!(v["action"].is_null());
        assert!(v["poll_after_seconds"].is_null());
        self.assert_no_permission();
        v
    }
}

#[tokio::test]
async fn cancel_after_credential_refusal_allows_a_new_confirmation() {
    for status in [422, 409] {
        for existing in [false, true] {
            let t = Box::pin(Case::new()).await;
            t.refuse_credentials(status, existing, 1).await;
            let id = t.submit_at(existing).await;
            assert_eq!(t.initial().await["slot"]["used"], 0);
            let stopped = t.cancel_wait(&id).await;
            assert!(stopped["reason"].is_null());
            assert_eq!(stopped["check_first"], false);
            assert!(stopped["slot_reason"].is_null());
            assert_eq!(t.initial().await["slot"]["used"], 0);

            let next = t.submit_at(existing).await;
            assert_ne!(next, id);
            let posts = t.agent_posts().await;
            assert_eq!(posts.len(), 2);
            assert!(posts[0].headers["idempotency-key"] != posts[1].headers["idempotency-key"]);
            assert!(posts[0].body == posts[1].body);
            t.tick(&next).await;
            assert_eq!(t.settled(&next).await["status"], "ready");
            let remote = t.remote.lock().unwrap();
            assert_eq!(remote.created.len(), 1);
            assert_eq!(remote.grant_calls, 1);
        }
    }
}

#[tokio::test]
async fn cancel_after_lost_reply_then_credential_refusal_stays_uncertain() {
    for status in [422, 409] {
        for existing in [false, true] {
            let t = Box::pin(Case::new()).await;
            t.remote.lock().unwrap().lose_creation = true;
            let id = t.submit_at(existing).await;
            t.refuse_credentials(status, existing, 1).await;
            assert_eq!(t.tick(&id).await["check_first"], true);
            let stopped = t.cancel_wait(&id).await;
            assert_eq!(stopped["reason"], "creation_cancellation_unavailable");
            assert_eq!(stopped["check_first"], true);
            if !existing && status == 422 {
                assert_eq!(stopped["slot_reason"], HELD);
                assert_eq!(t.initial().await["slot"]["used"], 1);
            }
            let posts = t.agent_posts().await;
            assert_eq!(posts.len(), 2);
            assert!(posts[0].headers["idempotency-key"] == posts[1].headers["idempotency-key"]);
            assert!(posts[0].body == posts[1].body);
        }
    }
}

#[tokio::test]
async fn cancel_rereads_the_credential_flag_after_a_retry_loses_its_reply() {
    let t = Box::pin(Case::new()).await;
    t.refuse_credentials(422, false, 1).await;
    let id = Box::pin(t.new_box()).await;
    let before = t.leased(&id, doc! {}).await;
    assert!(parts(&before).unwrap().1.credential_retry);
    // Dispatch wins after the owner reads the wait and before stop commits.
    t.remote.lock().unwrap().lose_creation = true;
    Box::pin(drive(&t.state, &before)).await.unwrap();
    assert_eq!(t.agent_posts().await.len(), 2);
    Box::pin(worker::cancel(&t.state, t.p, &before))
        .await
        .unwrap();
    let stopped = t.settled(&id).await;
    assert_eq!(stopped["status"], "cancelled");
    assert_eq!(stopped["reason"], "creation_cancellation_unavailable");
    assert_eq!(stopped["check_first"], true);
    assert_eq!(stopped["slot_reason"], HELD);
    t.assert_no_permission();
}

#[tokio::test]
async fn expired_credential_wait_leaves_the_place_free() {
    let t = Box::pin(Case::new()).await;
    t.refuse_credentials(422, false, 1).await;
    let id = Box::pin(t.new_box()).await;
    assert_eq!(t.settled(&id).await["action"], "sign_in");
    let expired = t
        .leased(&id, doc! {"created_at":apply::later(-86401)})
        .await;
    Box::pin(drive(&t.state, &expired)).await.unwrap();
    let v = t.settled(&id).await;
    assert_eq!(v["reason"], "expired");
    assert!(v["slot_reason"].is_null());
    assert_eq!(t.initial().await["slot"]["used"], 0);
    assert_eq!(t.agent_posts().await.len(), 1);
    t.assert_no_permission();
}

#[tokio::test]
async fn repeated_credential_refusals_reopen_the_same_creation_twice() {
    let t = Box::pin(Case::new()).await;
    t.refuse_credentials(422, false, 2).await;
    let id = Box::pin(t.new_box()).await;
    assert_eq!(t.settled(&id).await["action"], "sign_in");
    assert_eq!(t.initial().await["slot"]["used"], 0);
    assert_eq!(t.tick(&id).await["action"], "sign_in");
    assert_eq!(t.initial().await["slot"]["used"], 0);
    assert_eq!(t.tick(&id).await["status"], "running");
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["status"], "ready");
    let posts = t.agent_posts().await;
    assert_eq!(posts.len(), 3);
    for post in &posts[1..] {
        assert!(post.headers["idempotency-key"] == posts[0].headers["idempotency-key"]);
        assert!(post.body == posts[0].body);
    }
    assert_eq!(t.remote.lock().unwrap().created.len(), 1);
}

#[tokio::test]
async fn occupied_place_during_sign_in_delays_the_original_job_without_a_send() {
    let t = Box::pin(Case::new()).await;
    t.refuse_credentials(422, false, 1).await;
    let first = Box::pin(t.new_box()).await;
    assert_eq!(t.settled(&first).await["action"], "sign_in");
    let other = Box::pin(t.new_box()).await;
    assert_ne!(first, other);
    assert_eq!(t.initial().await["slot"]["used"], 1);
    let blocked = t.tick(&first).await;
    assert_eq!(blocked["status"], "running");
    assert!(blocked["poll_after_seconds"].as_u64().is_some());
    t.tick(&other).await;
    assert_eq!(t.settled(&other).await["status"], "ready");
    assert_eq!(t.tick(&first).await["status"], "running");
    assert_eq!(t.agent_posts().await.len(), 2);
    assert_eq!(t.remote.lock().unwrap().created.len(), 1);
}

#[tokio::test]
async fn covered_cancel_waits_for_proof_of_absence() {
    let mut t = Box::pin(Case::new()).await;
    t.state.config.cma_creation_outcome_epoch = Some("e".repeat(32));
    t.refuse_credentials(422, false, 1).await;
    let id = Box::pin(t.new_box()).await;
    let row = t
        .state
        .db
        .collection::<AssistantCmaCreation>(assistant_cma_creation::COLLECTION_NAME)
        .find_one(doc! {"user_id":t.p.user.to_string()})
        .await
        .unwrap()
        .unwrap();
    assert!(row.covered_key.is_some());
    let catalog = t
        .state
        .db
        .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&row.cma_service_id})
        .await
        .unwrap()
        .unwrap();
    let deployment = creation_outcome::fixture_deployment(&row, &catalog);
    let lookup = |result| {
        let body = creation_outcome::fixture_response(&row, &deployment, result);
        Mock::given(path("/api/v1/sandbox-creation-outcomes/lookup"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .with_priority(1)
            .up_to_n_times(1)
    };
    lookup(json!({"kind":"in_progress"})).mount(&t.server).await;
    let stopped = t.cancel_wait(&id).await;
    assert_eq!(stopped["slot_reason"], HELD);
    assert_eq!(stopped["reason"], "creation_cancellation_unavailable");
    assert_eq!(stopped["check_first"], true);
    assert_eq!(t.initial().await["slot"]["used"], 1);

    // The unlinked lease can expire before CMA publishes the terminal proof.
    lookup(json!({"kind":"unknown","reason":"recovery_required"}))
        .mount(&t.server)
        .await;
    let pending = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
    assert_eq!(pending["slot_reason"], HELD);
    assert_eq!(pending["check_first"], true);
    lookup(json!({"kind":"refused","code":"creation_expired","proof_id":"a".repeat(64)}))
        .mount(&t.server)
        .await;
    let settled = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
    assert!(settled["reason"].is_null());
    assert!(settled["slot_reason"].is_null());
    assert_eq!(settled["check_first"], false);
    assert_eq!(t.initial().await["slot"]["used"], 0);
    assert_eq!(t.agent_posts().await.len(), 1);
}

use super::*;
use crate::services::{
    assistant_cma_admission::CmaDispatchPermit,
    assistant_cma_gateway::{CatalogCmaGateway, workspace::Links},
    assistant_cma_reservation_recovery::recover_one,
    service_dispatch_guard::ServiceDispatchGuard,
};

async fn before_reservation(t: &Case, retry: bool) -> Proposal {
    if retry {
        t.refuse_credentials(422, false, 1).await;
        let id = Box::pin(t.new_box()).await;
        return t.leased(&id, doc! {}).await;
    }
    let view = t.initial().await;
    let mut body = form();
    body["parent"] = view["choices"][0]["parent"].clone();
    body["review"] = view["choices"][0]["review"].clone();
    // Take the lease between durable confirmation and the automatic kick.
    let (accepted, job, _) = Box::pin(record_confirmation(
        &t.state,
        t.p,
        &Uuid::new_v4().to_string(),
        serde_json::from_value(body).unwrap(),
    ))
    .await
    .unwrap();
    assert!(accepted);
    t.leased(&job.id, doc! {"creation.steps.0.result":WS}).await
}

#[tokio::test]
async fn cancellation_fences_a_late_reservation_and_reacquisition() {
    for (covered, retry) in [(false, false), (true, false), (false, true)] {
        let mut t = Box::pin(Case::new()).await;
        if covered {
            t.state.config.cma_creation_outcome_epoch = Some("e".repeat(32));
        }
        let h = Box::pin(before_reservation(&t, retry)).await;
        let (run, c) = parts(&h).unwrap();
        assert_eq!(c.credential_retry, retry);
        assert_eq!(run.steps[1].attempted_at.is_some(), retry);
        let ticket = Ticket::lease(&h, run, 1, t.p);
        let (_, payload) = store::open(&t.state, &h, 1).await.unwrap();
        let wire = payload["wire"].as_str().unwrap();
        let links = Links::setup(&t.state, &Session(t.p)).await.unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let late = async {
            stopped.await.unwrap();
            assert!(
                Box::pin(links.submit(&run.steps[1].key, wire, &ticket))
                    .await
                    .is_err()
            );
        };
        let cancel = async {
            let v = Box::pin(get(&t.state, t.p, &h.id, true)).await.unwrap();
            assert_eq!(v["status"], "cancelled");
            assert_eq!(v["check_first"], false);
            stop.send(()).unwrap();
        };
        tokio::join!(late, cancel);
        assert_eq!(t.agent_posts().await.len(), usize::from(retry));
        assert_eq!(t.initial().await["slot"]["used"], 0);
        let journal = t
            .state
            .db
            .collection::<AssistantCmaCreation>(assistant_cma_creation::COLLECTION_NAME)
            .find_one(doc! {"user_id":&h.user_id,"idempotency_key":&run.steps[1].key})
            .await
            .unwrap();
        assert_eq!(journal.is_some(), retry);
        if let Some(row) = journal {
            assert_eq!(row.submission_state, "confirmed_not_created");
            assert_eq!(row.submission_generation, 0);
        }
        t.assert_no_permission();
    }
}

async fn reserve(t: &Case, h: &Proposal) -> (CmaDispatchPermit, reqwest::Request) {
    use crate::services::{
        assistant_cma_admission::admit, assistant_cma_gateway::CmaGateway, proxy_service,
        service_dispatch_registry::Personal,
    };
    let (run, _) = parts(h).unwrap();
    let ticket = Ticket::lease(h, run, 1, t.p);
    let (_, payload) = store::open(&t.state, h, 1).await.unwrap();
    let links = Links::setup(&t.state, &Session(t.p)).await.unwrap();
    let service = links.gateway.service_id(&h.user_id).await.unwrap();
    let state = &t.state;
    let config = &state.config;
    let policy = crate::mw::rate_limit::PlatformUserRateLimitPolicy::new(
        config.platform_service_rate_limit_per_second,
        config.platform_service_rate_limit_burst,
    );
    let target = proxy_service::resolve_proxy_target(
        &state.db,
        &state.encryption_keys,
        &h.user_id,
        &service,
        policy,
    )
    .await
    .unwrap();
    let headers = [
        ("Idempotency-Key".into(), run.steps[1].key.clone()),
        ("Content-Type".into(), "application/json".into()),
    ];
    let permit = Box::pin(admit(
        &state.db,
        &state.encryption_keys,
        &state.jwt_keys,
        config,
        &h.user_id,
        Personal::Setup(&links.gateway, &ticket),
        &target,
        "POST",
        "/api/v1/agents",
        None,
        payload["wire"].as_str().unwrap().as_bytes(),
        &headers,
        false,
    ))
    .await
    .unwrap();
    let request = reqwest::Client::new()
        .post(format!("{}/api/v1/agents", t.server.uri()))
        .header("Idempotency-Key", run.steps[1].key.as_str())
        .header("Content-Type", "application/json")
        .body(payload["wire"].as_str().unwrap().to_owned())
        .build()
        .unwrap();
    (permit, request)
}

#[tokio::test]
async fn stop_after_reservation_withdraws_exactly_the_undispatched_generation() {
    for retry in [false, true] {
        let t = Box::pin(Case::new()).await;
        let h = Box::pin(before_reservation(&t, retry)).await;
        let (run, _) = parts(&h).unwrap();
        let state = &t.state;
        let _reserved = Box::pin(reserve(&t, &h)).await;
        let leased = load(state, t.p, &h.id).await.unwrap();
        let (reserved, c) = parts(&leased).unwrap();
        assert_eq!(reserved.steps[1].attempted_at, run.steps[1].attempted_at);
        assert_eq!(c.credential_retry, retry);
        let journal = state
            .db
            .collection::<AssistantCmaCreation>(assistant_cma_creation::COLLECTION_NAME);
        let key = doc! {"user_id":&h.user_id,"idempotency_key":&run.steps[1].key};
        let pending = journal.find_one(key.clone()).await.unwrap().unwrap();
        assert_eq!(c.sandbox_generation, Some(pending.sandbox_generation));
        assert_eq!(pending.submission_generation, i64::from(retry));
        assert!(pending.first_dispatched_at.is_none());
        assert!(!pending.credential_refusal);
        assert_eq!(pending.submission_state, "pending");
        let v = Box::pin(get(state, t.p, &h.id, true)).await.unwrap();
        assert_eq!(v["status"], "cancelled");
        assert_eq!(v["check_first"], false);
        let withdrawn = journal.find_one(key).await.unwrap().unwrap();
        assert_eq!(withdrawn.sandbox_generation, pending.sandbox_generation);
        assert_eq!(withdrawn.submission_state, "confirmed_not_created");
        assert_eq!(t.initial().await["slot"]["used"], 0);
        assert_eq!(t.agent_posts().await.len(), usize::from(retry));
        t.assert_no_permission();
    }
}

impl Case {
    pub(super) async fn creation_row(&self, id: &str) -> AssistantCmaCreation {
        let h = load(&self.state, self.p, id).await.unwrap();
        let key = &parts(&h).unwrap().0.steps[1].key;
        self.state
            .db
            .collection::<AssistantCmaCreation>(assistant_cma_creation::COLLECTION_NAME)
            .find_one(doc! {"user_id":&h.user_id,"idempotency_key":key})
            .await
            .unwrap()
            .unwrap()
    }

    pub(super) async fn recover(
        &self,
        row: &AssistantCmaCreation,
    ) -> crate::errors::AppResult<&'static str> {
        let db = &self.state.db;
        let gateway = CatalogCmaGateway::for_service(&self.state, &row.cma_service_id);
        let parent = sandboxes::get_owned(db, &row.user_id, &row.sandbox_ref_id)
            .await
            .unwrap();
        self.remote.lock().unwrap().background_recovery = true;
        let result = Box::pin(recover_one(db, &gateway, &parent)).await;
        self.remote.lock().unwrap().background_recovery = false;
        result
    }

    async fn check_cancelled_agent(&self, id: &str) {
        let calls = self.server.received_requests().await.unwrap().len();
        let v = Box::pin(get(&self.state, self.p, id, false)).await.unwrap();
        assert_eq!(v["status"], "cancelled");
        assert_eq!(v["check_first"], true);
        assert_eq!(v["agent_id"], "writer");
        assert_eq!(v["permission"], "none");
        let q = serde_json::from_value(json!({"workspace":WS})).unwrap();
        let history = Box::pin(jobs(&self.state, self.p, q)).await.unwrap();
        assert_eq!(history["jobs"][0]["job"], id);
        assert_eq!(history["jobs"][0]["check_first"], true);
        assert_eq!(self.server.received_requests().await.unwrap().len(), calls);
        let h = load(&self.state, self.p, id).await.unwrap();
        let (run, c) = parts(&h).unwrap();
        assert!(run.steps[1].result.is_none() && c.agent.is_none() && c.spent.is_none());
        assert_eq!(self.agent_posts().await.len(), 1);
        self.assert_no_permission();
    }

    async fn refusal_count(&self, status: i32) -> u64 {
        self.state
            .db
            .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {"event_type":"cma_sandbox_creation_refused",
            "event_data.owner_id":self.p.user.to_string(),"event_data.upstream_status":status})
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn cancelled_after_202_keeps_the_agent_found_by_background_recovery() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.new_box()).await;
    let row = t.creation_row(&id).await;
    assert_eq!(row.operation_id.as_deref(), Some("job"));
    let cancelled = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
    assert_eq!(cancelled["slot_reason"], HELD);
    assert!(cancelled["reason"].is_null());
    assert_eq!(t.recover(&row).await.unwrap(), "creation_confirmed");
    let saved = t.creation_row(&id).await;
    assert_eq!(saved.cma_sandbox_id.as_deref(), Some("box"));
    assert_eq!(saved.cma_agent_id.as_deref(), Some("writer"));
    let v = Box::pin(get(&t.state, t.p, &id, false)).await.unwrap();
    assert!(v["slot_reason"].is_null());
    t.check_cancelled_agent(&id).await;

    // A mismatched journal cannot supply an ID. The bound slot under the
    // job's own key still rules out offering another creation.
    t.state
        .db
        .collection::<AssistantCmaCreation>(assistant_cma_creation::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&row.id},
            doc! {"$set":{"request_hash":"different"}},
        )
        .await
        .unwrap();
    let v = Box::pin(get(&t.state, t.p, &id, false)).await.unwrap();
    assert!(v["agent_id"].is_null());
    assert!(v["slot_reason"].is_null());
    assert_eq!(v["check_first"], true);
}

#[tokio::test]
async fn agent_in_cancel_reply_is_display_only_even_without_a_sandbox_journal() {
    for existing in [true, false] {
        let t = Box::pin(Case::new()).await;
        let id = if existing {
            Box::pin(t.submit_existing()).await
        } else {
            Box::pin(t.new_box()).await
        };
        Mock::given(path("/api/v1/agent-lifecycle/job/cancel"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id":"job","status":"failed","agent_id":"writer"})),
            )
            .with_priority(1)
            .mount(&t.server)
            .await;
        let v = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
        assert_eq!(v["check_first"], true);
        assert_eq!(v["agent_id"], "writer");
        t.check_cancelled_agent(&id).await;
    }
}

#[tokio::test]
async fn invalid_cancel_replies_neither_identify_an_agent_nor_prove_absence() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.submit_existing()).await;
    for reply in [
        json!({"id":"other","status":"failed","agent_id":"writer"}),
        json!({"id":"job","status":"failed","agent_id":"bad/id"}),
        json!({"id":"job","status":"failed","sandbox_id":"box"}),
    ] {
        Mock::given(path("/api/v1/agent-lifecycle/job/cancel"))
            .respond_with(ResponseTemplate::new(200).set_body_json(reply))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&t.server)
            .await;
        let v = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
        assert_eq!(v["reason"], "creation_cancellation_unavailable");
        assert_eq!(v["check_first"], true);
        assert!(v["agent_id"].is_null());
    }
    t.assert_no_permission();
}

#[tokio::test]
async fn withdrawing_a_retry_after_lost_reply_and_409_does_not_prove_absence() {
    let t = Box::pin(Case::new()).await;
    t.remote.lock().unwrap().lose_creation = true;
    let id = Box::pin(t.new_box()).await;
    t.refuse_credentials(409, false, 1).await;
    assert_eq!(t.tick(&id).await["action"], "sign_in");
    let h = t.leased(&id, doc! {}).await;
    assert!(!parts(&h).unwrap().1.credential_retry);
    let _reserved = Box::pin(reserve(&t, &h)).await;
    let pending = t.creation_row(&id).await;
    assert!(pending.first_dispatched_at.is_none());
    assert_eq!(pending.submission_generation, 1);
    let v = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
    assert_eq!(v["reason"], "creation_cancellation_unavailable");
    assert_eq!(v["check_first"], true);
    assert_eq!(t.initial().await["slot"]["used"], 0);
    assert_eq!(t.agent_posts().await.len(), 2);
    t.assert_no_permission();
}

#[tokio::test]
async fn exact_422_observed_after_stop_only_resolves_known_attempts() {
    for (lost, retry) in [(false, false), (false, true), (true, true)] {
        let t = Box::pin(Case::new()).await;
        let h = if lost {
            t.remote.lock().unwrap().lose_creation = true;
            let id = Box::pin(t.new_box()).await;
            t.refuse_credentials(409, false, 1).await;
            assert_eq!(t.tick(&id).await["action"], "sign_in");
            t.leased(&id, doc! {}).await
        } else {
            Box::pin(before_reservation(&t, retry)).await
        };
        let (permit, mut request) = Box::pin(reserve(&t, &h)).await;
        t.refuse_credentials(422, false, 1).await;
        permit.prepare_request(&mut request).await.unwrap();
        let reply = reqwest::Client::new().execute(request).await.unwrap();
        assert_eq!(reply.status().as_u16(), 422);
        // Delay delivery to the admission observer until Stop has committed.
        let v = Box::pin(get(&t.state, t.p, &h.id, true)).await.unwrap();
        assert_eq!(v["slot_reason"], HELD);
        assert_eq!(v["check_first"], true);
        let _reply = permit.observe_response(reply).await.unwrap();
        let after = Box::pin(get(&t.state, t.p, &h.id, false)).await.unwrap();
        assert!(after["slot_reason"].is_null());
        assert_eq!(after["check_first"], lost);
        assert_eq!(after["reason"].is_null(), !lost);
        let row = t.creation_row(&h.id).await;
        assert!(row.audited_refusals.contains("connection_required"));
        assert_eq!(row.credential_refusal, !lost);
        t.assert_no_permission();
    }
}

#[tokio::test]
async fn refusal_audit_counts_each_kind_once_per_submission_key() {
    let t = Box::pin(Case::new()).await;
    t.refuse_credentials(422, false, 2).await;
    let id = Box::pin(t.new_box()).await;
    assert_eq!(t.refusal_count(422).await, 1);
    assert_eq!(t.tick(&id).await["action"], "sign_in");
    assert_eq!(t.refusal_count(422).await, 1);
    // Switching between the two sign-in problems does not reset either count.
    t.refuse_credentials(409, false, 2).await;
    for _ in 0..2 {
        assert_eq!(t.tick(&id).await["action"], "sign_in");
        assert_eq!(t.refusal_count(409).await, 1);
    }
    t.refuse_credentials(422, false, 1).await;
    assert_eq!(t.tick(&id).await["action"], "sign_in");
    assert_eq!(t.refusal_count(422).await, 1);
    let stopped = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
    assert_eq!(stopped["status"], "cancelled");
    assert_eq!(stopped["check_first"], false);
    t.refuse_credentials(422, false, 1).await;
    let second = Box::pin(t.new_box()).await;
    assert_ne!(id, second);
    assert_eq!(t.refusal_count(422).await, 2);
    // Same HTTP status, different CMA problem.
    Mock::given(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "status":422,"code":"invalid_json",
            "type":"https://spec.chrono-ai.fun/cma/1.0/problems/invalid_json"
        })))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&t.server)
        .await;
    assert_eq!(t.tick(&second).await["reason"], "cma_refused");
    assert_eq!(t.refusal_count(422).await, 3);
    t.refuse_credentials(422, false, 1).await;
    let next = Box::pin(t.new_box()).await;
    assert_ne!(second, next);
    assert_eq!(t.refusal_count(422).await, 4);
    t.remote.lock().unwrap().limit = true;
    assert_eq!(t.tick(&next).await["reason"], LIMIT);
    assert_eq!(t.refusal_count(429).await, 1);
    assert_eq!(t.agent_posts().await.len(), 9);
    assert_eq!(t.initial().await["slot"]["used"], 0);
    t.assert_no_permission();
}

use super::*;
use crate::services::assistant_cma_gateway::workspace::Links;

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
    let (accepted, job) = Box::pin(record_confirmation(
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

#[tokio::test]
async fn stop_after_reservation_withdraws_exactly_the_undispatched_generation() {
    use crate::services::{
        assistant_cma_admission::admit, assistant_cma_gateway::CmaGateway, proxy_service,
        service_dispatch_registry::Personal,
    };
    for retry in [false, true] {
        let t = Box::pin(Case::new()).await;
        let h = Box::pin(before_reservation(&t, retry)).await;
        let (run, _) = parts(&h).unwrap();
        let ticket = Ticket::lease(&h, run, 1, t.p);
        let (_, payload) = store::open(&t.state, &h, 1).await.unwrap();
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
        let _permit = Box::pin(admit(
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

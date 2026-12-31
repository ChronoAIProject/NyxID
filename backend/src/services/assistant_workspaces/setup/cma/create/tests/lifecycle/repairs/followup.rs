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
    // Suppress only the automatic kick. The test takes the actual lease below.
    let mut state = t.state.clone();
    state.shutdown = Default::default();
    let _ = state.shutdown.begin_drain();
    let (accepted, job) = Box::pin(confirm(
        &state,
        t.p,
        &Uuid::new_v4().to_string(),
        serde_json::from_value(body).unwrap(),
    ))
    .await
    .unwrap();
    assert!(accepted);
    let id = job["job"].as_str().unwrap();
    t.leased(id, doc! {"creation.steps.0.result":WS}).await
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

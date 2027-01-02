use super::*;
use crate::models::{
    assistant_cma_creation::{self, AssistantCmaCreation},
    downstream_service::{self, DownstreamService},
};
use crate::services::{assistant_cma_admission::creation_outcome, token_service};

fn connection_required(existing: bool) -> Value {
    let target = if existing {
        json!({"type":"workspace","id":"tools"})
    } else {
        json!({"type":"sandbox_profile","profile":{"id":"default","revision":1}})
    };
    json!({
        "type":"https://spec.chrono-ai.fun/cma/1.0/problems/agent-manager-connection-required",
        "status":422,"code":"connection_required","services":["cma-credentials"],
        "connection_target":target
    })
}

impl Case {
    async fn tick(&self, id: &str) -> Value {
        let h = self.leased(id, doc! {}).await;
        Box::pin(drive(&self.state, &h)).await.unwrap();
        get(&self.state, self.p, id, false).await.unwrap()
    }

    async fn initial(&self) -> Value {
        let q = serde_json::from_value(json!({"workspace":WS})).unwrap();
        Box::pin(options(&self.state, self.p, q, false, true))
            .await
            .unwrap()
    }

    async fn new_box(&self) -> String {
        let view = self.initial().await;
        assert_eq!(view["choices"][0]["blocked_by"], json!([]));
        let mut body = form();
        body["parent"] = view["choices"][0]["parent"].clone();
        body["review"] = view["choices"][0]["review"].clone();
        self.confirm_and_wait(body).await
    }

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

    async fn confirm_and_wait(&self, body: Value) -> String {
        let (accepted, v, _) = Box::pin(confirm(
            &self.state,
            self.p,
            &Uuid::new_v4().to_string(),
            serde_json::from_value(body).unwrap(),
        ))
        .await
        .unwrap();
        assert!(accepted);
        let id = v["job"].as_str().unwrap();
        self.wait(id, |h| {
            let (r, c) = parts(h).unwrap();
            r.complete || c.action.is_some() || r.steps[1].retry.is_some()
        })
        .await;
        id.into()
    }

    async fn registration(&self, obstacles: Value, partial: bool) {
        let body = json!({"partial":partial,"items":[{"id":format!("agt_{:026}",1),"runtime_id":RUNTIME,
        "external_id":"share","owner":{"type":"member","id":format!("mem_{:026}",1)},"access":"owner","state":"active","enabled":true,
        "may_start":{"allowed":true,"obstacles":obstacles}}]});
        Mock::given(path(format!("/v1/workspaces/{WS}/agents")))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&self._ws)
            .await;
    }

    fn rename(&self, name: &str) {
        self.remote.lock().unwrap().workspace_name = Some(name.to_owned());
    }
}

#[tokio::test]
async fn agent_read_503_preserves_success_and_one_creation() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    Mock::given(path("/api/v1/agents/writer"))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(1)
        .up_to_n_times(1)
        .mount(&t.server)
        .await;
    let v = t.tick(&id).await;
    assert_eq!(v["agent_id"], "writer");
    assert_eq!(v["status"], "running");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 0);
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["status"], "ready");
    let remote = t.remote.lock().unwrap();
    assert_eq!(remote.created.len(), 1);
    assert_eq!(remote.creations.len(), 1);
}

#[tokio::test]
async fn stored_grant_503_reads_back_once() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    t.receipt(&id).await;
    t.remote.lock().unwrap().grant_unavailable = true;
    t.tick(&id).await;
    let v = t.settled(&id).await;
    assert_ne!(v["status"], "failed");
    if v["status"] != "ready" {
        t.tick(&id).await;
    }
    assert_eq!(t.settled(&id).await["status"], "ready");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
}

#[tokio::test]
async fn offline_is_registered() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    t.registration(json!(["offline"]), false).await;
    t.receipt(&id).await;
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["status"], "ready");
}

#[tokio::test]
async fn partial_registration_waits_and_session_review_preserves_grant() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.start()).await;
    t.registration(json!([]), true).await;
    t.receipt(&id).await;
    t.tick(&id).await;
    let saved = t
        .wait(&id, |h| {
            let (r, _) = parts(h).unwrap();
            r.complete || r.steps[3].retry.is_some()
        })
        .await;
    let (r, c) = parts(&saved).unwrap();
    assert!(!r.complete);
    assert!(c.grant.is_some());
    t.state
        .db
        .collection::<Document>(crate::models::session::COLLECTION_NAME)
        .update_one(
            doc! {"_id":t.p.sid.to_string()},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    let leased = t.leased(&id, doc! {}).await;
    Box::pin(drive(&t.state, &leased)).await.unwrap();
    let session = token_service::create_session(&t.state.db, &t.p.user.to_string(), None, None)
        .await
        .unwrap();
    let p = Person {
        user: t.p.user,
        sid: session.session_id.parse().unwrap(),
    };
    let v = Box::pin(review(&t.state, p, &id, None)).await.unwrap();
    assert_eq!(v["session_only"], true);
    assert!(v["duration_days"].is_null());
    for days in [Some(7), None] {
        let accept =
            serde_json::from_value(json!({"review":v["review"],"duration_days":days})).unwrap();
        let result = Box::pin(review(&t.state, p, &id, Some(accept))).await;
        if days.is_some() {
            assert!(result.is_err());
        } else {
            result.unwrap();
        }
    }
    let done = t.wait(&id, |h| parts(h).unwrap().0.complete).await;
    assert_eq!(progress(&t.state, &done).await.unwrap()["status"], "ready");
    let (_, after) = parts(&done).unwrap();
    assert_eq!(done.approved_at, saved.approved_at);
    assert_eq!(after.spent, c.spent);
    assert_eq!(after.expiry, c.expiry);
    assert_eq!(after.grant, c.grant);
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
}

#[tokio::test]
async fn lost_answer_settles_same_key_before_rename_review() {
    let t = Box::pin(Case::new()).await;
    t.remote.lock().unwrap().lose_creation = true;
    let id = Box::pin(t.start()).await;
    t.rename("Renamed");
    t.tick(&id).await;
    {
        let remote = t.remote.lock().unwrap();
        assert_eq!(remote.creations.len(), 2);
        assert!(remote.creations[0] == remote.creations[1]);
        assert_eq!(remote.created.len(), 1);
    }
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["action"], "review");
    let v = Box::pin(review(&t.state, t.p, &id, None)).await.unwrap();
    assert_eq!(v["workspace_name"], "Renamed");
    let accept = serde_json::from_value(json!({"review":v["review"],"duration_days":7})).unwrap();
    Box::pin(review(&t.state, t.p, &id, Some(accept)))
        .await
        .unwrap();
    assert_eq!(t.settled(&id).await["status"], "ready");
}

#[tokio::test]
async fn covered_failure_releases_slot_immediately() {
    let mut t = Box::pin(Case::new()).await;
    t.state.config.cma_creation_outcome_epoch = Some("e".repeat(32));
    t.remote.lock().unwrap().quota = Some(json!({"used":0,"limit":1,"available":1}));
    let op = "a".repeat(32);
    for (route, status, phase) in [
        ("agents".to_owned(), 202, "queued"),
        (format!("agent-lifecycle/{op}"), 200, "failed"),
    ] {
        Mock::given(path(format!("/api/v1/{route}")))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({"id":op,"status":phase})),
            )
            .with_priority(1)
            .mount(&t.server)
            .await;
    }
    let id = t.new_box().await;
    let row = t
        .state
        .db
        .collection::<AssistantCmaCreation>(assistant_cma_creation::COLLECTION_NAME)
        .find_one(doc! {"operation_id":&op})
        .await
        .unwrap()
        .unwrap();
    let catalog = t
        .state
        .db
        .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .find_one(doc! {"_id":&row.cma_service_id})
        .await
        .unwrap()
        .unwrap();
    let answer = creation_outcome::fixture_response(
        &row,
        &creation_outcome::fixture_deployment(&row, &catalog),
        json!({"kind":"refused","code":"creation_failed","operation_id":op,"proof_id":"a".repeat(64)}),
    );
    Mock::given(path("/api/v1/sandbox-creation-outcomes/lookup"))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer))
        .with_priority(1)
        .mount(&t.server)
        .await;
    assert_eq!(t.tick(&id).await["status"], "failed");
    assert_eq!(t.initial().await["slot"]["used"], 0);
}

#[tokio::test]
async fn unproven_slot_is_visible_after_failure_and_cancel() {
    for cancel in [false, true] {
        let t = Box::pin(Case::new()).await;
        t.remote.lock().unwrap().quota = Some(json!({"used":0,"limit":1,"available":1}));
        let id = t.new_box().await;
        let v = if cancel {
            Box::pin(get(&t.state, t.p, &id, true)).await.unwrap()
        } else {
            Mock::given(path("/api/v1/agent-lifecycle/job"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"id":"job","status":"failed"})),
                )
                .with_priority(1)
                .mount(&t.server)
                .await;
            t.tick(&id).await
        };
        assert_eq!(v["slot_reason"], "cma_sandbox_slot_held");
        assert_eq!(
            t.initial().await["choices"][0]["blocked_by"],
            json!(["cma_sandbox_slot_held"])
        );
    }
}

#[tokio::test]
async fn unreadable_counts_do_not_block_and_limit_refusal_releases() {
    for signed_in in [false, true] {
        for status in [403, 503, 204, 200] {
            let t = Box::pin(Case::new()).await;
            {
                let mut r = t.remote.lock().unwrap();
                r.signed_in = signed_in;
                r.limit = true;
            }
            let response = if status == 200 {
                ResponseTemplate::new(200).set_body_json(json!({"sandboxes":null}))
            } else if status == 204 {
                ResponseTemplate::new(204)
            } else {
                ResponseTemplate::new(status)
                    .set_body_json(json!({"code":"account_quota_requires_owner_session"}))
            };
            Mock::given(path("/api/v1/account/quota"))
                .respond_with(response)
                .with_priority(1)
                .mount(&t.server)
                .await;
            let id = t.new_box().await;
            let v = t.settled(&id).await;
            assert_eq!(v["reason"], LIMIT);
            assert_eq!(v["status"], "failed");
            assert_eq!(t.initial().await["slot"]["used"], 0);
            assert_eq!(t.remote.lock().unwrap().creations.len(), 1);
        }
    }
}

#[tokio::test]
async fn stopped_job_reads_dispatch_again_after_stop() {
    let t = Box::pin(Case::new()).await;
    t.remote.lock().unwrap().lose_creation = true;
    let id = Box::pin(t.start()).await;
    let mut before = t.leased(&id, doc! {}).await;
    // The worker won the dispatch fence between the owner's read and stop.
    before.creation.as_mut().unwrap().steps[1].attempted_at = None;
    worker::cancel(&t.state, t.p, &before).await.unwrap();
    let v = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(v["status"], "cancelled");
    assert_eq!(v["reason"], "creation_cancellation_unavailable");
    assert_eq!(v["check_first"], true);
}

#[tokio::test]
async fn full_sandbox_count_blocks_at_confirm() {
    let t = Box::pin(Case::new()).await;
    let initial = t.initial().await;
    let mut body = form();
    body["parent"] = initial["choices"][0]["parent"].clone();
    body["review"] = initial["choices"][0]["review"].clone();
    t.remote.lock().unwrap().quota = Some(json!({"used":1,"available":0,"limit":1}));
    assert_eq!(
        t.initial().await["choices"][0]["blocked_by"],
        json!([LIMIT])
    );
    let result = Box::pin(confirm(
        &t.state,
        t.p,
        &Uuid::new_v4().to_string(),
        serde_json::from_value(body).unwrap(),
    ))
    .await;
    assert_eq!(result, Err(Error::Reason(StatusCode::CONFLICT, LIMIT)));
    assert_eq!(
        t.rows()
            .count_documents(doc! {"phase":PHASE})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn throttle_and_marked_503_retry_the_same_new_sandbox_key() {
    for status in [429, 503] {
        let t = Box::pin(Case::new()).await;
        let problem = if status == 429 {
            json!({"code":"rate_limited","status":429})
        } else {
            json!({"type":"https://spec.chrono-ai.fun/cma/1.0/problems/store-failed","code":"store_failed","status":503})
        };
        Mock::given(path("/api/v1/agents"))
            .respond_with(
                ResponseTemplate::new(status)
                    .insert_header("cma-create-attempt", "not-admitted-v1")
                    .set_body_json(problem),
            )
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&t.server)
            .await;
        let id = t.new_box().await;
        assert_eq!(t.tick(&id).await["status"], "running");
        let requests = t.server.received_requests().await.unwrap();
        let posts: Vec<_> = requests
            .iter()
            .filter(|r| r.url.path() == "/api/v1/agents")
            .collect();
        assert_eq!(posts.len(), 2);
        assert_eq!(
            posts[0].headers["idempotency-key"],
            posts[1].headers["idempotency-key"]
        );
        assert!(posts[0].body == posts[1].body);
        t.tick(&id).await;
        assert_eq!(t.settled(&id).await["status"], "ready");
    }
}

async fn review_before_dispatch(t: &Case) -> String {
    // Reconstruct the pre-dispatch boundary with the same sealed version and lease.
    let id = Box::pin(t.start()).await;
    let before=t.leased(&id,doc!{"cma.operation":null,"creation.steps.1.attempted_at":null,"creation.steps.1.retry":null}).await;
    t.rename("First");
    Box::pin(drive(&t.state, &before)).await.unwrap();
    assert_eq!(t.settled(&id).await["action"], "review");
    let view = Box::pin(review(&t.state, t.p, &id, None)).await.unwrap();
    assert_eq!(view["workspace_name"], "First");
    assert_eq!(view["role"], "member");
    assert_eq!(view["place"], "Tools");
    t.rename("Second");
    let accept =
        serde_json::from_value(json!({"review":view["review"],"duration_days":7})).unwrap();
    assert_eq!(
        Box::pin(review(&t.state, t.p, &id, Some(accept))).await,
        Err(Error::Changed)
    );
    let fresh = Box::pin(review(&t.state, t.p, &id, None)).await.unwrap();
    assert_eq!(fresh["workspace_name"], "Second");
    let accept =
        serde_json::from_value(json!({"review":fresh["review"],"duration_days":7})).unwrap();
    Box::pin(review(&t.state, t.p, &id, Some(accept)))
        .await
        .unwrap();
    t.wait(&id, |h| {
        let (r, c) = parts(h).unwrap();
        r.complete || c.action.is_some() || c.operation.is_some()
    })
    .await;
    assert_eq!(
        get(&t.state, t.p, &id, false).await.unwrap()["status"],
        "running"
    );
    id
}

#[tokio::test]
async fn second_change_needs_a_second_review_before_first_dispatch() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(review_before_dispatch(&t)).await;
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["status"], "ready");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 1);
}

#[tokio::test]
async fn a_rename_after_the_receipt_requires_fresh_permission() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(review_before_dispatch(&t)).await;
    t.receipt(&id).await;
    t.rename("Third");
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["action"], "review");
    assert_eq!(t.remote.lock().unwrap().grant_calls, 0);
}

mod app_consent;
mod capacity;
mod followup;
mod readback;
mod review2;
mod sign_in;

use super::*;
use crate::{
    models::{
        assistant_agent,
        guild_share::{Share, Status},
    },
    services::guild::{self, registration},
};
use std::sync::{Arc, atomic::Ordering::SeqCst};

const WORKSPACE: &str = "wsp_00000000000000000000000001";

struct Sharing {
    c: Case,
    owner: String,
    agent: String,
    token: String,
    service: Arc<guild::Stub>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Sharing {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Sharing {
    async fn new() -> Self {
        let mut c = Case::new().await;
        let owner = c.person.user.to_string();
        let (service, server) = guild::serve(&mut c.state, &owner).await;
        let (_, token) = connected_app(&mut c).await;
        let mut specialist = team::ensure_nyxbot(&c.state.db, &owner).await.unwrap();
        specialist.id = Uuid::new_v4().to_string();
        specialist.kind = assistant_agent::AgentKind::Specialist;
        specialist.name = "editor".into();
        c.state
            .db
            .collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
            .insert_one(&specialist)
            .await
            .unwrap();
        service.list_specialist(&specialist.id, Assignment::Owner, "active");
        Self {
            c,
            owner,
            agent: specialist.id,
            token,
            service,
            server,
        }
    }

    fn share(&self) -> Value {
        json!([{"operation":"shareSpecialist","agent_id":self.agent,"workspace_id":WORKSPACE,
            "body":{"access":"owner","tools":"read_and_create"}}])
    }

    fn tools(&self) -> Value {
        json!([{"operation":"changeSpecialistTools","agent_id":self.agent,"workspace_id":WORKSPACE,
            "body":{"tools":"read_and_create"}}])
    }

    async fn manual(&self, generation: i64) {
        let choice =
            serde_json::from_value(json!({"workspace_id":WORKSPACE,"generation":generation,
            "access":"workspace","tools":"off","description":"Keep me","show_skills":true}))
            .unwrap();
        registration::update(
            &self.c.state,
            &test_auth_user(&self.owner),
            &self.agent,
            Some(choice),
        )
        .await
        .unwrap();
        self.sync().await;
        self.service
            .list_specialist(&self.agent, Assignment::Workspace, "active");
    }

    async fn sync(&self) {
        assert!(guild::publish_one(&self.c.state).await.unwrap());
    }

    async fn current(&self) -> Share {
        registration::current(&self.c.state.db, &self.owner, &self.agent, WORKSPACE)
            .await
            .unwrap()
            .unwrap()
    }

    async fn approve(&self, id: &str, view: &Value) -> Result<Value> {
        let digest = view["digest"].as_str().unwrap().to_owned();
        page(
            &self.c.state,
            self.c.person,
            id,
            Some(Decision::Approve { digest }),
        )
        .await
    }

    async fn save(&self, request: Value) -> String {
        let id = self.c.start(request).await;
        let review = self.c.review(&id).await;
        let saved = self.approve(&id, &review).await.unwrap();
        assert_eq!(saved["status"], "saved");
        assert_eq!(self.c.result(&id).await["status"], "saved");
        id
    }
}

#[tokio::test]
async fn only_me_read_and_create_waits_for_the_exact_put_across_lost_reply_and_restart() {
    let s = Sharing::new().await;
    let id = s.save(s.share()).await;
    s.service.lose_reply.store(true, SeqCst);
    s.sync().await;
    assert_eq!(s.c.result(&id).await["status"], "saved");
    let pending = s.current().await;
    assert!(pending.status == Status::Retrying);
    assert_ne!(pending.observed_generation, Some(pending.generation));
    guild::replay(&s.c.state.db, &pending.runtime_id)
        .await
        .unwrap();
    s.sync().await;
    let live = s.current().await;
    assert!(
        live.tools == Tools::ReadAndCreate
            && live.access == Assignment::Owner
            && live.status == Status::Active
    );
    let result = s.c.result(&id).await;
    assert_eq!(result["status"], "active");
    assert_eq!(
        result["results"],
        json!([{"operation":"shareSpecialist","status":"active"}])
    );
    s.manual(1).await;
    assert_eq!(s.c.result(&id).await, result);
}

#[tokio::test]
async fn tools_only_keeps_assignment_and_disclosures_and_needs_a_live_share() {
    let s = Sharing::new().await;
    assert!(matches!(s.c.submit(s.tools()).await, Err(Error::Missing)));
    s.manual(0).await;
    s.service
        .list_specialist(&s.agent, Assignment::Workspace, "paused");
    assert!(matches!(s.c.submit(s.tools()).await, Err(Error::Missing)));
    s.service
        .list_specialist(&s.agent, Assignment::Owner, "active");
    assert!(matches!(
        s.c.submit(s.tools()).await,
        Err(Error::Unavailable)
    ));
    s.service
        .list_specialist(&s.agent, Assignment::Workspace, "active");
    let mut wider = s.tools();
    wider[0]["body"]["access"] = json!("owner");
    assert!(matches!(
        s.c.submit(wider).await,
        Err(Error::Invalid | Error::Plan { .. })
    ));
    let id = s.save(s.tools()).await;
    let share = s.current().await;
    assert!(share.access == Assignment::Workspace && share.tools == Tools::ReadAndCreate);
    assert_eq!(share.description.as_deref(), Some("Keep me"));
    assert!(share.show_skills);
    assert_ne!(share.observed_generation, Some(share.generation));
    s.sync().await;
    assert_eq!(s.c.result(&id).await["status"], "active");
}

#[tokio::test]
async fn an_archive_during_registration_cannot_republish_the_previous_choice() {
    let s = Sharing::new().await;
    s.manual(0).await;
    let id = s.save(s.tools()).await;
    s.service
        .list_specialist(&s.agent, Assignment::Workspace, "archived");
    s.sync().await;
    assert_eq!(s.c.result(&id).await["reason_code"], "registration_refused");
    let ended = s.current().await;
    assert_eq!(ended.ended_generation, Some(ended.generation));
    guild::replay(&s.c.state.db, &ended.runtime_id)
        .await
        .unwrap();
    s.sync().await;
    assert!(s.current().await.status == Status::Blocked);
}

#[tokio::test]
async fn manual_edit_cannot_confirm_a_saved_request() {
    let s = Sharing::new().await;
    let id = s.save(s.share()).await;
    s.manual(1).await;
    let result = s.c.result(&id).await;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["reason_code"], "superseded");
}

#[tokio::test]
async fn foreign_and_missing_ids_are_indistinguishable_and_count_as_attempts() {
    let s = Sharing::new().await;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    let (public, private) = crate::routes::build_router_with_state(s.c.state.clone());
    let router = public.merge(private).with_state(s.c.state.clone());
    let missing = async |requests: Value| {
        let response = router
            .clone()
            .oneshot(
                Request::post("/api/v1/workspace-requests")
                    .header("authorization", format!("Bearer {}", s.token))
                    .header("content-type", "application/json")
                    .header("idempotency-key", "same")
                    .body(Body::from(json!({"requests":requests}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(
            response.headers()["cache-control"]
                .to_str()
                .unwrap()
                .contains("no-store")
        );
        axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap()
    };
    let mut unknown = s.share();
    unknown[0]["agent_id"] = json!(Uuid::new_v4());
    let answer = missing(unknown).await;
    s.c.state
        .db
        .collection::<Document>(assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&s.agent},
            doc! {"$set":{"user_id":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    assert_eq!(missing(s.share()).await, answer);
    for _ in 2..30 {
        assert!(matches!(s.c.submit(s.share()).await, Err(Error::Missing)));
    }
    assert!(matches!(s.c.submit(s.share()).await, Err(Error::Busy)));
}

#[tokio::test]
async fn stale_review_and_replays_never_change_the_proposal() {
    let s = Sharing::new().await;
    let id = s.c.start(s.share()).await;
    let before = s.c.review(&id).await;
    assert_eq!(s.c.start(s.share()).await, id);
    assert!(matches!(s.c.submit(s.tools()).await, Err(Error::Conflict)));
    s.manual(0).await;
    assert!(matches!(s.approve(&id, &before).await, Err(Error::Changed)));
    let after = s.c.review(&id).await;
    assert_ne!(before["digest"], after["digest"]);
    assert_eq!(after["requests"][0]["current"]["access"], "workspace");
    assert_eq!(after["requests"][0]["body"]["access"], "owner");
    assert_eq!(s.c.result(&id).await["status"], "waiting");
}

#[tokio::test]
async fn withdrawal_or_membership_loss_ends_the_wait_without_a_new_share() {
    for withdraw in [false, true] {
        let s = Sharing::new().await;
        s.manual(0).await;
        let id = s.c.start(s.tools()).await;
        let review = s.c.review(&id).await;
        if withdraw {
            registration::update(&s.c.state, &test_auth_user(&s.owner), &s.agent, None)
                .await
                .unwrap();
        } else {
            s.service.active.store(false, SeqCst);
        }
        let result = s.approve(&id, &review).await.unwrap();
        assert_eq!(result["status"], "failed");
        assert_eq!(
            s.c.result(&id).await["reason_code"],
            "selection_unavailable"
        );
    }
}

#[tokio::test]
async fn only_the_owner_can_pick_and_the_app_gets_no_inventory_or_pick() {
    let s = Sharing::new().await;
    s.service
        .list_specialist("another-agent", Assignment::Owner, "active");
    assert!(matches!(s.c.submit(s.share()).await, Err(Error::Missing)));
    let mut request = s.share();
    request[0].as_object_mut().unwrap().remove("agent_id");
    let id = s.c.start(request).await;
    let view = s.c.review(&id).await;
    assert!(view.get("digest").is_none());
    assert_eq!(view["requests"][0]["choices"][0]["id"], s.agent);
    let decision =
        serde_json::from_value(json!({"decision":"preview","agent_id":s.agent})).unwrap();
    let preview = page(&s.c.state, s.c.person, &id, Some(decision))
        .await
        .unwrap();
    assert_eq!(preview["requests"][0]["agent_name"], "editor");
    assert_eq!(s.c.review(&id).await["digest"], preview["digest"]);
    assert_eq!(s.approve(&id, &preview).await.unwrap()["status"], "saved");
    s.sync().await;
    let result = s.c.result(&id).await;
    assert_eq!(result["status"], "active");
    for text in [&s.agent, "editor", "choices", "agent_id", WORKSPACE] {
        assert!(!result.to_string().contains(text));
    }
}

#[tokio::test]
async fn older_readers_block_only_new_writes_and_existing_answers_stay_readable() {
    let s = Sharing::new().await;
    let id = s.c.start(s.share()).await;
    let row = stored(&s.c, &id).await;
    let payload = unseal(&s.c.state, &row).await.unwrap();
    assert_ne!(payload.deployment, deployment(&s.c.state).unwrap());
    let old = security_readiness_service::overlapping_test_replica(&s.c.state.db).await;
    security_readiness_service::remove_test_replica_capability(
        &s.c.state.db,
        &old,
        "assistant:workspace-share-specialist-v1",
    )
    .await;
    assert_eq!(s.c.result(&id).await["status"], "waiting");
    let raw = RawValue::from_string(json!({"requests":s.share()}).to_string()).unwrap();
    assert!(matches!(
        post(&s.c.state, &s.c.app, Some("new"), Some(&raw)).await,
        Err(Error::Unavailable)
    ));
    s.manual(0).await;
    let tools = RawValue::from_string(json!({"requests":s.tools()}).to_string()).unwrap();
    post(&s.c.state, &s.c.app, Some("tools"), Some(&tools))
        .await
        .unwrap();
    security_readiness_service::remove_test_replica_capability(
        &s.c.state.db,
        &old,
        "assistant:workspace-change-specialist-tools-v1",
    )
    .await;
    assert!(matches!(
        post(&s.c.state, &s.c.app, Some("more"), Some(&tools)).await,
        Err(Error::Unavailable)
    ));
    let raw = RawValue::from_string(json!({"requests":[create()]}).to_string()).unwrap();
    let old = post(&s.c.state, &s.c.app, Some("old"), Some(&raw))
        .await
        .unwrap();
    let id = old["id"].as_str().unwrap().to_owned();
    assert_eq!(s.c.result(&id).await["results"][0]["status"], "not_sent");
}

#[tokio::test]
async fn both_quota_windows_cover_sharing_and_legacy_requests_together() {
    let s = Sharing::new().await;
    let submit = async |key: String, list: Value| {
        let raw = RawValue::from_string(json!({"requests":list}).to_string()).unwrap();
        post(&s.c.state, &s.c.app, Some(&key), Some(&raw)).await
    };
    for round in 0..2 {
        let mut waiting = Vec::new();
        for i in 0..5 {
            let result = submit(
                format!("{round}-{i}"),
                if i == 0 { s.share() } else { json!([create()]) },
            )
            .await
            .unwrap();
            waiting.push(result);
        }
        assert!(matches!(
            submit("overflow".into(), s.share()).await,
            Err(Error::Busy)
        ));
        for result in waiting {
            page(
                &s.c.state,
                s.c.person,
                result["id"].as_str().unwrap(),
                Some(Decision::Decline),
            )
            .await
            .unwrap();
        }
    }
    assert!(matches!(
        submit("overflow".into(), s.share()).await,
        Err(Error::Busy)
    ));
    let replay = submit("0-0".into(), s.share()).await.unwrap();
    assert_eq!(replay["status"], "declined");
    assert_eq!(
        s.c.result(replay["id"].as_str().unwrap()).await["reason_code"],
        "decision_declined"
    );
}

#[tokio::test]
async fn expiry_before_or_after_save_never_grants_new_rights() {
    for saved in [false, true] {
        let s = Sharing::new().await;
        let id = if saved {
            s.save(s.share()).await
        } else {
            s.c.start(s.share()).await
        };
        s.c.change(
            &id,
            doc! {"expires_at":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(1))},
        )
        .await;
        sweep(&s.c.state).await.unwrap();
        let result = s.c.result(&id).await;
        if saved {
            assert_eq!(result["reason_code"], "outcome_unknown");
            s.sync().await;
            assert!(s.current().await.status != Status::Active);
            assert_eq!(s.c.result(&id).await, result);
        } else {
            assert_eq!(result["status"], "expired");
            assert_eq!(result["reason_code"], "review_expired");
        }
    }
}

#[tokio::test]
async fn a_mismatched_reply_is_not_confirmation_and_a_disabled_agent_is_refused() {
    let s = Sharing::new().await;
    s.manual(0).await;
    let id = s.save(s.tools()).await;
    s.service.wrong_identity.store(true, SeqCst);
    s.sync().await;
    assert_eq!(s.c.result(&id).await["status"], "saved");
    s.service.wrong_identity.store(false, SeqCst);
    s.service.enabled.store(false, SeqCst);
    guild::replay(&s.c.state.db, &s.current().await.runtime_id)
        .await
        .unwrap();
    s.sync().await;
    assert_eq!(s.c.result(&id).await["reason_code"], "registration_refused");
    let old = s.current().await;
    assert!(old.tools == Tools::Off && old.access == Assignment::Workspace && old.show_skills);
}

#[tokio::test]
async fn only_an_authorized_app_can_propose_one_exact_change() {
    let mut s = Sharing::new().await;
    let app = s.c.app.oauth_client_id.take().unwrap();
    assert!(matches!(s.c.submit(s.share()).await, Err(Error::Refused)));
    s.c.app.oauth_client_id = Some(app.clone());
    for request in [
        json!([s.share()[0], create()]),
        json!([{"operation":"shareSpecialist","workspace_id":WORKSPACE,"body":["off","owner"]}]),
        json!([{"operation":"shareSpecialist","workspace_id":WORKSPACE,"body":{"tools":"off"}}]),
        json!([{"operation":"changeSpecialistTools","workspace_id":WORKSPACE,"body":{"tools":"read"}}]),
        json!([{"operation":"shareSpecialist","workspace_id":WORKSPACE,"body":{"tools":"off","access":"workspace","show_skills":true}}]),
    ] {
        assert!(matches!(s.c.submit(request).await, Err(Error::Invalid)));
    }
    let id = s.c.start(s.share()).await;
    let review = s.c.review(&id).await;
    s.c.state
        .db
        .collection::<Document>(crate::models::consent::COLLECTION_NAME)
        .delete_one(doc! {"user_id":&s.owner,"client_id":app})
        .await
        .unwrap();
    assert!(s.approve(&id, &review).await.is_err());
    assert!(s.c.review(&id).await.get("digest").is_none());
    assert!(
        registration::current(&s.c.state.db, &s.owner, &s.agent, WORKSPACE)
            .await
            .unwrap()
            .is_none()
    );
}

use super::*;
use crate::{
    models::{consent as grants, oauth_client, user_service},
    services::{consent_service, oauth_client_service},
};

mod routes;

impl Case {
    async fn register_caller(&self) -> String {
        let db = &self.state.db;
        let user = self.p.user.to_string();
        crate::services::security_readiness_service::ready_test_replica(db).await;
        let (client, _) = oauth_client_service::create_client(
            db,
            "CMA",
            &[],
            "confidential",
            &user,
            "",
            crate::services::oauth_broker_service::caller::SCOPE,
            oauth_client::ScopeProvenance::Explicit,
            false,
            None,
            None,
            &[],
        )
        .await
        .unwrap();
        let catalog = db
            .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
            .find_one(doc! {"slug":"cma"})
            .await
            .unwrap()
            .unwrap();
        db.collection::<Document>(oauth_client::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&client.id},
                doc! {"$set":{"client_key_renewal_enabled":true,"caller_service_id":catalog.id}},
            )
            .await
            .unwrap();
        client.id
    }

    async fn enable_consent(&self) -> (String, Vec<String>) {
        let client = self.register_caller().await;
        let db = &self.state.db;
        let user = self.p.user.to_string();
        let mut ids = Vec::new();
        for slug in ["model", "tools"] {
            let id = Uuid::new_v4().to_string();
            db.collection::<user_service::UserService>(user_service::COLLECTION_NAME)
                .insert_one(crate::test_utils::test_user_service(
                    &id,
                    &user,
                    slug,
                    &Uuid::new_v4().to_string(),
                    None,
                    None,
                ))
                .await
                .unwrap();
            ids.push(id);
        }
        ids.sort();
        (client, ids)
    }

    async fn choice_result(&self) -> Result<Value> {
        let q = serde_json::from_value(json!({"workspace":WS,"sandbox":"box"})).unwrap();
        Box::pin(options(&self.state, self.p, q, true, true)).await
    }
    fn require(&self, services: Value) {
        self.remote.lock().unwrap().requirements = Some(services);
    }
    async fn choice_body(&self) -> Value {
        let selected = &self.place().await["choices"][0];
        let mut body = form();
        body["review"] = selected["review"].clone();
        body["consent_review"] = selected["consent"]["review"].clone();
        assert!(body["consent_review"].is_string());
        body
    }
    async fn rejected(&self, body: Value) {
        let key = Uuid::new_v4().to_string();
        assert!(matches!(
            Box::pin(confirm(
                &self.state,
                self.p,
                &key,
                serde_json::from_value(body).unwrap()
            ))
            .await,
            Err(Error::Changed)
        ));
        assert!(self.agent_posts().await.is_empty());
        assert_eq!(
            self.rows()
                .count_documents(doc! {"phase":PHASE})
                .await
                .unwrap(),
            0
        );
    }
}

#[tokio::test]
async fn workspace_review_connects_defaults_but_confirmation_and_dispatch_only_read() {
    let t = Box::pin(Case::new()).await;
    let client = t.register_caller().await;
    let db = &t.state.db;
    let owner = t.p.user.to_string();
    let rows = db.collection::<Document>(user_service::COLLECTION_NAME);
    let catalog = db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME);
    for slug in ["chrono-llm-public", "ornn-api"] {
        let mut service = test_auto_connected_catalog_service();
        service.slug = slug.into();
        catalog.insert_one(service).await.unwrap();
    }
    let defaults = json!(["chrono-llm-public", "cma", "ornn-api"]);
    t.require(defaults.clone());
    let q = serde_json::from_value(json!({"workspace":WS,"sandbox":"box"})).unwrap();
    assert!(matches!(
        Box::pin(options(&t.state, t.p, q, true, false)).await,
        Err(Error::Changed)
    ));
    assert_eq!(
        rows.count_documents(doc! {"user_id":&owner}).await.unwrap(),
        0
    );
    let body = t.choice_body().await;
    let mut ids = Vec::new();
    for slug in ["chrono-llm-public", "cma", "ornn-api"] {
        let row = rows
            .find_one(doc! {"user_id":&owner,"slug":slug,"is_active":true})
            .await
            .unwrap()
            .unwrap();
        ids.push(row.get_str("_id").unwrap().to_owned());
    }
    ids.sort();
    assert_eq!(
        rows.count_documents(doc! {"user_id":&owner}).await.unwrap(),
        3
    );

    let mut later = test_auto_connected_catalog_service();
    later.slug = "later".into();
    catalog.insert_one(later).await.unwrap();
    t.require(json!(["later"]));
    t.rejected(body.clone()).await;
    assert_eq!(
        rows.count_documents(doc! {"user_id":&owner,"slug":"later"})
            .await
            .unwrap(),
        0
    );
    t.require(defaults);
    let (_, job, press) = Box::pin(record_confirmation(
        &t.state,
        t.p,
        &Uuid::new_v4().to_string(),
        serde_json::from_value(body).unwrap(),
    ))
    .await
    .unwrap();
    assert!(press.is_some());
    let grant = db
        .collection::<grants::Consent>(grants::COLLECTION_NAME)
        .find_one(doc! {"user_id":&owner,"client_id":client})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grant.allowed_service_ids, Some(ids));
    t.require(json!(["later"]));
    let links =
        crate::services::assistant_cma_gateway::workspace::Links::setup(&t.state, &Session(t.p))
            .await
            .unwrap();
    assert_eq!(
        consent::dispatch(&t.state, t.p, &links, job.cma.as_ref().unwrap())
            .await
            .unwrap(),
        consent::Dispatch::Wait
    );
    assert_eq!(
        rows.count_documents(doc! {"user_id":&owner,"slug":"later"})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn off_keeps_existing_choices_and_on_blocks_incomplete_or_changed_requirements() {
    let t = Box::pin(Case::new()).await;
    assert!(t.place().await["choices"][0].get("consent").is_none());
    let (client, ids) = t.enable_consent().await;
    assert!(matches!(t.choice_result().await, Err(Error::Changed)));
    for bad in [
        json!([]),
        json!(["unknown"]),
        json!(["tools", "model"]),
        json!(["model", "model"]),
    ] {
        t.require(bad);
        assert!(matches!(t.choice_result().await, Err(Error::Changed)));
    }
    t.require(json!(["model", "tools"]));
    let token = t.choice_body().await;
    let mut missing = token.clone();
    missing.as_object_mut().unwrap().remove("consent_review");
    t.rejected(missing).await;
    let mut swapped = token.clone();
    let new = t.initial().await;
    swapped["parent"] = new["choices"][0]["parent"].clone();
    swapped["review"] = new["choices"][0]["review"].clone();
    t.rejected(swapped).await;
    t.require(json!(["model"]));
    t.rejected(token.clone()).await;
    t.require(json!(["model", "tools"]));
    let db = &t.state.db;
    db.collection::<Document>(user_service::COLLECTION_NAME)
        .update_one(doc! {"_id":&ids[0]}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    t.rejected(token).await;
    assert_eq!(
        db.collection::<Document>(grants::COLLECTION_NAME)
            .count_documents(doc! {"client_id":client})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn creation_commits_the_explicit_union_and_only_replays_the_job_after_withdrawal() {
    let t = Box::pin(Case::new()).await;
    let (client, mut expected) = t.enable_consent().await;
    let db = &t.state.db;
    let user = t.p.user.to_string();
    let earlier = Uuid::new_v4().to_string();
    consent_service::grant_consent_with_services(
        db,
        &user,
        &client,
        "email",
        Some(vec![earlier.clone()]),
    )
    .await
    .unwrap();
    t.require(json!(["model", "tools"]));
    let stale = t.choice_body().await;
    consent_service::revoke_consent(db, &user, &client)
        .await
        .unwrap();
    t.rejected(stale).await;
    consent_service::grant_consent_with_services(
        db,
        &user,
        &client,
        "email",
        Some(vec![earlier.clone()]),
    )
    .await
    .unwrap();
    expected.push(earlier);
    expected.sort();
    let body = t.choice_body().await;
    let key = Uuid::new_v4().to_string();
    let submit = || {
        Box::pin(record_confirmation(
            &t.state,
            t.p,
            &key,
            serde_json::from_value(body.clone()).unwrap(),
        ))
    };
    let (a, b) = tokio::join!(submit(), submit());
    let (created, h, first) = a.unwrap();
    let (other, replay, second) = b.unwrap();
    assert_eq!(created, first.is_some());
    assert_eq!(other, second.is_some());
    assert_ne!(created, other);
    assert_eq!(h.id, replay.id);
    assert!(t.agent_posts().await.is_empty());
    let rows = db.collection::<grants::Consent>(grants::COLLECTION_NAME);
    let grant = rows
        .find_one(doc! {"client_id":&client})
        .await
        .unwrap()
        .unwrap();
    assert!(!grant.allow_all_services);
    assert_eq!(grant.allowed_service_ids, Some(expected));
    assert_eq!(grant.scopes, "email openid profile proxy roles");
    let (_, payload) = store::open(&t.state, &h, 1).await.unwrap();
    assert!(payload["form"].get("consent_review").is_none());
    consent_service::revoke_consent(db, &user, &client)
        .await
        .unwrap();
    assert!(!submit().await.unwrap().0);
    let links =
        crate::services::assistant_cma_gateway::workspace::Links::setup(&t.state, &Session(t.p))
            .await
            .unwrap();
    assert_eq!(
        consent::dispatch(&t.state, t.p, &links, h.cma.as_ref().unwrap())
            .await
            .unwrap(),
        consent::Dispatch::Wait
    );
    assert_eq!(
        rows.count_documents(doc! {"client_id":client})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn an_existing_sign_in_wait_can_only_resume_the_reviewed_job_and_service_set() {
    let t = Box::pin(Case::new()).await;
    t.refuse_credentials(409, true, 1).await;
    let id = t.submit_existing().await;
    assert_eq!(
        get(&t.state, t.p, &id, false).await.unwrap()["action"],
        "sign_in"
    );
    let (client, ids) = t.enable_consent().await;
    t.require(json!(["model"]));
    let view = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(view["action"], "allow");
    assert_eq!(view["login_url"], format!("{}/auth/login", t.server.uri()));
    let decision =
        |view: &Value| serde_json::from_value(json!({"review":view["consent"]["review"]})).unwrap();
    t.require(json!(["model", "tools"]));
    assert!(matches!(
        Box::pin(allow(&t.state, t.p, &id, decision(&view))).await,
        Err(Error::Changed)
    ));
    let fresh = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(fresh["consent"]["services"].as_array().unwrap().len(), 2);
    let (response, _press) = Box::pin(allow(&t.state, t.p, &id, decision(&fresh)))
        .await
        .unwrap();
    assert_eq!(response["job"], id);
    let grant = t
        .state
        .db
        .collection::<grants::Consent>(grants::COLLECTION_NAME)
        .find_one(doc! {"client_id":client})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grant.allowed_service_ids, Some(ids));
    t.wait(&id, |h| {
        let (run, c) = parts(h).unwrap();
        run.complete || c.operation.is_some() || c.action.is_some()
    })
    .await;
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["status"], "ready");
    let posts = t.agent_posts().await;
    assert_eq!(posts.len(), 2);
    assert_eq!(
        posts[0].headers["idempotency-key"],
        posts[1].headers["idempotency-key"]
    );
    assert_eq!(posts[0].body, posts[1].body);
    t.state.db.drop().await.unwrap();
}

impl Case {
    async fn unrestricted(&self) -> (String, Vec<String>, grants::Consent) {
        let (client, ids) = self.enable_consent().await;
        let grant = consent_service::grant_consent_with_services(
            &self.state.db,
            &self.p.user.to_string(),
            &client,
            crate::services::oauth_broker_service::caller::SCOPE,
            None,
        )
        .await
        .unwrap();
        (client, ids, grant)
    }
}

#[tokio::test]
async fn existing_cma_sign_in_needs_no_review_stamp_or_published_requirements() {
    let t = Box::pin(Case::new()).await;
    let (client, _, grant) = t.unrestricted().await;
    assert!(t.place().await["choices"][0].get("consent").is_none());
    assert!(t.initial().await["choices"][0].get("consent").is_none());
    let id = t.submit_existing().await;
    let h = load(&t.state, t.p, &id).await.unwrap();
    assert!(parts(&h).unwrap().1.consent_stamp.is_none());
    assert_eq!(parts(&h).unwrap().1.operation.as_deref(), Some("job"));
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["status"], "ready");
    assert_eq!(t.agent_posts().await.len(), 1);
    let db = &t.state.db;
    let grants = db.collection::<grants::Consent>(grants::COLLECTION_NAME);
    let live = grants
        .find_one(doc! {"client_id":&client})
        .await
        .unwrap()
        .unwrap();
    assert!(live.allow_all_services);
    assert_eq!(live.write_version, grant.write_version);
    grants
        .update_one(
            doc! {"client_id":client},
            doc! {"$set":{"expires_at":apply::later(-60)}},
        )
        .await
        .unwrap();
    t.require(json!(["model"]));
    let review = t.place().await;
    assert_eq!(review["choices"][0]["consent"]["replaces_all"], false);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn unstamped_creation_can_replace_access_and_resume_the_same_request() {
    for existing in [true, false] {
        let t = Box::pin(Case::new()).await;
        let (client, ids, original) = t.unrestricted().await;
        t.require(json!(["model", "tools"]));
        Mock::given(path("/api/v1/agents"))
            .respond_with(
                ResponseTemplate::new(409).set_body_json(json!({"code":"consent_required"})),
            )
            .with_priority(1)
            .up_to_n_times(1)
            .mount(&t.server)
            .await;
        let id = if existing {
            Box::pin(t.submit_existing()).await
        } else {
            Box::pin(t.new_box()).await
        };
        let before = load(&t.state, t.p, &id).await.unwrap();
        let (run, c) = parts(&before).unwrap();
        assert!(c.consent_stamp.is_none());
        assert_eq!(c.action.as_deref(), Some("sign_in"));
        let view = get(&t.state, t.p, &id, false).await.unwrap();
        assert_eq!(view["status"], "waiting");
        assert_eq!(view["action"], "allow");
        assert_eq!(view["login_url"], format!("{}/auth/login", t.server.uri()));
        assert_eq!(view["consent"]["replaces_all"], true);
        assert_eq!(t.agent_posts().await.len(), 1);
        let grants = t
            .state
            .db
            .collection::<grants::Consent>(grants::COLLECTION_NAME);
        let current = || grants.find_one(doc! {"client_id":&client});
        assert_eq!(
            current().await.unwrap().unwrap().write_version,
            original.write_version
        );
        let decision = serde_json::from_value(json!({"review":view["consent"]["review"]})).unwrap();
        let (response, _press) = Box::pin(allow(&t.state, t.p, &id, decision)).await.unwrap();
        assert_eq!(response["job"], id);
        let grant = current().await.unwrap().unwrap();
        assert!(!grant.allow_all_services);
        assert_eq!(grant.allowed_service_ids, Some(ids));
        let after = t
            .wait(&id, |h| {
                let (run, c) = parts(h).unwrap();
                run.complete || c.operation.is_some() || c.action.is_some()
            })
            .await;
        let (resumed, c) = parts(&after).unwrap();
        assert_eq!(resumed.steps[1].key, run.steps[1].key);
        assert!(c.consent_stamp.is_some());
        assert_eq!(c.operation.as_deref(), Some("job"));
        t.tick(&id).await;
        assert_eq!(t.settled(&id).await["status"], "ready");
        let posts = t.agent_posts().await;
        assert_eq!(posts.len(), 2);
        assert_eq!(
            posts[0].headers["idempotency-key"],
            posts[1].headers["idempotency-key"]
        );
        assert_eq!(posts[0].body, posts[1].body);
        t.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn an_accepted_creation_waits_for_access_without_another_submission_or_external_sign_in() {
    let t = Box::pin(Case::new()).await;
    let (client, _) = t.enable_consent().await;
    t.require(json!(["model"]));
    let body = t.choice_body().await;
    let id = t.confirm_and_wait(body).await;
    let before = load(&t.state, t.p, &id).await.unwrap();
    let (run, c) = parts(&before).unwrap();
    assert_eq!(c.operation.as_deref(), Some("job"));
    assert!(c.consent_stamp.is_some());
    t.remote.lock().unwrap().waiting = true;
    for disabled in [false, true] {
        if disabled {
            t.state
                .db
                .collection::<Document>(oauth_client::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&client},
                    doc! {"$unset":{"caller_service_id":1}},
                )
                .await
                .unwrap();
        }
        let view = t.tick(&id).await;
        assert_eq!(view["status"], "waiting");
        assert_eq!(view["action"], "allow");
        assert!(view["login_url"].is_null());
        assert!(view["poll_after_seconds"].is_number());
    }
    t.remote.lock().unwrap().waiting = false;
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["status"], "ready");
    let after = load(&t.state, t.p, &id).await.unwrap();
    let (resumed, saved) = parts(&after).unwrap();
    assert_eq!(saved.operation, c.operation);
    assert_eq!(resumed.steps[1].key, run.steps[1].key);
    assert_eq!(t.agent_posts().await.len(), 1);
    assert!(
        t.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.url.path() != "/api/v1/nyxid-access")
    );
    t.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn sandbox_and_workspace_offer_sign_in_only_until_the_job_records_approval() {
    let t = Box::pin(Case::new()).await;
    let id = Box::pin(t.new_box()).await;
    t.remote.lock().unwrap().waiting = true;
    t.tick(&id).await;
    t.require(json!(["model"]));
    let (client, _) = t.enable_consent().await;
    let db = &t.state.db;
    let journal = t.creation_row(&id).await;
    assert!(journal.waiting_for_cma_credentials);
    let parent = sandboxes::get_owned(db, &journal.user_id, &journal.sandbox_ref_id)
        .await
        .unwrap();
    let login = format!("{}/auth/login", t.server.uri());
    let projections = async || {
        let list = sandboxes::list(db, &journal.user_id, None).await.unwrap();
        let listed = list
            .sandboxes
            .into_iter()
            .find(|row| row.id == parent.id)
            .unwrap();
        [
            listed,
            sandboxes::owner_dto(db, &parent).await.unwrap(),
            sandboxes::dto_with_creation(db, &parent, &journal).await,
        ]
    };
    let view = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(view["login_url"], login);
    for dto in projections().await {
        let setup = json!(dto.setup_requirement);
        assert_eq!(setup["kind"], "cma_consent");
        assert_eq!(setup["login_url"], login);
    }
    let decision = serde_json::from_value(json!({"review":view["consent"]["review"]})).unwrap();
    Box::pin(allow(&t.state, t.p, &id, decision)).await.unwrap();
    t.wait(&id, |h| {
        parts(h).unwrap().1.action.as_deref() == Some("sign_in")
    })
    .await;
    for disabled in [false, true] {
        if disabled {
            db.collection::<Document>(oauth_client::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&client},
                    doc! {"$unset":{"caller_service_id":1}},
                )
                .await
                .unwrap();
        }
        let waiting = get(&t.state, t.p, &id, false).await.unwrap();
        assert_eq!(waiting["status"], "waiting");
        assert!(waiting["poll_after_seconds"].is_number());
        assert!(waiting["login_url"].is_null());
        for dto in projections().await {
            if disabled {
                assert!(dto.setup_requirement.is_none());
            } else {
                assert_eq!(
                    json!(dto.setup_requirement),
                    json!({
                        "kind":"cma_consent", "sandbox_id":parent.id, "generation":parent.generation
                    })
                );
            }
        }
    }
    assert_eq!(t.agent_posts().await.len(), 1);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn replacing_all_on_an_accepted_operation_only_resumes_polling() {
    let t = Box::pin(Case::new()).await;
    t.unrestricted().await;
    t.require(json!(["model"]));
    let id = t.submit_existing().await;
    t.remote.lock().unwrap().waiting = true;
    let view = t.tick(&id).await;
    assert_eq!(view["action"], "allow");
    assert_eq!(view["consent"]["replaces_all"], true);
    let decision = serde_json::from_value(json!({"review":view["consent"]["review"]})).unwrap();
    t.remote.lock().unwrap().waiting = false;
    Box::pin(allow(&t.state, t.p, &id, decision)).await.unwrap();
    assert_eq!(t.settled(&id).await["status"], "ready");
    let job = load(&t.state, t.p, &id).await.unwrap();
    assert_eq!(parts(&job).unwrap().1.operation.as_deref(), Some("job"));
    assert_eq!(t.agent_posts().await.len(), 1);
    t.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn consent_required_without_a_caller_service_remains_a_refusal() {
    let t = Box::pin(Case::new()).await;
    Mock::given(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({"code":"consent_required"})))
        .with_priority(1)
        .mount(&t.server)
        .await;
    let id = t.submit_existing().await;
    let view = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(view["status"], "failed");
    assert_eq!(view["reason"], "cma_refused");
    assert!(view.get("consent").is_none());
    assert_eq!(t.agent_posts().await.len(), 1);
    t.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn mixed_servers_and_disabled_renewal_keep_the_original_creation_format() {
    use crate::services::security_readiness_service as readiness;
    for mixed in [true, false] {
        let t = Box::pin(Case::new()).await;
        let (client, _) = t.enable_consent().await;
        let db = &t.state.db;
        if mixed {
            let older = readiness::overlapping_test_replica(db).await;
            readiness::remove_test_replica_capability(db, &older, readiness::APP_CONSENT).await;
        } else {
            db.collection::<Document>(oauth_client::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":client},
                    doc! {"$set":{"client_key_renewal_enabled":false}},
                )
                .await
                .unwrap();
        }
        t.require(json!(["model"]));
        assert!(t.place().await["choices"][0].get("consent").is_none());
        let id = t.submit_existing().await;
        let raw = db
            .collection::<Document>(COLLECTION_NAME)
            .find_one(doc! {"_id":&id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            !raw.get_document("cma")
                .unwrap()
                .contains_key("consent_stamp")
        );
        t.tick(&id).await;
        assert_eq!(t.settled(&id).await["status"], "ready");
        assert_eq!(t.agent_posts().await.len(), 1);
    }
}

#[tokio::test]
async fn cancel_during_consent_wait_returns_the_slot_without_changing_access() {
    let t = Box::pin(Case::new()).await;
    let (client, _, original) = t.unrestricted().await;
    t.require(json!(["model"]));
    Mock::given(path("/api/v1/agents"))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({"error":"consent_required"})))
        .with_priority(1)
        .mount(&t.server)
        .await;
    let id = Box::pin(t.new_box()).await;
    let view = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(view["action"], "allow");
    assert_eq!(t.initial().await["slot"]["used"], 0);
    let stopped = Box::pin(get(&t.state, t.p, &id, true)).await.unwrap();
    assert_eq!(stopped["status"], "cancelled");
    assert!(stopped["reason"].is_null());
    assert!(stopped["login_url"].is_null() && stopped.get("consent").is_none());
    assert_eq!(stopped["check_first"], false);
    assert_eq!(t.initial().await["slot"]["used"], 0);
    let grant = consent_service::check_consent(&t.state.db, &t.p.user.to_string(), &client, "")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(grant.write_version, original.write_version);
    t.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn sign_in_alone_continues_the_same_creation_without_replacing_access() {
    for accepted in [false, true] {
        let t = Box::pin(Case::new()).await;
        let (client, _, original) = t.unrestricted().await;
        t.require(json!(["model"]));
        if !accepted {
            Mock::given(path("/api/v1/agents"))
                .respond_with(
                    ResponseTemplate::new(409).set_body_json(json!({"error":"consent_required"})),
                )
                .with_priority(1)
                .up_to_n_times(1)
                .mount(&t.server)
                .await;
        }
        let id = t.submit_existing().await;
        let mut view = get(&t.state, t.p, &id, false).await.unwrap();
        if accepted {
            assert!(view.get("consent").is_none() && view["login_url"].is_null());
            t.remote.lock().unwrap().waiting = true;
            view = t.tick(&id).await;
        }
        assert_eq!(view["action"], "allow");
        assert_eq!(view["login_url"], format!("{}/auth/login", t.server.uri()));
        assert_eq!(view["consent"]["replaces_all"], true);
        t.remote.lock().unwrap().waiting = false;
        if !accepted {
            t.tick(&id).await;
        }
        t.tick(&id).await;
        let ready = t.settled(&id).await;
        assert_eq!(ready["status"], "ready");
        assert!(ready.get("consent").is_none() && ready["login_url"].is_null());
        let posts = t.agent_posts().await;
        assert_eq!(posts.len(), if accepted { 1 } else { 2 });
        assert_eq!(
            posts[0].headers["idempotency-key"],
            posts.last().unwrap().headers["idempotency-key"]
        );
        assert_eq!(posts[0].body, posts.last().unwrap().body);
        let grant = consent_service::check_consent(&t.state.db, &t.p.user.to_string(), &client, "")
            .await
            .unwrap()
            .unwrap();
        assert!(grant.allow_all_services);
        assert_eq!(grant.write_version, original.write_version);
        t.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn clearing_the_service_keeps_sign_in_hidden_for_a_stamped_job() {
    let t = Box::pin(Case::new()).await;
    let (client, _) = t.enable_consent().await;
    t.require(json!(["model"]));
    t.refuse_credentials(409, true, 1).await;
    let body = t.choice_body().await;
    let id = Box::pin(t.confirm_and_wait(body)).await;
    let wait = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(wait["action"], "allow");
    assert!(wait["login_url"].is_null());
    assert_eq!(wait["consent"]["replaces_all"], false);
    assert_eq!(wait["consent"]["services"][0]["preselected"], true);
    let db = &t.state.db;
    db.collection::<Document>(oauth_client::COLLECTION_NAME)
        .update_one(
            doc! {"_id":client},
            doc! {"$unset":{"caller_service_id":""}},
        )
        .await
        .unwrap();
    let waiting = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(waiting["action"], "allow");
    assert!(waiting.get("consent").is_none());
    assert!(waiting["login_url"].is_null());
    assert!(waiting["poll_after_seconds"].is_number());
    t.tick(&id).await;
    t.tick(&id).await;
    assert_eq!(t.settled(&id).await["status"], "ready");
    let posts = t.agent_posts().await;
    assert_eq!(posts.len(), 2);
    assert_eq!(
        posts[0].headers["idempotency-key"],
        posts[1].headers["idempotency-key"]
    );
    db.drop().await.unwrap();
}

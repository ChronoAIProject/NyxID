use super::*;
use crate::{
    models::{consent as grants, oauth_client, user_service},
    services::{consent_service, oauth_client_service},
};

impl Case {
    async fn enable_consent(&self) -> (String, Vec<String>) {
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
        (client.id, ids)
    }

    async fn choice_result(&self) -> Result<Value> {
        let q = serde_json::from_value(json!({"workspace":WS,"sandbox":"box"})).unwrap();
        Box::pin(options(&self.state, self.p, q, true)).await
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
    let (created, h) = a.unwrap();
    let (other, replay) = b.unwrap();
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
    assert!(
        !consent::dispatchable(&t.state, t.p, &links, h.cma.as_ref().unwrap())
            .await
            .unwrap()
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
    assert!(view["login_url"].is_null());
    let decision =
        |view: &Value| serde_json::from_value(json!({"review":view["consent"]["review"]})).unwrap();
    t.require(json!(["model", "tools"]));
    assert!(matches!(
        Box::pin(allow(&t.state, t.p, &id, decision(&view))).await,
        Err(Error::Changed)
    ));
    let fresh = get(&t.state, t.p, &id, false).await.unwrap();
    assert_eq!(fresh["consent"]["services"].as_array().unwrap().len(), 2);
    let response = Box::pin(allow(&t.state, t.p, &id, decision(&fresh)))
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

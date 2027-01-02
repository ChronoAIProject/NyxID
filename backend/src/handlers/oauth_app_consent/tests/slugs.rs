use super::*;
use crate::{
    models::{org_membership, user_endpoint},
    test_utils::{test_membership, test_user_endpoint},
};

mod provisioning;

impl Fixture {
    async fn connection(&self, owner: &str, slug: &str, catalog: Option<&str>) -> String {
        let id = Uuid::new_v4().to_string();
        let endpoint = Uuid::new_v4().to_string();
        self.state
            .db
            .collection::<user_endpoint::UserEndpoint>(user_endpoint::COLLECTION_NAME)
            .insert_one(test_user_endpoint(
                &endpoint,
                owner,
                "Connection label",
                "https://example.com",
                None,
                catalog,
            ))
            .await
            .unwrap();
        self.state
            .db
            .collection::<user_service::UserService>(user_service::COLLECTION_NAME)
            .insert_one(test_user_service(
                &id, owner, slug, &endpoint, catalog, None,
            ))
            .await
            .unwrap();
        id
    }

    async fn defaults(&self, names: &[&str]) {
        self.state
            .db
            .collection::<Document>(oauth_client::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&self.client},
                doc! {"$set":{"default_service_catalog_slugs":names}},
            )
            .await
            .unwrap();
    }

    async fn default_connection(&self) -> String {
        let mut catalog = test_auto_connected_catalog_service();
        catalog.slug = "model".into();
        self.state
            .db
            .collection::<downstream_service::DownstreamService>(
                downstream_service::COLLECTION_NAME,
            )
            .insert_one(&catalog)
            .await
            .unwrap();
        self.defaults(&["model"]).await;
        self.connection(&self.owner, "my-model", Some(&catalog.id))
            .await
    }

    async fn propose(&self, names: &[&str]) -> (StatusCode, Value) {
        self.post(
            PREPARE,
            json!({"client_id":self.client,"service_ids":names}),
        )
        .await
    }

    async fn choose(&self, review: &Value, ids: &[&str]) -> StatusCode {
        self.post(ALLOW, json!({"review":review["review"],"service_ids":ids}))
            .await
            .0
    }

    async fn another_owner(&self, kind: user::UserType) -> String {
        let owner = Uuid::new_v4().to_string();
        self.state
            .db
            .collection::<user::User>(user::COLLECTION_NAME)
            .insert_one(test_user(&owner, kind))
            .await
            .unwrap();
        owner
    }
}

fn service<'a>(review: &'a Value, id: &str) -> &'a Value {
    review["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap()
}

#[tokio::test]
async fn a_mixed_link_defaults_only_the_catalog_connection_and_never_invents_a_choice() {
    let f = Fixture::new().await;
    let model = f.default_connection().await;
    let outside = f.connection(&f.owner, "outside", None).await;
    let (status, r) = f.propose(&["model", &model, "my-connection"]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(r["services"].as_array().unwrap().len(), 2);
    assert_eq!(
        service(&r, &model),
        &json!({"id":model,"slug":"my-model","name":"Connection label","preselected":true})
    );
    assert_eq!(service(&r, &f.service)["preselected"], false);
    assert_eq!(f.choose(&r, &[&outside]).await, StatusCode::CONFLICT);
    assert_eq!(f.choose(&r, &["my-connection"]).await, StatusCode::CONFLICT);
    assert!(f.grant().await.is_none());
    assert_eq!(f.choose(&r, &[&model]).await, StatusCode::NO_CONTENT);
    assert_eq!(
        f.grant().await.unwrap().allowed_service_ids,
        Some(vec![model])
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn an_id_and_its_direct_slug_offer_one_optional_connection() {
    let f = Fixture::new().await;
    let (status, review) = f.propose(&[&f.service, "my-connection"]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(review["services"].as_array().unwrap().len(), 1);
    assert_eq!(service(&review, &f.service)["preselected"], false);
    assert_eq!(f.choose(&review, &[]).await, StatusCode::NO_CONTENT);
    let grant = f.grant().await.unwrap();
    assert!(!grant.allow_all_services);
    assert_eq!(grant.allowed_service_ids, Some(vec![]));
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_personal_slug_matching_a_catalog_default_is_still_optional_even_after_approval() {
    let f = Fixture::new().await;
    let model = f.default_connection().await;
    let personal = f.connection(&f.owner, "model", None).await;
    let (_, r) = f.propose(&["model"]).await;
    assert_eq!(r["services"].as_array().unwrap().len(), 1);
    assert_eq!(service(&r, &personal)["preselected"], false);
    assert_eq!(f.choose(&r, &[&personal]).await, StatusCode::NO_CONTENT);
    for names in [["model", "my-model"], ["my-model", "model"]] {
        let (_, next) = f.propose(&names).await;
        assert_eq!(service(&next, &personal)["preselected"], false);
        assert_eq!(service(&next, &model)["preselected"], true);
    }
    // A disabled direct match cannot silently pick the catalog alias.
    f.state
        .db
        .collection::<Document>(user_service::COLLECTION_NAME)
        .update_one(doc! {"_id":&personal}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(f.propose(&["model"]).await.0, StatusCode::CONFLICT);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_renamed_or_disabled_connection_requires_a_new_review() {
    for (name, change) in [
        ("my-model", doc! {"slug":"renamed"}),
        ("model", doc! {"is_active":false}),
    ] {
        let f = Fixture::new().await;
        let original = f.default_connection().await;
        let (status, review) = f.propose(&[name]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(review["services"][0]["id"], original);
        assert_eq!(review["services"][0]["slug"], "my-model");

        f.state
            .db
            .collection::<Document>(user_service::COLLECTION_NAME)
            .update_one(doc! {"_id":&original}, doc! {"$set":change})
            .await
            .unwrap();
        let next = f.connection(&f.owner, name, None).await;
        let (status, fresh) = f.propose(&[name]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(fresh["services"][0]["id"], next);
        let (status, current) = f.propose(&[&original]).await;
        if name == "my-model" {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(current["services"][0]["slug"], "renamed");
            assert_eq!(
                current["services"][0]["name"],
                review["services"][0]["name"]
            );
        } else {
            assert_eq!(status, StatusCode::CONFLICT);
        }
        assert_eq!(f.choose(&review, &[&original]).await, StatusCode::CONFLICT);
        assert!(f.grant().await.is_none());
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn unknown_and_foreign_names_and_ids_return_the_same_complete_refusal() {
    let f = Fixture::new().await;
    let owner = f.another_owner(user::UserType::Person).await;
    let other = f.connection(&owner, "private-connection", None).await;
    let org = f.another_owner(user::UserType::Org).await;
    let shared = f.connection(&org, "team-private", None).await;
    f.state
        .db
        .collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
        .insert_one(test_membership(
            &org,
            &f.owner,
            org_membership::OrgRole::Member,
            Some(vec![]),
        ))
        .await
        .unwrap();
    let missing = f.propose(&["my-connection", "unknown-name"]).await;
    assert_eq!(missing.0, StatusCode::CONFLICT);
    assert_eq!(
        missing.1["message"],
        "This link names a service that is not available to you."
    );
    assert_eq!(missing.1["details"], json!({"service_unavailable":true}));
    assert!(!missing.1.to_string().contains("unknown-name"));
    assert!(missing.1.get("services").is_none() && missing.1.get("review").is_none());
    let absent_id = Uuid::new_v4().to_string();
    for name in [
        "private-connection",
        other.as_str(),
        "team-private",
        shared.as_str(),
        absent_id.as_str(),
    ] {
        assert_eq!(f.propose(&["my-connection", name]).await, missing);
    }
    assert!(f.grant().await.is_none());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn shared_service_shows_live_owner_and_losing_scope_invalidates_even_an_unchecked_row() {
    let f = Fixture::new().await;
    let org = f.another_owner(user::UserType::Org).await;
    let shared = f.connection(&org, "team-model", None).await;
    let memberships = f
        .state
        .db
        .collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME);
    let denied = f.propose(&["team-model"]).await;
    assert_eq!(denied.0, StatusCode::CONFLICT);
    let member = test_membership(&org, &f.owner, org_membership::OrgRole::Member, None);
    memberships.insert_one(&member).await.unwrap();
    let (status, r) = f.propose(&["my-connection", "team-model"]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        service(&r, &shared),
        &json!({"id":shared,"name":"Connection label","slug":"team-model","org_name":"Test Org","preselected":false})
    );
    assert!(service(&r, &f.service).get("org_name").is_none());
    memberships
        .update_one(
            doc! {"_id":&member.id},
            doc! {"$set":{"allowed_service_ids":[]}},
        )
        .await
        .unwrap();
    assert_eq!(f.choose(&r, &[&shared]).await, StatusCode::CONFLICT);
    assert!(f.grant().await.is_none());
    assert_eq!(f.choose(&r, &[&f.service]).await, StatusCode::CONFLICT);
    assert_eq!(f.propose(&["team-model"]).await, denied);
    assert!(f.grant().await.is_none());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn the_same_link_resolves_for_the_current_person_and_the_other_review_cannot_be_used() {
    let mut f = Fixture::new().await;
    let (_, first) = f.propose(&["my-connection"]).await;
    let other = f.another_owner(user::UserType::Person).await;
    let id = f.connection(&other, "my-connection", None).await;
    let login = token_service::create_session(&f.state.db, &other, None, None)
        .await
        .unwrap();
    f.cookie = login.session_token;
    let (_, second) = f.propose(&["my-connection"]).await;
    assert_eq!(second["services"][0]["id"], id);
    assert_ne!(first["services"][0]["id"], id);
    assert_eq!(f.choose(&first, &[&f.service]).await, StatusCode::CONFLICT);
    assert_eq!(f.propose(&[&f.service]).await.0, StatusCode::CONFLICT);
    assert_eq!(f.choose(&second, &[&id]).await, StatusCode::NO_CONTENT);
    assert!(f.grant().await.is_none());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn changing_the_app_changes_the_review_and_cannot_retarget_an_approval() {
    let f = Fixture::new().await;
    let db = &f.state.db;
    let model = f.default_connection().await;
    let (_, a) = f.propose(&["model"]).await;
    let clients = db.collection::<oauth_client::OauthClient>(oauth_client::COLLECTION_NAME);
    let mut other = clients
        .find_one(doc! {"_id":&f.client})
        .await
        .unwrap()
        .unwrap();
    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = "second-app".into();
    db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    other.id = Uuid::new_v4().to_string();
    other.client_name = "Second app".into();
    other.caller_service_id = Some(catalog.id);
    other.default_service_catalog_slugs.clear();
    clients.insert_one(&other).await.unwrap();
    let (_, b) = f
        .post(
            PREPARE,
            json!({"client_id":other.id,"service_ids":["model"]}),
        )
        .await;
    assert_eq!(b["client_name"], "Second app");
    assert_eq!(service(&b, &model)["preselected"], false);
    assert_eq!(service(&a, &model)["preselected"], true);
    // Both reviews are valid for this person. The signed decision from A
    // must reject B's claims, even though the same connection is in both.
    let (claims_b, _) = b["review"].as_str().unwrap().rsplit_once('.').unwrap();
    let (_, signature_a) = a["review"].as_str().unwrap().rsplit_once('.').unwrap();
    let altered = json!({"review":format!("{claims_b}.{signature_a}")});
    assert_eq!(f.choose(&altered, &[&model]).await, StatusCode::CONFLICT);
    for field in ["client_id", "client_name", "replaces_all", "services"] {
        let mut forged = json!({"review":a["review"],"service_ids":[]});
        forged[field] = json!(other.id);
        assert!(f.post(ALLOW, forged).await.0.is_client_error());
    }
    assert!(f.grant().await.is_none());
    assert_eq!(f.choose(&a, &[]).await, StatusCode::NO_CONTENT);
    assert!(
        consent_service::check_consent(db, &f.owner, &other.id, "")
            .await
            .unwrap()
            .is_none()
    );
    clients
        .update_one(doc! {"_id":&other.id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(f.choose(&b, &[&model]).await, StatusCode::CONFLICT);
    assert_eq!(
        f.post(
            PREPARE,
            json!({"client_id":other.id,"service_ids":["model"]})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn changing_the_defaults_or_the_catalog_between_open_and_press_requires_review() {
    let f = Fixture::new().await;
    f.default_connection().await;
    let (_, r) = f.propose(&["model"]).await;
    f.defaults(&[]).await;
    assert_eq!(f.choose(&r, &[]).await, StatusCode::CONFLICT);
    let (_, fresh) = f.propose(&["my-model"]).await;
    assert_eq!(fresh["services"][0]["preselected"], false);
    f.state
        .db
        .collection::<Document>(downstream_service::COLLECTION_NAME)
        .update_one(doc! {"slug":"model"}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(f.choose(&fresh, &[]).await, StatusCode::CONFLICT);
    assert_eq!(f.propose(&["my-model"]).await.0, StatusCode::CONFLICT);
    assert!(f.grant().await.is_none());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn the_limit_counts_the_whole_link_before_resolving_or_deduplicating() {
    let f = Fixture::new().await;
    let (status, r) = f.propose(&["my-connection"; 40]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(r["services"].as_array().unwrap().len(), 1);
    let (status, body) = f.propose(&["my-connection"; 41]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.get("review").is_none() && body.get("services").is_none());

    let connections: Vec<_> = (0..40)
        .map(|i| {
            test_user_service(
                &Uuid::new_v4().to_string(),
                &f.owner,
                &format!("model-{i}"),
                &Uuid::new_v4().to_string(),
                None,
                None,
            )
        })
        .collect();
    f.state
        .db
        .collection::<user_service::UserService>(user_service::COLLECTION_NAME)
        .insert_many(&connections)
        .await
        .unwrap();
    let mut names: Vec<_> = connections.iter().map(|c| c.slug.as_str()).collect();
    let (status, full) = f.propose(&names).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(full["services"].as_array().unwrap().len(), 40);
    names.push(names[0]);
    let (status, body) = f.propose(&names).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.get("review").is_none() && body.get("services").is_none());
    assert!(f.grant().await.is_none());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_stores_only_checked_connections_and_replay_cannot_change_them() {
    let f = Fixture::new().await;
    let model = f.default_connection().await;
    let extra = f.connection(&f.owner, "optional", None).await;
    for checked in [false, true] {
        consent_service::grant_consent_with_services(
            &f.state.db,
            &f.owner,
            &f.client,
            "openid profile email roles proxy",
            None,
        )
        .await
        .unwrap();
        let (_, r) = f.propose(&["my-model", "my-connection", "optional"]).await;
        assert_eq!(r["replaces_all"], true);
        assert_eq!(f.choose(&r, &[]).await, StatusCode::CONFLICT);
        let choices = if checked {
            vec![model.as_str(), extra.as_str()]
        } else {
            vec![extra.as_str()]
        };
        assert_eq!(f.choose(&r, &choices).await, StatusCode::NO_CONTENT);
        let mut expected = choices.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        expected.sort();
        assert_eq!(f.grant().await.unwrap().allowed_service_ids, Some(expected));
        assert_eq!(f.choose(&r, &choices).await, StatusCode::NO_CONTENT);
        assert_eq!(f.choose(&r, &[&f.service]).await, StatusCode::CONFLICT);
    }
    f.state.db.drop().await.unwrap();
}

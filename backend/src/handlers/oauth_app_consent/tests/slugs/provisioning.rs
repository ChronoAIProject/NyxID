use super::*;
use crate::models::downstream_service::{
    DownstreamService, PlatformKeyAudience, PlatformKeyConfig,
};

fn platform(slug: &str) -> DownstreamService {
    let mut service = test_auto_connected_catalog_service();
    service.slug = slug.into();
    service.name = slug.into();
    service.auth_method = "bearer".into();
    service.credential_encrypted = Uuid::new_v4().as_bytes().to_vec();
    service.platform_key = Some(PlatformKeyConfig {
        enabled: true,
        audience: PlatformKeyAudience::Public,
        ..Default::default()
    });
    service
}

#[tokio::test]
async fn parallel_first_reviews_connect_each_personal_default_once_and_allow_stores_the_list() {
    let f = Fixture::new().await;
    let db = &f.state.db;
    crate::db::ensure_service_pool_test_indexes(db)
        .await
        .unwrap();
    let rows = db.collection::<Document>(user_service::COLLECTION_NAME);
    rows.delete_one(doc! {"_id":&f.service}).await.unwrap();
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    let org = f.another_owner(user::UserType::Org).await;
    db.collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
        .insert_one(test_membership(
            &org,
            &f.owner,
            org_membership::OrgRole::Member,
            None,
        ))
        .await
        .unwrap();
    let mut restricted = platform("org-only");
    restricted.platform_key = Some(PlatformKeyConfig {
        enabled: true,
        audience: PlatformKeyAudience::Restricted,
        allowed_owner_ids: vec![org.clone()],
        ..Default::default()
    });
    let catalog = db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME);
    catalog
        .update_one(doc! {"slug":"autoplatform"}, doc! {"$set":{"slug":"cma"}})
        .await
        .unwrap();
    catalog
        .insert_many([
            platform("chrono-llm-public"),
            platform("ornn-api"),
            restricted,
        ])
        .await
        .unwrap();
    let names = ["chrono-llm-public", "cma", "ornn-api"];
    f.defaults(&names).await;
    assert_eq!(f.propose(&[]).await.0, StatusCode::OK);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    let ((a, review), (b, other)) = tokio::join!(f.propose(&names), f.propose(&names));
    assert_eq!((a, b), (StatusCode::OK, StatusCode::OK));
    assert_eq!(review["services"], other["services"]);
    assert_eq!(review["services"].as_array().unwrap().len(), names.len());
    assert_eq!(
        rows.count_documents(doc! {"user_id":&org}).await.unwrap(),
        0
    );
    let mut ids = Vec::new();
    for name in names {
        let row = rows
            .find_one(doc! {"user_id":&f.owner,"slug":name,"is_active":true})
            .await
            .unwrap()
            .unwrap();
        let id = row.get_str("_id").unwrap();
        assert_eq!(service(&review, id)["preselected"], true);
        ids.push(id.to_owned());
    }
    ids.sort();
    assert!(f.grant().await.is_none());
    // A further provisioning pass would also connect this new catalog entry.
    catalog.insert_one(platform("later")).await.unwrap();
    let (status, again) = f.propose(&names).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["services"], review["services"]);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 3);
    let choices: Vec<_> = ids.iter().map(String::as_str).collect();
    assert_eq!(f.choose(&again, &choices).await, StatusCode::NO_CONTENT);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 3);
    let grant = f.grant().await.unwrap();
    assert!(!grant.allow_all_services);
    assert_eq!(grant.allowed_service_ids, Some(ids));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_link_can_offer_a_new_connection_without_preselecting_it() {
    let f = Fixture::new().await;
    let (status, review) = f.propose(&["autoplatform"]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(review["services"][0]["slug"], "autoplatform");
    assert_eq!(review["services"][0]["preselected"], false);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_disabled_catalog_connection_keeps_its_id_and_stays_unavailable() {
    let f = Fixture::new().await;
    let id = f.default_connection().await;
    let db = &f.state.db;
    let rows = db.collection::<Document>(user_service::COLLECTION_NAME);
    let row = rows.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
    let catalog = row.get_str("catalog_service_id").unwrap();
    rows.update_one(doc! {"_id":&id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let missing = f.propose(&["model"]).await;
    assert_eq!(missing.0, StatusCode::CONFLICT);
    assert_eq!(missing, f.propose(&["missing"]).await);
    assert_eq!(
        rows.count_documents(doc! {"catalog_service_id":catalog})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rows.count_documents(doc! {"_id":id,"is_active":false})
            .await
            .unwrap(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_disabled_custom_connection_keeps_its_slug_beside_a_new_platform_connection() {
    let f = Fixture::new().await;
    let custom = f.connection(&f.owner, "autoplatform", None).await;
    let db = &f.state.db;
    let rows = db.collection::<Document>(user_service::COLLECTION_NAME);
    rows.update_one(
        doc! {"_id":&custom},
        doc! {"$set":{"is_active":false,"created_at":mongodb::bson::DateTime::from_millis(0)}},
    )
    .await
    .unwrap();

    let (status, review) = f.propose(&["autoplatform"]).await;
    assert_eq!(status, StatusCode::OK);
    let platform = rows
        .find_one(doc! {"user_id":&f.owner,"slug":"autoplatform","is_active":true})
        .await
        .unwrap()
        .unwrap();
    assert!(platform.get_str("catalog_service_id").is_ok());
    assert_eq!(review["services"].as_array().unwrap().len(), 1);
    assert_eq!(
        review["services"][0]["id"],
        platform.get_str("_id").unwrap()
    );
    assert!(f.grant().await.is_none());
    assert_eq!(f.propose(&[&custom]).await.0, StatusCode::CONFLICT);
    assert_eq!(
        rows.count_documents(doc! {"_id":custom,"slug":"autoplatform","is_active":false})
            .await
            .unwrap(),
        1
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn provider_lookup_failure_preserves_existing_connections_and_the_plain_refusal() {
    let f = Fixture::new().await;
    let db = &f.state.db;
    db.collection::<Document>(crate::models::provider_config::COLLECTION_NAME)
        .insert_one(doc! {"_id":"incomplete-provider"})
        .await
        .unwrap();
    let missing = f.propose(&["my-connection", "autoplatform"]).await;
    assert_eq!(missing.0, StatusCode::CONFLICT);
    assert_eq!(missing.1["message"], page::UNAVAILABLE);
    assert_eq!(missing.1["details"], json!({"service_unavailable":true}));
    let (status, review) = f.propose(&["my-connection"]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(review["services"][0]["id"], f.service);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn only_a_live_personal_session_and_registered_caller_can_connect_services() {
    use crate::mw::auth::AuthMethod;
    let f = Fixture::new().await;
    let db = &f.state.db;
    let rows = db.collection::<Document>(user_service::COLLECTION_NAME);
    rows.delete_one(doc! {"_id":&f.service}).await.unwrap();
    let mut headers = HeaderMap::new();
    let origin = url::Url::parse(&f.state.config.frontend_url)
        .unwrap()
        .origin()
        .ascii_serialization();
    headers.insert(header::ORIGIN, origin.parse().unwrap());
    for method in [AuthMethod::ApiKey, AuthMethod::AccessToken] {
        let mut auth = test_auth_user(&f.owner);
        auth.session_id = Some(f.sid.parse().unwrap());
        if method == AuthMethod::AccessToken {
            auth.oauth_client_id = Some("other-app".into());
        }
        auth.auth_method = method;
        let request = Request {
            client_id: f.client.clone(),
            service_ids: vec!["autoplatform".into()],
        };
        assert!(
            prepare(State(f.state.clone()), auth, headers.clone(), Json(request))
                .await
                .is_err()
        );
    }
    assert_eq!(
        f.post(
            PREPARE,
            json!({"client_id":"unknown","service_ids":["autoplatform"]})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let browser = Browser {
        user: f.owner.parse().unwrap(),
        sid: Uuid::new_v4(),
    };
    assert!(
        page::prepare(&f.state, browser, &f.client, &["autoplatform".into()])
            .await
            .is_err()
    );
    let clients = db.collection::<Document>(oauth_client::COLLECTION_NAME);
    for change in [
        doc! {"is_active":false},
        doc! {"is_active":true,"caller_service_id":null},
    ] {
        clients
            .update_one(doc! {"_id":&f.client}, doc! {"$set":change})
            .await
            .unwrap();
        assert_eq!(f.propose(&["autoplatform"]).await.0, StatusCode::CONFLICT);
    }
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    db.drop().await.unwrap();
}

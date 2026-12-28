use super::*;
use crate::{
    models::{
        downstream_service::{self, DownstreamService, PlatformKeyAudience, PlatformKeyConfig},
        provider_config, service_provider_requirement, user_endpoint, user_provider_token,
        user_service,
    },
    services::connect_link_service::tests::test_oauth_provider,
    test_utils::test_auto_connected_catalog_service,
};
use std::collections::BTreeSet;

fn catalog(slug: &str) -> DownstreamService {
    let mut s = test_auto_connected_catalog_service();
    s.slug = slug.into();
    s.service_category = "internal".into();
    s
}

async fn inventory(f: &fixtures::Fixture, person: Person, expected: &[&str]) {
    let chat = propose(&f.state, &f.chat, "inspect_workspace_setup", &json!({}))
        .await
        .unwrap();
    let page = human(&f.state, person, "", Request::Inventory)
        .await
        .unwrap();
    assert_eq!(chat["complete"], true);
    for (brief, full) in chat["services"]
        .as_array()
        .unwrap()
        .iter()
        .zip(page["services"].as_array().unwrap())
    {
        assert_eq!(brief["id"], full["id"]);
        assert_eq!(
            brief["operations"],
            json!(
                full["operations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|op| &op["name"])
                    .collect::<Vec<_>>()
            )
        );
    }
    let bot = chat["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "nyxbot")
        .unwrap();
    assert_eq!(bot["existing"]["all_services"], true);
    let ids: BTreeSet<_> = chat["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, expected.iter().copied().collect());
}

#[tokio::test]
async fn setup_lists_two_connections_and_only_live_platform_grants() {
    let (f, person) = fixture().await;
    let db = &f.state.db;
    let first = fixtures::connected(db, &f.owner, "one", "https://one.example.com").await;
    let second = fixtures::connected(db, &f.owner, "two", "https://two.example.com").await;
    let mut allowed = catalog("reports");
    allowed.platform_key = Some(PlatformKeyConfig {
        purpose: Default::default(),
        enabled: true,
        audience: PlatformKeyAudience::Restricted,
        allowed_owner_ids: vec![f.owner.clone()],
    });
    let mut denied = catalog("other");
    denied.platform_key = Some(PlatformKeyConfig {
        purpose: Default::default(),
        enabled: true,
        audience: PlatformKeyAudience::Restricted,
        allowed_owner_ids: vec![Uuid::new_v4().to_string()],
    });
    let disabled = catalog("disabled");
    let rows = db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME);
    rows.insert_many([&allowed, &denied, &disabled])
        .await
        .unwrap();
    let services = db.collection::<Document>(user_service::COLLECTION_NAME);
    let off = fixtures::connected(db, &f.owner, "disabled", "https://disabled.example.com").await;
    services
        .update_one(
            doc! {"_id":&off},
            doc! {"$set":{"is_active":false,"catalog_service_id":&disabled.id}},
        )
        .await
        .unwrap();

    // Older deletes retained the row without deleted_at, removing its endpoint.
    // The marker cannot block an independent live platform entitlement.
    let old = fixtures::connected(db, &f.owner, "old", "https://old.example.com").await;
    let remove = doc! {
        "$set":{"is_active":false,"catalog_service_id":&allowed.id},
        "$unset":{"deleted_at":1}
    };
    let prior = services
        .find_one_and_update(doc! {"_id":&old}, remove)
        .await
        .unwrap()
        .unwrap();
    db.collection::<Document>(user_endpoint::COLLECTION_NAME)
        .delete_one(doc! {"_id":prior.get_str("endpoint_id").unwrap()})
        .await
        .unwrap();
    inventory(&f, person, &[&first, &second, &allowed.id]).await;
    assert_eq!(
        services
            .count_documents(doc! {"user_id":&f.owner})
            .await
            .unwrap(),
        4
    );

    let mut p = plan(&f.chat.agent_id);
    p["agents"][1]["services"] = json!([{"id":first},{"id":allowed.id}]);
    let card = propose(&f.state, &f.chat, "draft_workspace", &json!({"plan":p}))
        .await
        .unwrap();
    db.collection::<Document>(downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&allowed.id},
            doc! {"$set":{"platform_key.allowed_owner_ids":[]}},
        )
        .await
        .unwrap();
    inventory(&f, person, &[&first, &second]).await;
    assert_eq!(
        human(
            &f.state,
            person,
            proposal_id(&card),
            confirm(&card, "writer")
        )
        .await
        .unwrap_err(),
        Error::Changed
    );
    for id in [&allowed.id, &denied.id, &off, &disabled.id, &old] {
        p["agents"][1]["services"][1] = json!({"id":id});
        assert_eq!(
            propose(&f.state, &f.chat, "draft_workspace", &json!({"plan":p}))
                .await
                .unwrap_err(),
            schema::issue("agents[1].services[1]", "unknown_service")
        );
    }
}

async fn require(db: &Database, service: &str, provider: &str, required: bool) {
    let now = bson::DateTime::now();
    let row = doc! {
        "_id":Uuid::new_v4().to_string(), "service_id":service, "provider_config_id":provider,
        "required":required, "injection_method":"bearer", "created_at":now, "updated_at":now
    };
    db.collection::<Document>(service_provider_requirement::COLLECTION_NAME)
        .insert_one(row)
        .await
        .unwrap();
}

#[tokio::test]
async fn setup_checks_delegated_providers_without_refresh_or_provisioning() {
    let (f, person) = fixture().await;
    let db = &f.state.db;
    let provider = test_oauth_provider();
    db.collection::<provider_config::ProviderConfig>(provider_config::COLLECTION_NAME)
        .insert_one(&provider)
        .await
        .unwrap();
    // The OpenAI and Slack seed shape. Neither requires a direct user credential.
    let mut delegated = catalog("llm-openai");
    delegated.provider_config_id = Some(provider.id.clone());
    let mut optional = catalog("optional");
    optional.provider_config_id = Some(provider.id.clone());
    let mut incomplete = catalog("unlinked");
    incomplete.provider_config_id = Some(provider.id.clone());
    let multiple = catalog("two-required");
    db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_many([&delegated, &optional, &multiple, &incomplete])
        .await
        .unwrap();
    require(db, &delegated.id, &provider.id, true).await;
    require(db, &optional.id, &provider.id, false).await;
    require(db, &multiple.id, &provider.id, true).await;
    require(db, &multiple.id, "absent", true).await;
    let tokens = db.collection::<Document>(user_provider_token::COLLECTION_NAME);
    let token = Uuid::new_v4().to_string();
    let other = Uuid::new_v4().to_string();
    let bytes = bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: vec![1],
    };
    tokens
        .insert_one(
            doc! {"_id":&token,"provider_config_id":&provider.id,"user_id":&other,
            "token_type":"oauth2","access_token_encrypted":bytes.clone(),"status":"active"},
        )
        .await
        .unwrap();
    inventory(&f, person, &[&optional.id]).await;
    tokens
        .update_one(doc! {"_id":&token}, doc! {"$set":{"user_id":&f.owner}})
        .await
        .unwrap();
    inventory(&f, person, &[&optional.id, &delegated.id]).await;
    tokens
        .update_one(doc! {"_id":&token}, doc! {"$set":{"status":"expired"}})
        .await
        .unwrap();
    inventory(&f, person, &[&optional.id]).await;
    tokens
        .update_one(
            doc! {"_id":&token},
            doc! {"$set":{"refresh_token_encrypted":bytes}},
        )
        .await
        .unwrap();
    inventory(&f, person, &[&optional.id, &delegated.id]).await;
    tokens
        .update_one(doc! {"_id":&token}, doc! {"$set":{"status":"revoked"}})
        .await
        .unwrap();
    inventory(&f, person, &[&optional.id]).await;
    // A non-expired API key also qualifies, including legacy byte arrays.
    tokens
        .update_one(
            doc! {"_id":&token},
            doc! {"$set":{"token_type":"api_key","api_key_encrypted":[1],"status":"active"}},
        )
        .await
        .unwrap();
    inventory(&f, person, &[&optional.id, &delegated.id]).await;
    tokens
        .update_one(
            doc! {"_id":&token},
            doc! {"$set":{"expires_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    inventory(&f, person, &[&optional.id]).await;
    assert_eq!(
        tokens
            .count_documents(doc! {"last_used_at":{"$exists":true}})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        db.collection::<Document>(user_service::COLLECTION_NAME)
            .count_documents(doc! {"user_id":&f.owner})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn setup_rechecks_automatic_connections_but_preserves_explicit_instances() {
    let (f, person) = fixture().await;
    let db = &f.state.db;
    let mut restricted = catalog("restricted");
    restricted.platform_key = Some(PlatformKeyConfig {
        purpose: Default::default(),
        enabled: true,
        audience: PlatformKeyAudience::Restricted,
        allowed_owner_ids: vec![f.owner.clone()],
    });
    let automatic = catalog("automatic");
    let direct = catalog("direct");
    db.collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_many([&restricted, &automatic, &direct])
        .await
        .unwrap();
    let mut ids = vec![];
    for s in [&restricted, &automatic, &direct] {
        let id = fixtures::connected(db, &f.owner, &s.slug, "https://example.com").await;
        let mut fields = doc! {"catalog_service_id":&s.id};
        if s.id != direct.id {
            fields.insert("source", user_service::AUTO_PROVISION_SOURCE);
        }
        db.collection::<Document>(user_service::COLLECTION_NAME)
            .update_one(doc! {"_id":&id}, doc! {"$set":fields})
            .await
            .unwrap();
        ids.push(id);
    }
    inventory(&f, person, &[&ids[0], &ids[1], &ids[2]]).await;
    db.collection::<Document>(downstream_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&restricted.id},
            doc! {"$set":{"platform_key.allowed_owner_ids":[]}},
        )
        .await
        .unwrap();
    for s in [&automatic, &direct] {
        require(db, &s.id, "missing", true).await;
    }
    inventory(&f, person, &[&ids[2]]).await;
}

#[tokio::test]
async fn setup_requires_usable_credential_material_on_a_direct_connection() {
    let (f, person) = fixture().await;
    let db = &f.state.db;
    let id = fixtures::connected(db, &f.owner, "pending", "https://example.com").await;
    let key = Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    let keys = db.collection::<Document>(crate::models::user_api_key::COLLECTION_NAME);
    let record = doc! {
        "_id":&key, "user_id":&f.owner, "label":"Pending", "credential_type":"oauth2",
        "status":"active", "connection_id":Uuid::new_v4().to_string(), "created_at":now, "updated_at":now
    };
    keys.insert_one(record).await.unwrap();
    db.collection::<Document>(user_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"api_key_id":&key,"auth_method":"bearer"}},
        )
        .await
        .unwrap();
    inventory(&f, person, &[]).await;
    keys.update_one(
        doc! {"_id":&key},
        doc! {"$set":{"access_token_encrypted":[1]}},
    )
    .await
    .unwrap();
    inventory(&f, person, &[&id]).await;
    keys.update_one(doc! {"_id":&key}, doc! {"$set":{"status":"revoked"}})
        .await
        .unwrap();
    inventory(&f, person, &[]).await;
}

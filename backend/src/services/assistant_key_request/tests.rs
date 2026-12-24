use super::*;
use crate::handlers::assistant_key_request as http;
use crate::services::{
    assistant_account_tools as tools,
    assistant_authority_tests::{Fixture, connected, orchestrator_fixture, ordinary_key},
    assistant_settings_service as settings,
};
use crate::test_utils::test_auth_user;
use axum::{
    Json,
    body::to_bytes,
    extract::{Path, State},
};
use mongodb::{IndexModel, options::IndexOptions};

const CREATE: &str = "nyxid__create_key_request";
const ROTATE: &str = "nyxid__request_key_rotation";

async fn mode(f: &Fixture, access_mode: AccessMode) {
    settings::update(
        &f.state.db,
        &f.owner,
        settings::Update {
            access_mode: Some(access_mode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}

async fn prepared(f: &Fixture, tool: &str, mut args: Value) -> String {
    let mut result = f.tools().execute(&f.auth, tool, &args).await;
    if result.is_error {
        assert_eq!(result.value["error"], "acknowledgement_required");
        let id = result.value["acknowledgement_id"].as_str().unwrap();
        acks::decide(&f.state.db, &f.owner, &f.row.id, id, true)
            .await
            .unwrap();
        args["acknowledgement_id"] = json!(id);
        result = f.tools().execute(&f.auth, tool, &args).await;
    }
    assert!(!result.is_error, "{:?}", result.value["error"]);
    assert_eq!(result.value["status"], "prepared");
    assert!(result.value.get("full_key").is_none());
    let url = url::Url::parse(result.value["url"].as_str().unwrap()).unwrap();
    assert_eq!(url.path(), "/keys");
    assert_eq!(url.query_pairs().count(), 2);
    url.query_pairs()
        .find(|(k, _)| k == "keyRequest")
        .unwrap()
        .1
        .into_owned()
}

#[tokio::test]
async fn empty_scope_review_is_read_only_and_only_owner_issues_once() {
    let f = orchestrator_fixture("key_request_empty").await;
    let db = &f.state.db;
    mode(&f, AccessMode::AskEveryTime).await;
    let before = key_service::list_api_keys(db, &f.owner)
        .await
        .unwrap()
        .len();
    let id = prepared(&f, CREATE, json!({"name":"Reporting"})).await;
    f.finish_turn(&f.row).await;
    let owner = test_auth_user(&f.owner);
    assert!(
        http::review(State(f.state.clone()), f.auth.clone(), Path(id.clone()))
            .await
            .is_err()
    );
    assert!(
        http::issue(
            State(f.state.clone()),
            f.auth.clone(),
            Path(id.clone()),
            Json(http::Issue {})
        )
        .await
        .is_err()
    );
    let other = test_auth_user(&Uuid::new_v4().to_string());
    assert!(
        http::issue(
            State(f.state.clone()),
            other,
            Path(id.clone()),
            Json(http::Issue {})
        )
        .await
        .is_err()
    );
    assert!(serde_json::from_value::<http::Issue>(json!({"allow_all_services":true})).is_err());
    let response = http::review(State(f.state.clone()), owner.clone(), Path(id.clone()))
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    let view: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(view["services"], json!([]));
    assert!(view.get("full_key").is_none());
    let pending = db
        .collection::<Document>(RECEIPTS)
        .find_one(doc! {"_id": &id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        key_service::list_api_keys(db, &f.owner)
            .await
            .unwrap()
            .len(),
        before
    );
    let post = || {
        http::issue(
            State(f.state.clone()),
            owner.clone(),
            Path(id.clone()),
            Json(http::Issue {}),
        )
    };
    let (a, b) = tokio::join!(post(), post());
    assert_ne!(a.is_ok(), b.is_ok());
    let response = a.or(b).unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    let result: Value = serde_json::from_slice(&body).unwrap();
    let secret = result["full_key"].as_str().unwrap();
    assert!(!secret.is_empty());
    let key = key_service::get_api_key(db, &f.owner, result["id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(key.scopes, "proxy");
    assert!(key.allowed_service_ids.is_empty() && key.allowed_node_ids.is_empty());
    assert!(!key.allow_all_nodes && !key.allow_all_services && !key.allow_auto_connected_services);
    assert_eq!(
        key.expires_at.unwrap(),
        bson::DateTime::from_chrono(key.created_at + Duration::days(90)).to_chrono()
    );
    assert_eq!(
        key_service::list_api_keys(db, &f.owner)
            .await
            .unwrap()
            .len(),
        before + 1
    );
    assert!(post().await.is_err());
    assert!(review(db, &f.owner, &id).await.is_err());
    let receipt = db
        .collection::<Document>(RECEIPTS)
        .find_one(doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.get_str("status").unwrap(), "completed");
    assert!(!receipt.contains_key("key_request"));
    // Simulate a process exit between committing the key and closing its receipt.
    db.collection::<Document>(RECEIPTS)
        .replace_one(doc! {"_id":&id}, pending)
        .await
        .unwrap();
    assert!(review(db, &f.owner, &id).await.is_err());
    assert!(post().await.is_err());
    for collection in [
        RECEIPTS,
        ACKS,
        crate::models::audit_log::COLLECTION_NAME,
        crate::models::assistant_message::COLLECTION_NAME,
        crate::models::assistant_conversation::COLLECTION_NAME,
    ] {
        let rows = db
            .collection::<Document>(collection)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert!(rows.iter().all(|row| !row.to_string().contains(secret)));
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn exact_personal_services_and_mode_are_rechecked_without_new_grants() {
    let f = orchestrator_fixture("key_request_access").await;
    let db = &f.state.db;
    db.collection::<Document>(RECEIPTS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id":1,"action":1,"action_request_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await
        .unwrap();
    let id = connected(db, &f.owner, "sample", "https://service.example.com").await;
    let foreign = connected(
        db,
        &Uuid::new_v4().to_string(),
        "other",
        "https://other.example.com",
    )
    .await;
    for invalid in [
        json!({"name":"Draft","allowed_service_ids":[foreign]}),
        json!({"name":"Draft","allowed_service_ids":[id,id]}),
        json!({"name":"Draft","allow_all_services":true}),
        json!({"name":"Draft","never_expires":true}),
    ] {
        let result = f.tools().execute(&f.auth, CREATE, &invalid).await;
        assert!(result.is_error && result.value.get("acknowledgement_id").is_none());
    }
    mode(&f, AccessMode::Autopilot).await;
    let args = json!({"name":"Draft","allowed_service_ids":[id]});
    let request = prepared(&f, CREATE, args.clone()).await;
    assert_eq!(prepared(&f, CREATE, args).await, request);
    assert_eq!(
        review(db, &f.owner, &request).await.unwrap().services,
        ["sample"]
    );
    mode(&f, AccessMode::Nyxmode).await;
    assert!(
        issue(db, &f.state.encryption_keys, &f.owner, &request)
            .await
            .is_err()
    );
    let confirmed = prepared(
        &f,
        CREATE,
        json!({"name":"Confirmed","allowed_service_ids":[id]}),
    )
    .await;
    let created = issue(db, &f.state.encryption_keys, &f.owner, &confirmed)
        .await
        .unwrap();
    assert_eq!(created.allowed_service_ids, std::slice::from_ref(&id));
    let permissions = f
        .tools()
        .execute(
            &f.auth,
            "nyxid__get_agent_key_operations",
            &json!({"api_key_id":created.id}),
        )
        .await;
    assert!(!permissions.is_error);
    let item = &permissions.value["items"][0];
    assert_eq!(item["service_id"], id);
    assert_eq!(item["all_operations"], true);
    assert!(item.get("rules").is_none() && item.get("inputs").is_none());
    assert!(!permissions.value.to_string().contains(&created.full_key));
    mode(&f, AccessMode::Autopilot).await;
    db.collection::<Document>(SERVICES)
        .update_one(doc! {"_id":&id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert!(
        issue(db, &f.state.encryption_keys, &f.owner, &request)
            .await
            .is_err()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn stale_or_managed_predecessors_cannot_rotate_and_replacement_preserves_scope() {
    let f = orchestrator_fixture("key_request_rotate").await;
    let db = &f.state.db;
    let args = |id: &str, version: i64| json!({"api_key_id":id,"state_version":version});
    let managed = f
        .tools()
        .execute(&f.auth, ROTATE, &args(&f.chat.api_key_id, 1))
        .await;
    assert!(managed.is_error && managed.value.get("acknowledgement_id").is_none());
    let key = ordinary_key(&f).await;
    let old = key_service::get_api_key(db, &f.owner, &key).await.unwrap();
    let request = prepared(&f, ROTATE, args(&key, old.state_version)).await;
    db.collection::<Document>(crate::models::api_key::COLLECTION_NAME)
        .update_one(doc! {"_id":&key}, doc! {"$inc":{"state_version":1_i64}})
        .await
        .unwrap();
    assert!(
        issue(db, &f.state.encryption_keys, &f.owner, &request)
            .await
            .is_err()
    );
    assert!(
        key_service::rotate_reserved_personal_key(
            db,
            &f.state.encryption_keys,
            &f.owner,
            &key,
            &Uuid::new_v4().to_string(),
            old.state_version
        )
        .await
        .is_err()
    );
    let request = prepared(&f, ROTATE, args(&key, old.state_version + 1)).await;
    assert_eq!(
        review(db, &f.owner, &request)
            .await
            .unwrap()
            .predecessor_id
            .as_ref(),
        Some(&key)
    );
    let post = || issue(db, &f.state.encryption_keys, &f.owner, &request);
    let (a, b) = tokio::join!(post(), post());
    assert_ne!(a.is_ok(), b.is_ok());
    let new = a.or(b).unwrap();
    assert_eq!(new.rotation_predecessor_id, Some(key.clone()));
    assert_eq!(new.expires_at, old.expires_at);
    assert_eq!(new.allow_all_services, old.allow_all_services);
    assert_eq!(new.allowed_service_ids, old.allowed_service_ids);
    assert!(key_service::get_api_key(db, &f.owner, &key).await.is_err());
    assert!(post().await.is_err());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn ticket_rejects_expiry_removed_approval_and_loss_of_thread_authority() {
    let f = orchestrator_fixture("key_request_expired").await;
    let db = &f.state.db;
    for change in ["expire", "card", "thread"] {
        let request = prepared(&f, CREATE, json!({"name":change})).await;
        match change {
            "expire" => {
                db.collection::<Document>(RECEIPTS)
                    .update_one(
                        doc! {"_id":&request},
                        doc! {"$set":{"key_request_expires_at":bson::DateTime::now()}},
                    )
                    .await
                    .unwrap();
            }
            "card" => {
                db.collection::<Document>(ACKS)
                    .delete_many(doc! {})
                    .await
                    .unwrap();
            }
            _ => {
                db.collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
                    .update_one(doc! {"_id":&f.row.id}, doc! {"$set":{"guest_turn":true}})
                    .await
                    .unwrap();
            }
        }
        assert!(
            issue(db, &f.state.encryption_keys, &f.owner, &request)
                .await
                .is_err()
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn private_owner_only_and_classification_is_closed() {
    let f = orchestrator_fixture("key_request_eligibility").await;
    use acks::OwnerActionClass::{Destructive, Read, Sensitive};
    for (tool, class) in [
        (CREATE, Sensitive),
        (ROTATE, Destructive),
        ("nyxid__get_agent_key_operations", Read),
    ] {
        assert_eq!(acks::known_action_class(tool, &json!({})), Some(class));
    }
    for lane in [
        "guest",
        "voice",
        "shared",
        "controlled",
        "workspace",
        "invocation",
        "automation",
        "channel",
    ] {
        let mut chat = f.chat.clone();
        match lane {
            "guest" => chat.guest = true,
            "voice" => chat.execution_voice_task = true,
            "shared" => chat.collaboration_thread = true,
            "controlled" => chat.invocation_controlled = true,
            "workspace" => chat.guild = Some(crate::services::guild::Authority::Report),
            "invocation" => chat.invocation_id = Some("invocation".into()),
            "automation" => chat.execution_unsupported = true,
            _ => chat.platform_thread = true,
        }
        assert!(
            tools::virtual_service(&chat)
                .endpoints
                .iter()
                .all(|e| !matches!(
                    e.name.as_str(),
                    "create_key_request" | "request_key_rotation"
                ))
        );
        assert!(
            prepare(
                &f.state.db,
                &chat,
                "create_key_request",
                &json!({"name":"sample"}),
                acks::Gate::AutoAllowed(acks::AutoAllowed {
                    class: Sensitive,
                    mode: AccessMode::Autopilot,
                    reason: "access_mode",
                })
            )
            .await
            .is_err()
        );
    }
    f.state.db.drop().await.unwrap();
}

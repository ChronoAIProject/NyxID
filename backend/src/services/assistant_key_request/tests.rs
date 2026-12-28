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

async fn prepared(f: &Fixture, tool: &str, args: Value) -> String {
    request_id(&prepare_result(f, tool, args).await)
}

async fn prepare_result(f: &Fixture, tool: &str, mut args: Value) -> Value {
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
    result.value
}

fn request_id(result: &Value) -> String {
    let url = url::Url::parse(result["url"].as_str().unwrap()).unwrap();
    assert_eq!(url.path(), "/keys");
    assert_eq!(url.query_pairs().count(), 2);
    url.query_pairs()
        .find(|(k, _)| k == "keyRequest")
        .unwrap()
        .1
        .into_owned()
}

#[tokio::test]
async fn legacy_empty_scope_review_is_read_only_and_only_owner_issues_once() {
    let f = orchestrator_fixture("key_request_empty").await;
    let db = &f.state.db;
    mode(&f, AccessMode::Autopilot).await;
    let before = key_service::list_api_keys(db, &f.owner)
        .await
        .unwrap()
        .len();
    // Simulate a reservation written by a pre-selection replica. The old
    // serialization must still reproduce its digest after loading.
    let old = json!({
        "conversation":f.chat.conversation_id, "credential":f.chat.api_key_id,
        "version":f.chat.key_version, "agent":f.chat.agent_id, "card":null,
        "arguments_digest":acks::arguments_digest(&json!({"name":"Reporting"})),
        "plan":{"Create":{"name":"Reporting","services":[]}}
    });
    let draft: Draft = serde_json::from_value(old.clone()).unwrap();
    assert_eq!(serde_json::to_value(&draft).unwrap(), old);
    let plan = Preparation {
        draft,
        summary: String::new(),
        arguments: Value::Null,
    };
    let result = plan
        .reserve(db, &f.chat, &f.state.config.frontend_url)
        .await
        .unwrap();
    let id = request_id(&result);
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
    assert!(review(&f.state, &f.owner, &id).await.is_err());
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
    assert!(review(&f.state, &f.owner, &id).await.is_err());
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
        review(&f.state, &f.owner, &request).await.unwrap().services,
        ["sample"]
    );
    mode(&f, AccessMode::Nyxmode).await;
    assert!(issue(&f.state, &f.owner, &request).await.is_err());
    let confirmed = prepared(
        &f,
        CREATE,
        json!({"name":"Confirmed","allowed_service_ids":[id]}),
    )
    .await;
    let created = issue(&f.state, &f.owner, &confirmed).await.unwrap();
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
    assert!(issue(&f.state, &f.owner, &request).await.is_err());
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
    let ack = db
        .collection::<Document>(ACKS)
        .find_one(doc! {"tool_name":ROTATE})
        .await
        .unwrap()
        .unwrap();
    let summary = ack.get_str("summary").unwrap();
    assert!(summary.contains(&old.name) && !summary.contains(&key));
    assert_eq!(
        ack.get_document("confirmation")
            .unwrap()
            .get_document("key_request")
            .unwrap()
            .get_str("name")
            .unwrap(),
        old.name
    );
    db.collection::<Document>(crate::models::api_key::COLLECTION_NAME)
        .update_one(doc! {"_id":&key}, doc! {"$inc":{"state_version":1_i64}})
        .await
        .unwrap();
    assert!(issue(&f.state, &f.owner, &request).await.is_err());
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
        review(&f.state, &f.owner, &request)
            .await
            .unwrap()
            .predecessor_id
            .as_ref(),
        Some(&key)
    );
    let post = || issue(&f.state, &f.owner, &request);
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
    let service = connected(db, &f.owner, "sample", "https://example.com").await;
    for change in ["expire", "card", "thread"] {
        let request = prepared(
            &f,
            CREATE,
            json!({"name":change,"services":[{"id":service,"all_operations":true}]}),
        )
        .await;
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
        assert!(issue(&f.state, &f.owner, &request).await.is_err());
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
                &f.state.node_ws_manager,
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

async fn published(f: &Fixture, slug: &str) -> (String, String, String) {
    use crate::{
        models::{
            downstream_service,
            service_endpoint::{self, EndpointRisk, PublicationState},
        },
        test_utils::{test_auto_connected_catalog_service, test_service_endpoint},
    };
    let db = &f.state.db;
    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = format!("{slug}-catalog");
    db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    let service = connected(db, &f.owner, slug, "https://example.com").await;
    db.collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id":&service},
            doc! {"$set":{"catalog_service_id":&catalog.id}},
        )
        .await
        .unwrap();
    let mut read = test_service_endpoint(&catalog.id, "find_posts", "POST", "/find");
    read.risk = Some(EndpointRisk::Read);
    let mut write = test_service_endpoint(&catalog.id, "publish_post", "GET", "/publish");
    write.risk = Some(EndpointRisk::Write);
    let mut paused = test_service_endpoint(&catalog.id, "hidden", "GET", "/hidden");
    paused.publication = PublicationState::Paused;
    db.collection::<service_endpoint::ServiceEndpoint>(service_endpoint::COLLECTION_NAME)
        .insert_many([&read, &write, &paused])
        .await
        .unwrap();
    (service, read.id, write.id)
}

#[test]
fn service_choices_are_bounded_closed_and_unambiguous() {
    let valid = |entries: Value| {
        tools::validate_arguments(
            "create_key_request",
            &json!({"name":"Reader","services":entries}),
        )
        .is_ok()
    };
    let mut entries = (0..MAX_SERVICES)
        .map(|n| json!({"id":format!("svc-{n}"),"read_only":true}))
        .collect::<Vec<_>>();
    assert!(valid(json!(entries)));
    entries.push(json!({"id":"overflow","read_only":true}));
    assert!(!valid(json!(entries)));
    for entry in [
        json!({"id":"svc","all_operations":false}),
        json!({"id":"svc","all_operations":true,"endpoint_ids":[]}),
        json!({"id":"svc","read_only":true,"rules":[]}),
        json!({"id":"svc","endpoint_ids":["one","one"]}),
        json!({"id":"svc","endpoint_ids":[""]}),
    ] {
        assert!(!valid(json!([entry])));
    }
    assert!(
        tools::validate_arguments(
            "create_key_request",
            &json!({"name":"Reader","allowed_service_ids":["one"],"_key_review":{}})
        )
        .is_err()
    );
}

#[tokio::test]
async fn empty_or_unusable_access_never_asks_and_guides_the_model() {
    let f = orchestrator_fixture("key_request_empty_new").await;
    let db = &f.state.db;
    crate::test_utils::set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let id = connected(db, &f.owner, "custom", "https://example.com").await;
    for args in [
        json!({"name":"Empty"}),
        json!({"name":"Empty","allowed_service_ids":[]}),
        json!({"name":"Empty","services":[]}),
        json!({"name":"Empty","services":[{"id":id,"endpoint_ids":[]}]}),
        json!({"name":"Empty","services":[{"id":id,"read_only":true,"all_operations":true}]}),
        json!({"name":"Empty","services":[{"id":id,"read_only":true}],"allowed_service_ids":[id]}),
        json!({"name":"Empty","services":[{"id":id,"all_operations":true},{"id":id,"read_only":true}]}),
    ] {
        let result = f.tools().execute(&f.auth, CREATE, &args).await;
        assert!(
            result.is_error
                && result.value["message"]
                    .as_str()
                    .unwrap()
                    .contains("Ask which services")
        );
    }
    let result = f
        .tools()
        .execute(
            &f.auth,
            CREATE,
            &json!({"name":"Reader","services":[{"id":id,"read_only":true}]}),
        )
        .await;
    assert!(
        result.is_error
            && result.value["message"]
                .as_str()
                .unwrap()
                .contains("No known read operations")
    );
    assert_eq!(
        db.collection::<Document>(ACKS)
            .count_documents(doc! {"tool_name":CREATE})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        db.collection::<Document>(RECEIPTS)
            .count_documents(doc! {"action":ACTION})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn one_auto_card_reviews_and_issues_only_the_compiled_operations() {
    let f = orchestrator_fixture("key_request_limits").await;
    let db = &f.state.db;
    mode(&f, AccessMode::Nyxmode).await;
    crate::test_utils::set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let (reader, read, _) = published(&f, "reports").await;
    let (editor, _, write) = published(&f, "posts").await;
    let all = connected(db, &f.owner, "files", "https://example.com").await;
    let excluded = connected(db, &f.owner, "unknown", "https://example.com").await;
    let list = "nyxid__list_my_services";
    let inventory = f
        .tools()
        .execute(&f.auth, list, &json!({"for_key":true}))
        .await;
    assert_eq!(inventory.value["total"], 4);
    let operations = f
        .tools()
        .execute(&f.auth, list, &json!({"for_key":true,"service_id":editor}))
        .await;
    assert_eq!(operations.value["total"], 2);
    assert!(
        operations.value["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == write)
    );
    let wrong = f
        .tools()
        .execute(
            &f.auth,
            CREATE,
            &json!({"name":"Wrong","services":[{"id":reader,"endpoint_ids":[write]}]}),
        )
        .await;
    assert!(wrong.is_error && wrong.value.get("acknowledgement_id").is_none());
    let result = prepare_result(
        &f,
        CREATE,
        json!({"name":"Reports","services":[
            {"id":reader,"read_only":true},{"id":editor,"endpoint_ids":[write]},
            {"id":all,"all_operations":true},{"id":excluded,"read_only":true}
        ]}),
    )
    .await;
    assert_eq!(result["excluded_no_known_reads"], json!(["unknown"]));
    let request = request_id(&result);
    let cards = db
        .collection::<crate::models::assistant_acknowledgement::AssistantAcknowledgement>(ACKS)
        .find(doc! {"tool_name":CREATE})
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert_eq!(cards.len(), 1);
    let card = cards[0]
        .confirmation
        .as_ref()
        .unwrap()
        .key_request
        .as_ref()
        .unwrap();
    let view = review(&f.state, &f.owner, &request).await.unwrap();
    assert_eq!(view.service_access.as_ref(), Some(&card.services));
    assert_eq!(view.services, ["reports", "posts", "files"]);
    assert_eq!(card.services[0].operations, ["find_posts (POST /find)"]);
    assert_eq!(card.services[1].operations, ["publish_post (GET /publish)"]);
    assert!(card.services[2].all_operations);
    assert!(card.services[3].read_only && card.services[3].operations.is_empty());
    let created = issue(&f.state, &f.owner, &request).await.unwrap();
    let key = key_service::get_api_key(db, &f.owner, &created.id)
        .await
        .unwrap();
    assert_eq!(
        key.allowed_service_ids,
        [reader.clone(), editor.clone(), all]
    );
    assert_eq!(key.assistant_operation_scopes.len(), 2);
    for (service, endpoint) in [(reader, read), (editor, write)] {
        let scope = &key.assistant_operation_scopes[&service];
        assert_eq!(scope.revision, 1);
        assert_eq!(scope.operations.len(), 1);
        assert_eq!(scope.operations[0].endpoint_id.as_ref(), Some(&endpoint));
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn recheck_before_acceptance_and_issue_and_never_insert_without_limits() {
    let f = orchestrator_fixture("key_request_changed").await;
    let db = &f.state.db;
    mode(&f, AccessMode::Nyxmode).await;
    crate::test_utils::set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let (service, read, _) = published(&f, "reports").await;
    let mut args = json!({"name":"Reader","services":[{"id":service,"read_only":true}]});
    let ask = f.tools().execute(&f.auth, CREATE, &args).await;
    let id = ask.value["acknowledgement_id"].as_str().unwrap();
    acks::decide(db, &f.owner, &f.row.id, id, true)
        .await
        .unwrap();
    let endpoints = db.collection::<Document>(crate::models::service_endpoint::COLLECTION_NAME);
    endpoints
        .update_one(doc! {"_id":&read}, doc! {"$set":{"path":"/new"}})
        .await
        .unwrap();
    args["acknowledgement_id"] = json!(id);
    mode(&f, AccessMode::Autopilot).await;
    let mut wider = args.clone();
    wider["services"] = json!([{"id":service,"all_operations":true}]);
    for retry in [&args, &wider] {
        let result = f.tools().execute(&f.auth, CREATE, retry).await;
        assert_eq!(result.value["error"], "acknowledgement_invalid");
    }
    mode(&f, AccessMode::Nyxmode).await;
    assert!(f.tools().execute(&f.auth, CREATE, &args).await.is_error);
    args.as_object_mut().unwrap().remove("acknowledgement_id");
    let request = prepared(&f, CREATE, args.clone()).await;
    endpoints
        .update_one(doc! {"_id":&read}, doc! {"$set":{"path":"/again"}})
        .await
        .unwrap();
    assert!(review(&f.state, &f.owner, &request).await.is_err());
    assert!(issue(&f.state, &f.owner, &request).await.is_err());
    let request = prepared(&f, CREATE, args).await;
    let reserved = load(db, &f.owner, &request)
        .await
        .unwrap()
        .receipt
        .resource_id;
    crate::test_utils::set_agent_operation_scopes_enabled(db, &f.owner, false).await;
    assert!(issue(&f.state, &f.owner, &request).await.is_err());
    crate::test_utils::set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let keys = crate::models::api_key::COLLECTION_NAME;
    db.run_command(doc!{"collMod":keys,"validator":{format!("assistant_operation_scopes.{service}"):{"$exists":false}}}).await.unwrap();
    assert!(matches!(
        issue(&f.state, &f.owner, &request).await,
        Err(AppError::DatabaseError(_))
    ));
    assert_eq!(
        db.collection::<Document>(keys)
            .count_documents(doc! {"_id":reserved})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

/// Give a connection its service's specification, as a catalog connection has.
async fn mount(f: &Fixture, service: &str, url: &str) {
    let db = &f.state.db;
    let row = db
        .collection::<Document>(SERVICES)
        .find_one(doc! {"_id":service})
        .await
        .unwrap()
        .unwrap();
    db.collection::<Document>(crate::models::user_endpoint::COLLECTION_NAME)
        .update_one(
            doc! {"_id":row.get_str("endpoint_id").unwrap()},
            doc! {"$set":{"openapi_spec_url":url}},
        )
        .await
        .unwrap();
}

fn specification(paths: Value) -> Value {
    json!({"openapi":"3.1.0","info":{"title":"Test","version":"1"},"paths":paths})
}

async fn key_operations(f: &Fixture, service: &str) -> Vec<Value> {
    let args = json!({"for_key":true,"service_id":service});
    let listed = f
        .tools()
        .execute(&f.auth, "nyxid__list_my_services", &args)
        .await;
    assert!(!listed.is_error, "{}", listed.value);
    listed.value["items"].as_array().unwrap().clone()
}

/// Which of these calls a key with this scope may make.
fn allowed(key: &ApiKey, service: &str, calls: &[(&str, &str)]) -> Vec<bool> {
    calls
        .iter()
        .map(|(method, path)| {
            crate::services::agent_operation_scope_service::authorize(
                &key.assistant_operation_scopes,
                service,
                None,
                None,
                method,
                &crate::services::proxy_authorization::CanonicalPath::from_mcp_literal(path)
                    .unwrap(),
                false,
                false,
            )
            .is_ok()
        })
        .collect()
}

#[tokio::test]
async fn a_mounted_specification_offers_the_stored_operations_of_the_same_route() {
    use crate::{
        models::service_endpoint::{self, ServiceEndpoint},
        test_utils::test_service_endpoint,
    };
    const URL: &str = "https://mounted.example.com/openapi.json";
    let f = orchestrator_fixture("key_request_mounted").await;
    let db = &f.state.db;
    mode(&f, AccessMode::Nyxmode).await;
    crate::test_utils::set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let (service, find, publish) = published(&f, "reports").await;
    let rows = db.collection::<ServiceEndpoint>(service_endpoint::COLLECTION_NAME);
    let catalog = rows
        .find_one(doc! {"_id":&find})
        .await
        .unwrap()
        .unwrap()
        .service_id;
    let list = test_service_endpoint(&catalog, "list_posts", "GET", "/posts");
    let refresh = test_service_endpoint(&catalog, "refresh", "GET", "/refresh");
    let gone = test_service_endpoint(&catalog, "gone", "GET", "/gone");
    let file = test_service_endpoint(&catalog, "file", "GET", "/files/{name}.json");
    rows.insert_many([&list, &refresh, &gone, &file])
        .await
        .unwrap();
    mount(&f, &service, URL).await;
    crate::services::api_docs_service::cache_test_spec(
        URL,
        Some(&f.owner),
        specification(json!({
            "/find":{"post":{"operationId":"other_name"}},
            "/publish":{"get":{}},
            "/posts":{"get":{"operationId":"posts"}, "post":{}},
            // This connection says that the call changes something.
            "/refresh":{"get":{"x-nyxid-changes-existing":true}},
            "/files/{name}.json":{"get":{}},
            "/hidden":{"get":{}},
            "/extra":{"get":{}}
        })),
    );
    let mut offered = key_operations(&f, &service)
        .await
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    offered.sort();
    let mut expected = [&find, &publish, &list.id, &refresh.id, &file.id].map(Clone::clone);
    expected.sort();
    assert_eq!(offered, expected);

    let args = json!({"name":"Reader","services":[{"id":service,"read_only":true}]});
    let request = prepared(&f, CREATE, args.clone()).await;
    let view = review(&f.state, &f.owner, &request).await.unwrap();
    let mut operations = view.service_access.unwrap()[0].operations.clone();
    operations.sort();
    assert_eq!(
        operations,
        ["find_posts (POST /find)", "list_posts (GET /posts)"]
    );
    let created = issue(&f.state, &f.owner, &request).await.unwrap();
    let key = key_service::get_api_key(db, &f.owner, &created.id)
        .await
        .unwrap();
    assert_eq!(key.allowed_service_ids, [service.as_str()]);
    let calls = [
        ("GET", "/posts"),
        ("POST", "/find"),
        ("POST", "/posts"),
        ("GET", "/publish"),
        ("GET", "/refresh"),
        ("GET", "/extra"),
    ];
    assert_eq!(
        allowed(&key, &service, &calls),
        [true, true, false, false, false, false]
    );

    // The person chose this one, and a stored operation that the connection
    // does not publish cannot be chosen.
    let choose = |id: &str| json!({"name":"One","services":[{"id":service,"endpoint_ids":[id]}]});
    let request = prepared(&f, CREATE, choose(&publish)).await;
    let created = issue(&f.state, &f.owner, &request).await.unwrap();
    let key = key_service::get_api_key(db, &f.owner, &created.id)
        .await
        .unwrap();
    assert_eq!(
        allowed(&key, &service, &calls),
        [false, false, false, true, false, false]
    );
    // The same request can use either picker's name or ID before approval.
    let services = crate::services::assistant_team_service::grant_catalog(
        db,
        &f.state.node_ws_manager,
        &f.owner,
        crate::services::mcp_service::ServiceScope::Unrestricted,
        &[],
    )
    .await
    .unwrap();
    let mounted = services
        .iter()
        .find(|s| s.service_id == service)
        .unwrap()
        .endpoints
        .iter()
        .find(|op| op.name == "posts")
        .unwrap();
    assert_ne!(mounted.endpoint_id, list.id);
    for selector in ["list_posts", "posts", mounted.endpoint_id.as_str()] {
        let resolved = access::resolve(
            db,
            &f.state.node_ws_manager,
            &f.owner,
            access::choices(&choose(selector)).unwrap(),
            true,
        )
        .await
        .unwrap();
        assert_eq!(resolved.choices[0].endpoint_ids, [list.id.as_str()]);
        assert_eq!(
            resolved.scopes[&service].operations[0].endpoint_id.as_ref(),
            Some(&list.id)
        );
    }
    let refused = f.tools().execute(&f.auth, CREATE, &choose(&gone.id)).await;
    assert!(refused.is_error && refused.value.get("acknowledgement_id").is_none());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn hosted_specifications_give_a_read_only_key_that_reads() {
    use crate::models::downstream_service::{COLLECTION_NAME, DownstreamService};
    let f = orchestrator_fixture("key_request_hosted").await;
    let db = &f.state.db;
    mode(&f, AccessMode::Nyxmode).await;
    crate::test_utils::set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let mut entries = Vec::new();
    for (slug, key) in [("api-github", "github"), ("api-twilio", "twilio")] {
        let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
        catalog.slug = slug.into();
        catalog.created_by = "system".into();
        db.collection::<DownstreamService>(COLLECTION_NAME)
            .insert_one(&catalog)
            .await
            .unwrap();
        let service = connected(db, &f.owner, key, "https://example.com").await;
        db.collection::<Document>(SERVICES)
            .update_one(
                doc! {"_id":&service},
                doc! {"$set":{"catalog_service_id":&catalog.id}},
            )
            .await
            .unwrap();
        let url = format!("https://api.example.com/api/v1/catalog-specs/{key}/openapi.json");
        mount(&f, &service, &url).await;
        entries.push(service);
    }
    crate::services::catalog_spec_sync::sync_seeded_service_endpoints(db)
        .await
        .unwrap();
    let services = entries
        .iter()
        .map(|id| json!({"id":id,"read_only":true}))
        .collect::<Vec<_>>();
    let request = prepared(&f, CREATE, json!({"name":"Reader","services":services})).await;
    let created = issue(&f.state, &f.owner, &request).await.unwrap();
    let key = key_service::get_api_key(db, &f.owner, &created.id)
        .await
        .unwrap();
    let github = &key.assistant_operation_scopes[&entries[0]].operations;
    assert!(github.len() > 15, "{}", github.len());
    assert!(github.iter().all(|op| op.endpoint_id.is_some()));
    assert_eq!(
        allowed(
            &key,
            &entries[0],
            &[
                ("GET", "/user"),
                ("POST", "/user/repos"),
                ("DELETE", "/user")
            ]
        ),
        [true, false, false]
    );
    // Its paths with a name before `.json` have no rule, so they stay out.
    let messages = "/2010-04-01/Accounts/AC1/Messages.json";
    assert_eq!(
        allowed(
            &key,
            &entries[1],
            &[
                ("GET", messages),
                ("POST", messages),
                ("GET", "/2010-04-01/Accounts/AC1/Messages/SM1.json"),
            ]
        ),
        [true, false, false]
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_service_without_stored_operations_uses_its_own_specification() {
    const URL: &str = "https://devices.example.com/openapi.json";
    let f = orchestrator_fixture("key_request_own_spec").await;
    let db = &f.state.db;
    mode(&f, AccessMode::Nyxmode).await;
    crate::test_utils::set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let service = connected(db, &f.owner, "devices", "https://devices.example.com").await;
    mount(&f, &service, URL).await;
    let publish = |extra: bool| {
        let mut paths = json!({
            "/devices":{"get":{"operationId":"devices"},"post":{"operationId":"add"}},
            "/devices/{id}":{"get":{},"delete":{}},
            "/reset":{"get":{"x-nyxid-changes-existing":true}},
            // A document from outside cannot say that a POST only reads.
            "/search":{"post":{"x-aevatar-tool":{"readOnly":true}}},
            "/files/{name}.json":{"get":{}}
        });
        if extra {
            paths["/secrets"] = json!({"get":{}});
        }
        crate::services::api_docs_service::cache_test_spec(
            URL,
            Some(&f.owner),
            specification(paths),
        );
    };
    publish(false);
    let args = json!({"name":"Reader","services":[{"id":service,"read_only":true}]});
    let request = prepared(&f, CREATE, args.clone()).await;
    let created = issue(&f.state, &f.owner, &request).await.unwrap();
    let key = key_service::get_api_key(db, &f.owner, &created.id)
        .await
        .unwrap();
    let calls = [
        ("GET", "/devices"),
        ("GET", "/devices/7"),
        ("POST", "/devices"),
        ("DELETE", "/devices/7"),
        ("GET", "/reset"),
        ("POST", "/search"),
        ("GET", "/files/a.json"),
        ("GET", "/secrets"),
    ];
    assert_eq!(
        allowed(&key, &service, &calls),
        [true, true, false, false, false, false, false, false]
    );

    let add = key_operations(&f, &service)
        .await
        .into_iter()
        .find(|e| e["method"] == "POST" && e["path"] == "/devices")
        .unwrap();
    let chosen = json!({"name":"Add","services":[{"id":service,"endpoint_ids":[add["name"]]}]});
    let request = prepared(&f, CREATE, chosen).await;
    let created = issue(&f.state, &f.owner, &request).await.unwrap();
    let key = key_service::get_api_key(db, &f.owner, &created.id)
        .await
        .unwrap();
    assert_eq!(
        allowed(&key, &service, &calls[..4]),
        [false, false, true, false]
    );
    let unknown = json!({"name":"No","services":[{"id":service,"endpoint_ids":["unknown"]}]});
    let refused = f.tools().execute(&f.auth, CREATE, &unknown).await;
    assert!(refused.is_error && refused.value.get("acknowledgement_id").is_none());

    // What the person reviewed is what the key gets.
    let request = prepared(&f, CREATE, args).await;
    publish(true);
    assert!(review(&f.state, &f.owner, &request).await.is_err());
    assert!(issue(&f.state, &f.owner, &request).await.is_err());
    db.drop().await.unwrap();
}

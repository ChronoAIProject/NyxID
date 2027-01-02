use super::*;
use crate::{
    models::{assistant_settings::AccessMode, org_membership::OrgRole, user::UserType},
    services::assistant_authority_tests::{Fixture, connected, orchestrator_fixture},
    test_utils,
};
use axum::http::HeaderMap;
use uuid::Uuid;

#[path = "assistant_service_execution_authority_tests.rs"]
mod authority_tests;
#[path = "assistant_service_execution_compaction_tests.rs"]
mod compaction;
#[path = "assistant_service_execution_compatibility_tests.rs"]
mod compatibility;
#[path = "assistant_service_execution_egress_tests.rs"]
mod egress;
#[path = "assistant_service_execution_journey_tests.rs"]
mod journeys;
#[path = "assistant_service_execution_managed_tests.rs"]
mod managed;
#[path = "assistant_service_execution_native_tests.rs"]
mod native;
#[path = "assistant_service_execution_receipt_tests.rs"]
mod receipts;
#[path = "assistant_service_execution_ssh_session_tests.rs"]
mod ssh_sessions;

#[path = "assistant_service_execution_instruction_tests.rs"]
mod instructions;
#[path = "assistant_service_execution_invocation_tests.rs"]
mod invocations;

async fn mode(f: &Fixture, mode: AccessMode) {
    super::super::assistant_settings_service::update(
        &f.state.db,
        &f.owner,
        super::super::assistant_settings_service::Update {
            access_mode: Some(mode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}
async fn org(f: &Fixture) -> String {
    let id = Uuid::new_v4().to_string();
    f.state
        .db
        .collection("users")
        .insert_one(test_utils::test_user(&id, UserType::Org))
        .await
        .unwrap();
    f.state
        .db
        .collection("org_memberships")
        .insert_one(test_utils::test_membership(
            &id,
            &f.owner,
            OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
    id
}
async fn catalog(f: &Fixture) -> String {
    let mut row = test_utils::test_auto_connected_catalog_service();
    row.inference = Some(crate::models::downstream_service::ServiceInference {
        wire_protocol: crate::models::downstream_service::InferenceWireProtocol::OpenaiCompletions,
        accepts_own_keys: true,
        model_list: true,
        realtime: false,
        voice: None,
    });
    let id = row.id.clone();
    f.state
        .db
        .collection("downstream_services")
        .insert_one(row)
        .await
        .unwrap();
    id
}
async fn connection(f: &Fixture, owner: &str, slug: &str, catalog: Option<&str>) -> String {
    let id = connected(&f.state.db, owner, slug, "https://example.com").await;
    if let Some(catalog) = catalog {
        f.state
            .db
            .collection::<Document>("user_services")
            .update_one(
                doc! {"_id": &id},
                doc! {"$set": {"catalog_service_id": catalog}},
            )
            .await
            .unwrap();
    }
    id
}
async fn choose(f: &Fixture, id: &str) {
    let mut row = scope(&f.chat).unwrap();
    row.insert(
        "expires_at",
        bson::DateTime::from_chrono(Utc::now() + Duration::minutes(10)),
    );
    let connection = super::super::user_service_service::find_user_service_by_id(&f.state.db, id)
        .await
        .unwrap()
        .unwrap();
    row.extend(doc! {"_id":Uuid::new_v4().to_string(),"kind":"selection","connection_id":id,
        "selection_source":"owner","owner_id":connection.user_id,"catalog_service_id":connection.catalog_service_id});
    f.state
        .db
        .collection::<Document>(COLLECTION)
        .insert_one(row)
        .await
        .unwrap();
}
async fn gate(
    f: &Fixture,
    id: &str,
    owner: &str,
    operation: &Value,
    ack: Option<&str>,
) -> Decision {
    check(
        &f.state.db,
        &f.state.node_ws_manager,
        &f.chat,
        id,
        owner,
        operation,
        acks::ActionFacts::of(acks::OwnerActionClass::Read),
        ack,
        "Read selected service",
        false,
        None,
        false,
        None,
    )
    .await
    .unwrap()
}
async fn allow(f: &Fixture, refusal: Value) -> String {
    let id = refusal["acknowledgement_id"].as_str().unwrap().to_owned();
    acks::decide(&f.state.db, &f.owner, &f.row.id, &id, true)
        .await
        .unwrap();
    id
}
async fn target(f: &Fixture, id: &str) -> super::super::proxy_service::ProxyTarget {
    super::super::proxy_service::resolve_proxy_target_by_user_service_id(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        id,
        None,
        None,
        super::super::proxy_service::ProxyExecutionContext::new(
            None,
            crate::mw::rate_limit::PlatformUserRateLimitPolicy::disabled(),
        ),
    )
    .await
    .unwrap()
    .unwrap()
    .target
}
async fn raw(
    f: &Fixture,
    id: &str,
    owner: &str,
    body: &[u8],
    ack: Option<&str>,
    headers: &HeaderMap,
) -> Decision {
    let mut auth = f.auth.clone();
    auth.assistant_chat = Some(std::sync::Arc::new(f.chat.clone()));
    check_http(
        &f.state,
        &auth,
        Some(id),
        Some(owner),
        &target(f, id).await,
        "POST",
        "/v1/chat/completions",
        None,
        body,
        ack,
        None,
        headers,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn voice_2083_allowed_personal_github_identity_read_never_creates_confirmation() {
    Box::pin(async {
        let f = orchestrator_fixture("voice_2083_allowed_read").await;
        let id = connection(&f, &f.owner, "api-github-pat", None).await;
        for setting in [
            AccessMode::Nyxmode,
            AccessMode::AskEveryTime,
            AccessMode::Autopilot,
        ] {
            mode(&f, setting).await;
            let decision = gate(
                &f,
                &id,
                &f.owner,
                &json!({"kind":"http","method":"GET","path":"/user"}),
                None,
            )
            .await;
            assert!(decision.refusal.is_none());
            assert!(decision.admission.is_some());
        }
        assert_eq!(
            f.state
                .db
                .collection::<Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
                .count_documents(doc! {"conversation_id":&f.row.id,"status":"pending"})
                .await
                .unwrap(),
            0
        );
        f.state.db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn legacy_org_reads_confirm_in_auto_and_ask_but_never_full_access() {
    let f = orchestrator_fixture("execution_mode_matrix").await;
    let owner = org(&f).await;
    let id = connection(&f, &owner, "org", None).await;
    let personal = connection(&f, &f.owner, "personal", None).await;
    for setting in [
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
        AccessMode::Autopilot,
    ] {
        mode(&f, setting).await;
        assert!(
            gate(&f, &personal, &f.owner, &json!({"path":"/read"}), None)
                .await
                .refusal
                .is_none()
        );
        let result = gate(
            &f,
            &id,
            &owner,
            &json!({"path":"/read","mode":format!("{setting:?}")}),
            None,
        )
        .await;
        assert_eq!(result.refusal.is_some(), setting != AccessMode::Autopilot);
    }
}

#[tokio::test]
async fn unrelated_custom_singletons_do_not_compete() {
    let f = orchestrator_fixture("execution_custom_groups").await;
    let a = connection(&f, &f.owner, "mail", None).await;
    let b = connection(&f, &f.owner, "github", None).await;
    assert!(
        gate(&f, &a, &f.owner, &json!({"path":"/mail"}), None)
            .await
            .refusal
            .is_none()
    );
    assert!(
        gate(&f, &b, &f.owner, &json!({"path":"/repos"}), None)
            .await
            .refusal
            .is_none()
    );
}

#[tokio::test]
async fn implicit_personal_success_defers_organization_inventory_until_needed() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    let mut f = orchestrator_fixture("implicit_inventory").await;
    let c = catalog(&f).await;
    let owner = org(&f).await;
    let personal = connection(&f, &f.owner, "personal", Some(&c)).await;
    let fallback = connection(&f, &owner, "organization", Some(&c)).await;
    let scans = Arc::new(AtomicUsize::new(0));
    let observed = scans.clone();
    let mut options =
        mongodb::options::ClientOptions::parse(test_utils::selected_test_database_uri())
            .await
            .unwrap();
    options.command_event_handler = Some(EventHandler::callback(move |event| {
        if let CommandEvent::Started(event) = event
            && event.command.get_str("find") == Ok("user_services")
            && let Ok(filter) = event.command.get_document("filter")
            && filter.get_str("user_id") == Ok(owner.as_str())
            && filter.contains_key("catalog_service_id")
        {
            observed.fetch_add(1, Ordering::SeqCst);
        }
    }));
    f.state.db = mongodb::Client::with_options(options)
        .unwrap()
        .database(f.state.db.name());
    let mut auth = f.auth.clone();
    auth.assistant_chat = Some(Arc::new(f.chat.clone()));
    let resolve = async || {
        Box::pin(resolution::resolve_implicit_for_request(
            &f.state, &auth, &c, None,
        ))
        .await
        .unwrap()
        .unwrap()
        .user_service_id
    };
    assert_eq!(resolve().await, personal);
    assert_eq!(scans.load(Ordering::SeqCst), 0);
    f.state
        .db
        .collection::<Document>("user_services")
        .update_one(doc! {"_id": &personal}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(resolve().await, fallback);
    assert_eq!(scans.load(Ordering::SeqCst), 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn personal_priority_stops_only_at_an_eligible_target() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{Arc, Mutex};
    let reads = Arc::new(Mutex::new([0_u32; 2]));
    let observed = reads.clone();
    let db = test_utils::connect_transaction_test_database_with_command_handler(
        "priority_discovery",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event {
                match event.command.get_str("find") {
                    Ok("org_memberships") => observed.lock().unwrap()[0] += 1,
                    Ok("service_preferences") => observed.lock().unwrap()[1] += 1,
                    _ => {}
                }
            }
        }),
    )
    .await;
    db.collection("users")
        .insert_one(test_utils::test_user("org", UserType::Org))
        .await
        .unwrap();
    db.collection("org_memberships")
        .insert_one(test_utils::test_membership(
            "org",
            "me",
            OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
    let service = |id: &str, owner: &str| {
        test_utils::test_user_service(id, owner, id, "endpoint", Some("catalog"), None)
    };
    let a = service("a", "me");
    let b = service("b", "me");
    let org = service("o", "org");
    let services = db.collection::<UserService>("user_services");
    services
        .insert_many([a.clone(), org.clone()])
        .await
        .unwrap();
    db.collection::<Document>("service_preferences").insert_one(doc! {
        "_id":"me","ordered":["o","b","a"],"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
    }).await.unwrap();
    let discover = async |target: &UserService, exclude: &str| {
        *reads.lock().unwrap() = [0, 0];
        let rows = resolution::priority_candidates(&db, "me", target, |row| row.id != exclude)
            .await
            .unwrap();
        let ids = rows.into_iter().map(|row| row.id).collect::<Vec<_>>();
        (ids, *reads.lock().unwrap())
    };
    let expected = |ids: &[&str], counts| {
        (
            ids.iter().map(|id| id.to_string()).collect::<Vec<_>>(),
            counts,
        )
    };
    // Counters cover membership discovery and saved order respectively.
    assert_eq!(discover(&a, "").await, expected(&["a"], [0, 0]));
    assert_eq!(discover(&b, "").await, expected(&["a", "o"], [1, 0]));
    services.insert_one(b.clone()).await.unwrap();
    assert_eq!(discover(&a, "").await, expected(&["b", "a"], [0, 1]));
    assert_eq!(discover(&a, "a").await, expected(&["b", "o"], [1, 0]));
    assert_eq!(discover(&org, "").await, expected(&["b", "a", "o"], [1, 1]));
    *reads.lock().unwrap() = [0, 0];
    let mut reversed = vec![org.clone(), a.clone()];
    resolution::order_candidates(&db, "me", &mut reversed, None)
        .await
        .unwrap();
    assert_eq!(reversed[0].id, a.id);
    for id in ["a", "o", "missing"] {
        let mut rows = vec![org.clone(), a.clone(), b.clone()];
        resolution::order_candidates(&db, "me", &mut rows, Some(id))
            .await
            .unwrap();
        if id == "missing" {
            assert!(rows.is_empty());
        } else {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, id);
        }
    }
    assert_eq!(*reads.lock().unwrap(), [0, 0]);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn saved_priority_and_human_selection_are_enforced_before_org_consent() {
    let f = orchestrator_fixture("execution_preference").await;
    let c = catalog(&f).await;
    let owner = org(&f).await;
    let a = connection(&f, &f.owner, "first", Some(&c)).await;
    let b = connection(&f, &f.owner, "second", Some(&c)).await;
    let o = connection(&f, &owner, "org", Some(&c)).await;
    f.state.db.collection::<Document>("service_preferences").insert_one(doc! {"_id":&f.owner,"ordered":[&b,&a,&o],"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
    let op = json!({"kind":"inference","model":"same","provider":c});
    assert_eq!(
        gate(&f, &a, &f.owner, &op, None).await.refusal.unwrap()["preferred_connection_id"],
        b
    );
    assert_eq!(
        gate(&f, &o, &owner, &op, None).await.refusal.unwrap()["preferred_connection_id"],
        b
    );
    choose(&f, &o).await;
    assert_eq!(
        gate(&f, &a, &f.owner, &op, None).await.refusal.unwrap()["error"],
        "service_selection_required"
    );
    mode(&f, AccessMode::Nyxmode).await;
    assert_eq!(
        gate(&f, &o, &owner, &op, None).await.refusal.unwrap()["error"],
        "acknowledgement_required"
    );
}

#[tokio::test]
async fn exact_consent_binds_body_headers_and_catalog_generation() {
    let f = orchestrator_fixture("execution_exact_binding").await;
    let owner = org(&f).await;
    let c = catalog(&f).await;
    let id = connection(&f, &owner, "org", Some(&c)).await;
    mode(&f, AccessMode::Nyxmode).await;
    let t = target(&f, &id).await;
    let mut op = http_operation(
        &t,
        "POST",
        "/v1/chat/completions",
        None,
        br#"{"model":"m","messages":[{"content":"original"}]}"#,
    );
    bind_headers(&mut op, &[("x-project".into(), "one".into())]);
    let ack = allow(&f, gate(&f, &id, &owner, &op, None).await.refusal.unwrap()).await;
    let mut changed = op.clone();
    bind_headers(&mut changed, &[("x-project".into(), "two".into())]);
    assert_eq!(
        gate(&f, &id, &owner, &changed, Some(&ack))
            .await
            .refusal
            .unwrap()["error"],
        "acknowledgement_invalid"
    );
    changed = op.clone();
    changed["body"] = json!("changed prompt");
    assert_eq!(
        gate(&f, &id, &owner, &changed, Some(&ack))
            .await
            .refusal
            .unwrap()["error"],
        "acknowledgement_invalid"
    );
    changed = op.clone();
    bind_headers(
        &mut changed,
        &[("x-http-method-override".into(), "DELETE".into())],
    );
    assert_eq!(
        gate(&f, &id, &owner, &changed, Some(&ack))
            .await
            .refusal
            .unwrap()["error"],
        "acknowledgement_invalid"
    );
    f.state
        .db
        .collection::<Document>("downstream_services")
        .update_one(doc! {"_id":&c}, doc! {"$set":{"forward_access_token":true}})
        .await
        .unwrap();
    assert_eq!(
        gate(&f, &id, &owner, &op, Some(&ack))
            .await
            .refusal
            .unwrap()["error"],
        "acknowledgement_invalid"
    );
}

#[tokio::test]
async fn held_resolution_cannot_be_authorized_by_a_fresh_database_digest() {
    let f = orchestrator_fixture("execution_held_drift").await;
    let id = connection(&f, &f.owner, "local", None).await;
    let actual = target(&f, &id).await;
    let service = super::super::user_service_service::get_user_service(&f.state.db, &f.owner, &id)
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>("user_endpoints")
        .update_one(
            doc! {"_id":service.endpoint_id},
            doc! {"$set":{"url":"https://changed.example"}},
        )
        .await
        .unwrap();
    assert!(
        verify_resolved(
            &f.state.db,
            &f.state.encryption_keys,
            &f.chat,
            &id,
            &actual,
            "GET",
            "/read"
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn real_connection_failure_qualifies_but_replacement_and_uncertain_write_do_not() {
    let f = orchestrator_fixture("execution_fallback").await;
    let c = catalog(&f).await;
    let a = connection(&f, &f.owner, "a", Some(&c)).await;
    let b = connection(&f, &f.owner, "b", Some(&c)).await;
    f.state.db.collection::<Document>("service_preferences").insert_one(doc! {"_id":&f.owner,"ordered":[&a,&b],"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
    let op = json!({"kind":"inference","provider":c,"path":"/read"});
    let admission = gate(&f, &a, &f.owner, &op, None).await.admission.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let error = reqwest::Client::new()
        .get(format!("http://{addr}/"))
        .send()
        .await
        .unwrap_err();
    assert!(error.is_connect());
    admission
        .transport_failure(
            &f.state.db,
            &f.chat,
            &super::super::proxy_service::ForwardRequestError::Transport(error),
        )
        .await
        .unwrap();
    assert!(gate(&f, &b, &f.owner, &op, None).await.refusal.is_none());
    admission
        .transport_failure(
            &f.state.db,
            &f.chat,
            &super::super::proxy_service::ForwardRequestError::OutcomeUnknown,
        )
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>("user_services")
        .update_one(doc! {"_id":&a}, doc! {"$inc":{"state_version":1_i64}})
        .await
        .unwrap();
    assert_eq!(
        gate(&f, &b, &f.owner, &op, None).await.refusal.unwrap()["error"],
        "service_priority_required"
    );
}

#[tokio::test]
async fn raw_model_consent_is_bounded_to_turn_model_and_semantic_headers() {
    let f = orchestrator_fixture("execution_model_grant").await;
    let owner = org(&f).await;
    let c = catalog(&f).await;
    let id = connection(&f, &owner, "model", Some(&c)).await;
    mode(&f, AccessMode::Nyxmode).await;
    let body = br#"{"model":"m","messages":[{"role":"user","content":"hello"}]}"#;
    let mut headers = HeaderMap::new();
    headers.insert(
        "traceparent",
        "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01"
            .parse()
            .unwrap(),
    );
    let ack = allow(
        &f,
        raw(&f, &id, &owner, body, None, &headers)
            .await
            .refusal
            .unwrap(),
    )
    .await;
    assert!(
        raw(&f, &id, &owner, body, Some(&ack), &headers)
            .await
            .refusal
            .is_none()
    );
    headers.insert(
        "traceparent",
        "00-5bf92f3577b34da6a3ce929d0e0e4736-10f067aa0ba902b7-01"
            .parse()
            .unwrap(),
    );
    assert!(
        raw(
            &f,
            &id,
            &owner,
            br#"{"model":"m","messages":[{"role":"tool","content":"result"}]}"#,
            None,
            &headers
        )
        .await
        .refusal
        .is_none()
    );
    assert!(
        raw(&f, &id, &owner, br#"{"model":"another"}"#, None, &headers)
            .await
            .refusal
            .is_some()
    );
    f.state
        .db
        .collection::<Document>("user_services")
        .update_one(doc! {"_id":&id}, doc! {"$inc":{"state_version":1_i64}})
        .await
        .unwrap();
    let mut auth = f.auth.clone();
    auth.assistant_chat = Some(std::sync::Arc::new(f.chat.clone()));
    assert!(
        check_http(
            &f.state,
            &auth,
            Some(&id),
            Some(&owner),
            &target(&f, &id).await,
            "POST",
            "/v1/chat/completions",
            None,
            body,
            None,
            None,
            &headers
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn personal_model_preserves_ask_mode_for_non_user_initiating_roles() {
    let f = orchestrator_fixture("execution_event_inference").await;
    let c = catalog(&f).await;
    let id = connection(&f, &f.owner, "model", Some(&c)).await;
    mode(&f, AccessMode::AskEveryTime).await;
    f.state
        .db
        .collection::<Document>("assistant_messages")
        .update_many(
            doc! {"conversation_id":&f.row.id,"role":"user"},
            doc! {"$set":{"role":"event","origin":"event"}},
        )
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(COLLECTION)
        .delete_many(doc! {"conversation_id":&f.row.id,"kind":"input_admission"})
        .await
        .unwrap();
    assert!(
        raw(
            &f,
            &id,
            &f.owner,
            br#"{"model":"m"}"#,
            None,
            &HeaderMap::new()
        )
        .await
        .refusal
        .is_none()
    );
}

#[tokio::test]
async fn automatic_receipts_require_clean_successful_completion() {
    let f = orchestrator_fixture("execution_auto_receipts").await;
    let owner = org(&f).await;
    let id = connection(&f, &owner, "org", None).await;
    mode(&f, AccessMode::Autopilot).await;
    for status in [200, 503] {
        let decision = gate(
            &f,
            &id,
            &owner,
            &json!({"path":"/read","status":status}),
            None,
        )
        .await;
        let response = axum::response::Response::builder()
            .status(status)
            .body(axum::body::Body::from("body"))
            .unwrap();
        let response = decision
            .finish_http(
                response,
                f.state.db.clone(),
                Some(f.chat.clone()),
                "GET",
                None,
            )
            .await;
        axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
    }
    assert_eq!(
        f.state
            .db
            .collection::<Document>("assistant_acknowledgements")
            .count_documents(doc! {"conversation_id":&f.row.id,"decided_by":"access_mode"})
            .await
            .unwrap(),
        1
    );
}

#[test]
fn owner_selector_accepts_inline_requests_and_bounds_only_the_reference() {
    for input in [
        "/service connection continue the search",
        "/service connection\nContinue the search",
        "/service\tconnection\tcontinue the search",
        "/service  connection \r\nContinue the search",
    ] {
        assert_eq!(owner_selector(input), Some("connection"), "{input:?}");
    }
    let longest = "a".repeat(128);
    assert_eq!(
        owner_selector(&format!("/service {longest} {}", "request ".repeat(100))),
        Some(longest.as_str())
    );
    for input in [
        "/service".to_owned(),
        "/service \t".to_owned(),
        "/service\nconnection".to_owned(),
        "/service-other connection".to_owned(),
        " /service connection".to_owned(),
        "> /service connection".to_owned(),
        "Quoted\n/service connection".to_owned(),
        format!("/service {} continue", "a".repeat(129)),
    ] {
        assert_eq!(owner_selector(&input), None, "{input:?}");
    }
}

#[test]
fn selector_is_leading_exact_and_header_binding_excludes_only_control_metadata() {
    assert_eq!(
        owner_selector("/service connection\nDo work"),
        Some("connection")
    );
    assert_eq!(owner_selector("Quoted /service connection"), None);
    let mut a = json!({});
    let mut b = json!({});
    bind_headers(
        &mut a,
        &[
            (ACK_HEADER.into(), "one".into()),
            ("x-account".into(), "same".into()),
        ],
    );
    bind_headers(
        &mut b,
        &[
            (ACK_HEADER.into(), "two".into()),
            ("x-account".into(), "same".into()),
        ],
    );
    assert_eq!(a, b);
    bind_headers(&mut b, &[("x-account".into(), "different".into())]);
    assert_ne!(a, b);
}

#[test]
fn held_execution_fingerprint_binds_credentials_within_the_process_and_preserves_pool_projection() {
    let mut target = super::super::proxy_service::ProxyTarget {
        platform_binding: false,
        apex_binding: None,
        catalog_is_public: false,
        catalog_slug: None,
        execution_request: None,
        execution_permission: None,
        credential_deferred: false,
        service: test_utils::test_auto_connected_catalog_service(),
        base_url: "https://example.invalid".into(),
        auth_method: "bearer".into(),
        auth_key_name: "Authorization".into(),
        credential: super::super::api_key_credential_service::generate_secret()
            .to_string()
            .into(),
        catalog_default_headers: Default::default(),
        user_service_default_headers: Vec::new(),
        ws_frame_injections: Vec::new(),
        connection_id: None,
        target_id: None,
        workspace_destinations_pending: false,
    };
    let held = execution_digest(&target);
    let pool = execution_projection_digest(&target, false);
    assert!(
        held == execution_digest(&target),
        "unchanged held authority"
    );
    assert!(pool == execution_projection_digest(&target, false));
    target.credential = super::super::api_key_credential_service::generate_secret()
        .to_string()
        .into();
    assert!(held != execution_digest(&target), "replacement must differ");
    assert!(pool == execution_projection_digest(&target, false));
    target.base_url.push_str("/different");
    assert!(pool != execution_projection_digest(&target, false));

    target.service.identity_include_principal = true;
    let principal = execution_digest(&target);
    let mut row = bson::to_document(&target.service).unwrap();
    for enabled in [false, true] {
        row.insert("identity_include_client", enabled);
        target.service = bson::from_document(row.clone()).unwrap();
        assert_eq!(execution_digest(&target) != principal, enabled);
    }
}

#[tokio::test]
async fn guest_1995_route_binding_uses_durable_credential_identity() {
    use crate::services::user_api_key_service::{CreateApiKeyParams, create_api_key};
    let f = orchestrator_fixture("guest_1995_durable_route").await;
    let id = connection(&f, &f.owner, "model-route", None).await;
    let credential = create_api_key(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        CreateApiKeyParams {
            label: "model route",
            credential_type: "bearer",
            credential: "test-only-model-key",
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "active",
            source: None,
            source_id: None,
        },
    )
    .await
    .unwrap();
    f.state.db.collection::<Document>("user_services").update_one(doc! {"_id":&id},
        doc! {"$set":{"api_key_id":&credential.id,"auth_method":"bearer","credential_binding":"user"}}).await.unwrap();
    let mut target = target(&f, &id).await;
    let operation = json!({"kind":"raw_inference","model":"test","input_admission":"first-turn"});
    let bound = guest_model::route(
        &f.state.db,
        &f.chat,
        &f.row.model,
        Some(&id),
        &target,
        &operation,
    )
    .await
    .unwrap();
    let mut next_chat = f.chat.clone();
    next_chat.api_key_id = Uuid::new_v4().to_string();
    let mut next_operation = operation.clone();
    next_operation["input_admission"] = json!("next-turn");
    // A different replica/turn must not depend on held credential MACs or
    // ephemeral refreshed token bytes. Explicit replacement advances the epoch.
    target.credential = "refreshed-token".to_owned().into();
    let next = guest_model::route(
        &f.state.db,
        &next_chat,
        &f.row.model,
        Some(&id),
        &target,
        &next_operation,
    )
    .await
    .unwrap();
    assert!(bound == next);
    f.state
        .db
        .collection::<Document>("user_api_keys")
        .update_one(
            doc! {"_id":&credential.id},
            doc! {"$inc":{"credential_epoch":1_i64}},
        )
        .await
        .unwrap();
    let replaced = guest_model::route(
        &f.state.db,
        &next_chat,
        &f.row.model,
        Some(&id),
        &target,
        &next_operation,
    )
    .await
    .unwrap();
    assert!(
        bound != replaced,
        "credential replacement requires owner establishment"
    );
    f.state.db.drop().await.unwrap();
}

#[test]
fn raw_inference_is_conservative_about_state_and_provider_effects() {
    let good = json!({"model":"test", "input":"hello", "store":false,
        "tools":[{"type":"function", "name":"lookup", "parameters":{"type":"object"}}]});
    assert!(stateless_inference("/v1/responses", &good));
    for (key, value) in [
        ("prompt", json!({"id":"pmpt_1"})),
        ("container", json!("cntr_1")),
        ("background", json!(true)),
        ("store", json!(true)),
        (
            "tools",
            json!([{"type":"mcp","server_url":"https://remote.example"}]),
        ),
        ("model", Value::Null),
        ("input", json!([{"type":"input_file","file_id":"file_1"}])),
    ] {
        let mut bad = good.clone();
        bad[key] = value;
        assert!(!stateless_inference("/v1/responses", &bad), "{key}");
    }
    let mut missing_storage = good;
    missing_storage.as_object_mut().unwrap().remove("store");
    assert!(!stateless_inference("/v1/responses", &missing_storage));
    assert!(!stateless_inference("/v1/responses", &json!([])));
}

#[test]
fn guest_1995_codex_correlation_metadata_is_stateless_but_provider_handles_are_not() {
    // Captured Codex 0.160.1 fields, as forwarded by NyxAgent's normal bridge.
    let body = json!({"model":"model","store":false,"input":"hello","stream":true,
        "include":["reasoning.encrypted_content"],"prompt_cache_key":"varies-by-session",
        "client_metadata":{"root_turn_id":"turn","session_id":"session","thread_id":"thread",
            "turn_id":"turn","x-codex-installation-id":"installation",
            "x-codex-turn-metadata":"{\"thread_id\":\"client-correlation\"}","x-codex-window-id":"window"}});
    assert!(stateless_model_transport("v1/responses", &body));
    assert!(
        stateless_inference("v1/responses", &body),
        "owner model transport is stateless too"
    );
    let unchanged = body.clone();
    assert!(stateless_model_transport("v1/responses", &body));
    assert_eq!(body, unchanged, "classification never mutates the request");
    assert!(!stateless_model_transport("v1/chat/completions", &body));
    for metadata in [
        json!({"conversation":"conv_provider"}),
        json!({"thread_id":{"id":"thread_provider"}}),
        json!({"thread_id":["thread_provider"]}),
        json!({"x-codex-turn-metadata":"x".repeat(8193)}),
        json!("arbitrary"),
        json!(null),
    ] {
        let mut bad = body.clone();
        bad["client_metadata"] = metadata;
        assert!(!stateless_model_transport("v1/responses", &bad));
    }
    for handle in [
        "thread_id",
        "conversation",
        "previous_response_id",
        "file_id",
    ] {
        let mut bad = body.clone();
        bad[handle] = json!("provider-resource");
        assert!(!stateless_model_transport("v1/responses", &bad));
        let mut bad = body.clone();
        bad["input"] = json!([{(handle):"provider-resource"}]);
        assert!(!stateless_model_transport("v1/responses", &bad));
    }
}

#[tokio::test]
async fn org_reads_require_instruction_in_every_access_mode() {
    let f = orchestrator_fixture("instruction_mode_matrix").await;
    instructions::activate(&f).await;
    let owner = org(&f).await;
    let id = connection(&f, &owner, "org", None).await;
    let personal = connection(&f, &f.owner, "personal", None).await;
    for setting in [
        AccessMode::Autopilot,
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
    ] {
        mode(&f, setting).await;
        assert!(
            gate(
                &f,
                &id,
                &owner,
                &json!({"method":"GET","path":"/read"}),
                None
            )
            .await
            .refusal
            .is_some()
        );
        assert!(
            gate(
                &f,
                &personal,
                &f.owner,
                &json!({"method":"GET","path":"/read"}),
                None
            )
            .await
            .refusal
            .is_none()
        );
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn precondition_2113_http_projection_binds_exact_approval_to_write_revision() {
    async fn write_gate(f: &Fixture, id: &str, operation: &Value, ack: Option<&str>) -> Decision {
        check(
            &f.state.db,
            &f.state.node_ws_manager,
            &f.chat,
            id,
            &f.owner,
            operation,
            acks::ActionFacts::of(acks::OwnerActionClass::Change),
            ack,
            "Update the selected rule",
            false,
            None,
            false,
            None,
        )
        .await
        .unwrap()
    }
    let f = orchestrator_fixture("execution_precondition_2113").await;
    let id = connection(&f, &f.owner, "conditional-write", None).await;
    mode(&f, AccessMode::AskEveryTime).await;
    let target = target(&f, &id).await;
    let projection = HttpProjection::default();
    for name in ["if-match", "if-unmodified-since"] {
        let mut headers = HeaderMap::new();
        headers.insert(name, "revision-one".parse().unwrap());
        let operation = |headers: &HeaderMap| {
            let mut op =
                http_operation(&target, "PATCH", "/rules/one", None, br#"{"enabled":true}"#);
            bind_headers(&mut op, &projection.headers(&target, headers));
            op
        };
        let original = operation(&headers);
        let ack = allow(
            &f,
            write_gate(&f, &id, &original, None).await.refusal.unwrap(),
        )
        .await;
        headers.insert(name, "revision-two".parse().unwrap());
        let changed = operation(&headers);
        assert_ne!(original, changed);
        assert_eq!(
            write_gate(&f, &id, &changed, Some(&ack))
                .await
                .refusal
                .unwrap()["error"],
            "acknowledgement_invalid"
        );
        headers.remove(name);
        let removed = operation(&headers);
        assert_ne!(original, removed);
        assert_eq!(
            write_gate(&f, &id, &removed, Some(&ack))
                .await
                .refusal
                .unwrap()["error"],
            "acknowledgement_invalid"
        );
        // A fresh approval authorizes the retried operation at its new revision.
        let new_ack = allow(
            &f,
            write_gate(&f, &id, &changed, None).await.refusal.unwrap(),
        )
        .await;
        assert!(
            write_gate(&f, &id, &changed, Some(&new_ack))
                .await
                .refusal
                .is_none()
        );
    }
}

#[test]
fn guest_model_2121_absent_preconditions_preserve_route_fingerprint() {
    use crate::models::downstream_service::{InferenceWireProtocol, ServiceInference};
    let mut service = test_utils::test_auto_connected_catalog_service();
    service.id = "test-model-catalog".into();
    service.inference = Some(ServiceInference {
        wire_protocol: InferenceWireProtocol::OpenaiCompletions,
        accepts_own_keys: true,
        model_list: true,
        realtime: false,
        voice: None,
    });
    let target = super::super::proxy_service::ProxyTarget {
        platform_binding: false,
        apex_binding: None,
        catalog_is_public: false,
        catalog_slug: None,
        execution_request: None,
        execution_permission: None,
        credential_deferred: false,
        service,
        base_url: "https://example.invalid".into(),
        auth_method: "bearer".into(),
        auth_key_name: "Authorization".into(),
        credential: "test-only-model-key".to_owned().into(),
        catalog_default_headers: Default::default(),
        user_service_default_headers: Vec::new(),
        ws_frame_injections: Vec::new(),
        connection_id: None,
        target_id: None,
        workspace_destinations_pending: false,
    };
    let headers = HeaderMap::from_iter([
        (
            axum::http::header::CONTENT_TYPE,
            "application/json".parse().unwrap(),
        ),
        (axum::http::header::ACCEPT, "*/*".parse().unwrap()),
    ]);
    let operation = |headers: &HeaderMap, model: &str| {
        let body =
            serde_json::to_vec(&json!({"model":model,"store":false,"input":"hello"})).unwrap();
        let mut route =
            request_identity::model_route_operation(&target, "POST", "responses", None, &body)
                .unwrap();
        bind_headers(
            &mut route,
            &HttpProjection::default().headers(&target, headers),
        );
        route
    };
    let original = operation(&headers, "gpt-6-astra");
    // Frozen pre-#2113 identity for the bridge's ordinary JSON/Accept headers.
    assert_eq!(
        original["headers"],
        "sha256:e383d1e648da73548f5163bf37478ebb24df62af7c576eb4934b2d8d8976b280"
    );
    assert_eq!(
        selection_fingerprint(&original),
        "sha256:345f6d1232ae1e109a566d4783bd73bea882008a4e641fd388caba3a4e80e5e9"
    );
    assert_ne!(
        selection_fingerprint(&operation(&headers, "model-after-policy-change")),
        selection_fingerprint(&original)
    );
    for (name, value) in [
        ("if-match", "\"revision-one\""),
        ("if-unmodified-since", "Wed, 21 Oct 2015 07:28:00 GMT"),
    ] {
        let mut conditional = headers.clone();
        conditional.insert(name, value.parse().unwrap());
        assert_ne!(
            selection_fingerprint(&operation(&conditional, "gpt-6-astra")),
            selection_fingerprint(&original)
        );
        conditional.remove(name);
        assert_eq!(operation(&conditional, "gpt-6-astra"), original);
    }
}

// At this point both the selection/input read and the owner/service read
// have completed, but neither the binding nor the live selection was checked.
tokio::task_local! {
    static MODEL_CHANGE: (&'static str, Document, Document);
}

pub(super) async fn after_model_owner_read(db: &Database) {
    if let Ok((collection, filter, change)) = MODEL_CHANGE.try_with(Clone::clone) {
        let update = db
            .collection::<Document>(collection)
            .update_one(filter, change)
            .await
            .unwrap();
        assert_eq!(update.modified_count, 1);
    }
}

#[tokio::test]
async fn model_decision_rechecks_selection_and_service_after_combined_reads() {
    for reselect in [true, false] {
        let f = orchestrator_fixture("model_decision_drift").await;
        let db = &f.state.db;
        let c = catalog(&f).await;
        let id = connection(&f, &f.owner, "first", Some(&c)).await;
        let other = connection(&f, &f.owner, "second", Some(&c)).await;
        choose(&f, &id).await;
        let change = if reselect {
            (
                COLLECTION,
                doc! {"kind":"selection","connection_id":&id},
                doc! {"$set":{"connection_id":&other}},
            )
        } else {
            (
                "user_services",
                doc! {"_id":&id},
                doc! {"$set":{"is_active":false}},
            )
        };
        let mut auth = f.auth.clone();
        auth.assistant_chat = Some(std::sync::Arc::new(f.chat.clone()));
        let held = target(&f, &id).await;
        let result = MODEL_CHANGE
            .scope(
                change,
                check_http(
                    &f.state,
                    &auth,
                    Some(&id),
                    Some(&f.owner),
                    &held,
                    "POST",
                    "/v1/chat/completions",
                    None,
                    br#"{"model":"m","messages":[{"role":"user","content":"hello"}]}"#,
                    None,
                    None,
                    &HeaderMap::new(),
                ),
            )
            .await;
        if reselect {
            let decision = result.unwrap();
            assert!(decision.admission.is_none());
            let refusal = decision.refusal.unwrap();
            assert_eq!(refusal["reason"], "wrong_connection");
            assert_eq!(refusal["selected_connection_id"], other);
        } else {
            assert!(matches!(result, Err(AppError::NotFound(_))));
            assert_eq!(
                db.collection::<Document>("user_services")
                    .count_documents(doc! {"_id":&id,"is_active":false})
                    .await
                    .unwrap(),
                1
            );
        }
        assert_eq!(
            db.collection::<Document>(COLLECTION)
                .count_documents(doc! {"kind":"model_consent"})
                .await
                .unwrap(),
            0
        );
        db.drop().await.unwrap();
    }
}

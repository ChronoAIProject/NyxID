use super::*;
use crate::handlers::credential_record_fixtures::set_catalog_credential;
use crate::{
    models::{assistant_settings::AccessMode, org_membership::OrgRole, user::UserType},
    services::{
        assistant_acknowledgement_service as acks,
        assistant_authority_tests::{Fixture, connected, orchestrator_fixture},
        assistant_nyxagent as engine,
        machine_integration_tests::{node, peer},
    },
    test_utils,
};
use bson::Document;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

async fn set_mode(f: &Fixture, mode: AccessMode) {
    crate::services::assistant_settings_service::update(
        &f.state.db,
        &f.owner,
        crate::services::assistant_settings_service::Update {
            access_mode: Some(mode),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}
async fn signed_call(
    f: &Fixture,
    node: &crate::models::node::Node,
    job: &str,
    slug: &str,
) -> AppResult<Response> {
    signed_call_body(f, node, job, slug, false).await
}
async fn signed_call_body(
    f: &Fixture,
    node: &crate::models::node::Node,
    job: &str,
    slug: &str,
    json_body: bool,
) -> AppResult<Response> {
    let row = f
        .state
        .db
        .collection::<Document>(JOBS)
        .find_one(doc! {"_id":job})
        .await?
        .unwrap();
    let mut parameters = json!({"job_id":job,"conversation_id":f.row.id,"runtime_id":node.machine.as_ref().unwrap().runtime_id,
        "method":"POST","path":format!("/s/{slug}/upload"),"headers":[["content-type",if json_body {"application/json"} else {"application/octet-stream"}]]});
    if let Ok(authority) = row.get_document("machine_authority") {
        parameters["authority_binding"] = json!({"context_id":authority.get_str("context_id").unwrap(),"revision":authority.get_i64("revision").unwrap(),"lease_id":authority.get_str("lease_id").unwrap()});
    }
    let mut request = nyxid_machine::Request {
        version: 1,
        authority: None,
        external_authority: None,
        request_id: uuid::Uuid::new_v4().to_string(),
        node_id: node.id.clone(),
        operation: nyxid_machine::Operation::ServiceCall,
        parameters,
        timestamp: chrono::Utc::now().timestamp(),
        nonce: uuid::Uuid::new_v4().to_string(),
        signature: String::new(),
    };
    let secret =
        node_service::get_node_signing_secret(&f.state.db, &f.state.encryption_keys, &node.id)
            .await?;
    request.signature = nyxid_machine::signing::sign(&request, &secret);
    let (sender, _receiver) = mpsc::channel(4);
    let session = Session::new(sender);
    let (upload, receiver) = mpsc::channel(2);
    upload
        .send(Ok(if json_body {
            br#"{"message":"hello"}"#.to_vec()
        } else {
            b"dynamic job upload".to_vec()
        }))
        .await
        .unwrap();
    upload.send(Ok(Vec::new())).await.unwrap();
    drop(upload);
    Box::pin(authorize_and_execute(
        &f.state, &session, &node.id, request, receiver,
    ))
    .await
}

#[tokio::test]
async fn actual_job_launch_detached_gateway_and_revocation_preserve_personal_platform_and_org_contracts()
 {
    for (kind, protected) in [
        ("personal", false),
        ("platform", false),
        ("org", false),
        ("personal", true),
        ("platform", true),
        ("org", true),
    ] {
        let f = orchestrator_fixture("job_service_policy_journey").await;
        if protected {
            let flags = crate::services::feature_flag_service::FlagTarget::User(f.owner.clone());
            crate::services::feature_flag_service::set_platform_override(
                &f.state.db,
                crate::services::feature_flag_service::ORG_INSTRUCTION_FLAG_KEY,
                &flags,
                true,
                &f.owner,
            )
            .await
            .unwrap();
        }
        let n = node(&f, &f.owner).await;
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_string("uploaded"))
            .mount(&server)
            .await;
        let owner = if kind == "org" {
            let org = uuid::Uuid::new_v4().to_string();
            f.state
                .db
                .collection("users")
                .insert_one(test_utils::test_user(&org, UserType::Org))
                .await
                .unwrap();
            f.state
                .db
                .collection("org_memberships")
                .insert_one(test_utils::test_membership(
                    &org,
                    &f.owner,
                    OrgRole::Admin,
                    None,
                ))
                .await
                .unwrap();
            org
        } else {
            f.owner.clone()
        };
        let slug = format!("job-{kind}");
        let id = if kind == "platform" {
            let mut catalog = test_utils::test_auto_connected_catalog_service();
            catalog.slug = slug.clone();
            catalog.base_url = server.uri();
            catalog.auth_method = "bearer".into();
            catalog.auth_key_name = "Authorization".into();
            catalog.platform_key = Some(crate::models::downstream_service::PlatformKeyConfig {
                purpose: Default::default(),
                enabled: true,
                audience: crate::models::downstream_service::PlatformKeyAudience::Public,
                allowed_owner_ids: vec![],
            });
            set_catalog_credential(
                &f.state.encryption_keys,
                &mut catalog,
                b"platform-test-credential",
            )
            .await;
            assert!(crate::services::platform_key_service::has_platform_key(
                &catalog
            ));
            let id = catalog.id.clone();
            f.state
                .db
                .collection("downstream_services")
                .insert_one(catalog)
                .await
                .unwrap();
            id
        } else {
            connected(&f.state.db, &owner, &slug, &server.uri()).await
        };
        let grant = if kind == "platform" {
            doc! {"$addToSet":{"allowed_platform_service_ids":&id}}
        } else {
            doc! {"$addToSet":{"allowed_service_ids":&id}}
        };
        f.state
            .db
            .collection::<Document>("api_keys")
            .update_one(doc! {"_id":&f.chat.api_key_id}, grant)
            .await
            .unwrap();
        set_mode(
            &f,
            if kind == "org" && !protected {
                AccessMode::Nyxmode
            } else {
                AccessMode::Autopilot
            },
        )
        .await;
        let chat = acks::for_key(&f.state.db, &f.owner, Some(&f.chat.api_key_id))
            .await
            .unwrap()
            .unwrap();
        let (task, mut requests) = peer(&f, &n, json!({"status":"running"})).await;
        let mut arguments =
            json!({"machine":n.id,"command":"consume service","services":[id],"timeout_secs":120});
        let mut result = Box::pin(crate::handlers::machine_tools::call(
            &f.state,
            &chat,
            "nyx__machine_exec",
            arguments.clone(),
        ))
        .await
        .unwrap_or_else(|error| panic!("{kind} job launch: {error:?}"));
        if kind == "org" {
            assert_eq!(result["error"], "acknowledgement_required");
            assert!(requests.try_recv().is_err());
            let ack = result["acknowledgement_id"].as_str().unwrap();
            let card = f
                .state
                .db
                .collection::<Document>("assistant_acknowledgements")
                .find_one(doc! {"_id":ack})
                .await
                .unwrap()
                .unwrap();
            assert!(
                card.get_str("summary")
                    .unwrap()
                    .contains("organization connection")
            );
            if protected {
                assert_eq!(
                    card.get_document("confirmation").unwrap().get_str("reason"),
                    Ok("org_connection")
                );
                assert_eq!(result["connection_id"], id);
                assert_eq!(result["connection"]["relation"], "organization");
                assert_eq!(
                    result["organization_connections"].as_array().unwrap().len(),
                    1
                );
                assert_eq!(result["connect_own"]["reason"], "custom_connection");
                assert_eq!(
                    card.get_document("connect_own").unwrap().get_str("reason"),
                    Ok("custom_connection")
                );
            }
            acks::decide(&f.state.db, &f.owner, &f.row.id, ack, true)
                .await
                .unwrap();
            arguments["acknowledgement_id"] = json!(ack);
            result = Box::pin(crate::handlers::machine_tools::call(
                &f.state,
                &chat,
                "nyx__machine_exec",
                arguments.clone(),
            ))
            .await
            .unwrap();
        }
        assert_eq!(result["status"], "running", "{kind}: {result}");
        let issued = requests.recv().await.unwrap();
        let job = issued.parameters["job_id"].as_str().unwrap().to_owned();
        if kind == "org" && protected {
            let replay = Box::pin(crate::handlers::machine_tools::call(
                &f.state,
                &chat,
                "nyx__machine_exec",
                arguments.clone(),
            ))
            .await;
            if let Ok(replay) = replay {
                assert_eq!(replay["error"], "acknowledgement_required");
            }
            assert!(requests.try_recv().is_err());
            let stored = f
                .state
                .db
                .collection::<Document>(JOBS)
                .find_one(doc! {"_id":&job})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                stored
                    .get_document("service_use")
                    .unwrap()
                    .get_i32("instruction_receipt_version"),
                Ok(1)
            );
        }
        if kind != "org" {
            Box::pin(crate::handlers::machine_tools::call(
                &f.state,
                &chat,
                "nyx__machine_exec",
                arguments,
            ))
            .await
            .unwrap();
            let second = requests.recv().await.unwrap();
            assert_ne!(issued.parameters["job_id"], second.parameters["job_id"]);
        }
        engine::finish_turn(
            &f.state.db,
            &f.row,
            &f.chat.api_key_id,
            &uuid::Uuid::new_v4().to_string(),
            &engine::TurnResult {
                text: "launched".into(),
                session_id: None,
                response_id: None,
                error: None,
            },
        )
        .await
        .unwrap();
        if kind == "org" && protected {
            f.state
                .db
                .collection::<Document>(JOBS)
                .update_one(
                    doc! {"_id":&job},
                    doc! {"$unset":{"service_use.instruction_receipt_version":""}},
                )
                .await
                .unwrap();
            assert!(signed_call(&f, &n, &job, &slug).await.is_err());
            assert!(server.received_requests().await.unwrap().is_empty());
            f.state
                .db
                .collection::<Document>(JOBS)
                .update_one(
                    doc! {"_id":&job},
                    doc! {"$set":{"service_use.instruction_receipt_version":1}},
                )
                .await
                .unwrap();
        }
        let response = signed_call(&f, &n, &job, &slug).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        if kind == "org" {
            f.state
                .db
                .collection::<Document>("user_services")
                .update_one(doc! {"_id":&id}, doc! {"$inc":{"state_version":1_i64}})
                .await
                .unwrap();
        } else if kind == "personal" {
            f.state
                .db
                .collection::<Document>("api_keys")
                .update_one(
                    doc! {"_id":&f.chat.api_key_id},
                    doc! {"$set":{"is_active":false}},
                )
                .await
                .unwrap();
        } else {
            let target = Box::pin(crate::services::proxy_service::resolve_proxy_target(
                &f.state.db,
                &f.state.encryption_keys,
                &f.owner,
                &id,
                crate::mw::rate_limit::PlatformUserRateLimitPolicy::disabled(),
            ))
            .await
            .unwrap();
            let persisted = f
                .state
                .db
                .collection::<crate::models::machine_job::MachineJob>(JOBS)
                .find_one(doc! {"_id":&job})
                .await
                .unwrap()
                .unwrap();
            let ingress = crate::services::machine_gateway_service::Ingress {
                declared_id: id.clone(),
                git: None,
                job: Some((&persisted).into()),
            };
            let held = crate::services::assistant_service_execution::HttpEgressGuard::for_proxy(
                None,
                Some(&ingress),
                &f.state.db,
                &f.state.encryption_keys,
                &target,
                "POST",
                "/upload",
            )
            .expect("catalog-only assistant job must have a final egress guard");
            held.revalidate().await.unwrap();
            f.state.db.collection::<Document>(JOBS).update_one(doc! {"_id":&job},doc! {"$set":{"expires_at":bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
            assert!(
                held.revalidate().await.is_err(),
                "held catalog authority must expire before send"
            );
        }
        assert!(signed_call(&f, &n, &job, &slug).await.is_err());
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        task.abort();
    }
}

#[tokio::test]
async fn job_plan_concurrent_claim_has_one_winner_and_fresh_identical_invocation_gets_new_id() {
    let f = orchestrator_fixture("job_plan_claim").await;
    let args = json!({"command":"pwd"});
    let plan =
        crate::services::assistant_job_service_use::prepare(&f.state, &f.chat, "node", &args, &[])
            .await
            .unwrap()
            .unwrap_or_else(|v| panic!("{v}"));
    let (a, b) = tokio::join!(plan.claim(&f.state.db), plan.claim(&f.state.db));
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    let next =
        crate::services::assistant_job_service_use::prepare(&f.state, &f.chat, "node", &args, &[])
            .await
            .unwrap()
            .unwrap_or_else(|v| panic!("{v}"));
    assert_ne!(plan.id, next.id);
}

#[tokio::test]
async fn execution_permission_machine_actual_http_has_one_send_and_fences_original_actor_task() {
    for global in [false, true] {
        use crate::services::execution_permission_dispatch::phase_b_tests as permissions;
        for outcome in ["covered", "gap", "prohibited"] {
            let f = orchestrator_fixture("phase_b_machine").await;
            permissions::enroll_cohort(&f.state.db, &f.owner, global).await;
            let root = permissions::task(&f.state.db, &f.row).await;
            permissions::legacy_review(&f.state, &f.owner).await;
            let n = node(&f, &f.owner).await;
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(200))
                .mount(&server)
                .await;
            let connection = connected(&f.state.db, &f.owner, "phase-b", &server.uri()).await;
            let chat = acks::for_key(&f.state.db, &f.owner, Some(&f.chat.api_key_id))
                .await
                .unwrap()
                .unwrap();
            let (peer, mut requests) = peer(&f, &n, json!({"status":"running"})).await;
            let mut args = json!({"machine":n.id,"command":"consume service","services":[connection],"timeout_secs":120});
            let mut result = crate::handlers::machine_tools::call(
                &f.state,
                &chat,
                "nyx__machine_exec",
                args.clone(),
            )
            .await
            .unwrap();
            if let Some(card) = result["acknowledgement_id"].as_str() {
                acks::decide(&f.state.db, &f.owner, &f.row.id, card, true)
                    .await
                    .unwrap();
                args["acknowledgement_id"] = json!(card);
                result = crate::handlers::machine_tools::call(
                    &f.state,
                    &chat,
                    "nyx__machine_exec",
                    args,
                )
                .await
                .unwrap();
            }
            assert_eq!(result["status"], "running", "{result}");
            let issued = requests.recv().await.unwrap();
            let id = issued.parameters["job_id"].as_str().unwrap();
            let job = f
                .state
                .db
                .collection::<crate::models::machine_job::MachineJob>(JOBS)
                .find_one(doc! {"_id":id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(job.execution_task.as_ref().unwrap().task, root.task);
            // Source turn has settled: no synthetic live turn is needed by service HTTP.
            engine::finish_turn(
                &f.state.db,
                &f.row,
                &f.row.credential_api_key_id,
                &uuid::Uuid::new_v4().to_string(),
                &engine::TurnResult {
                    text: "The job is running".into(),
                    session_id: None,
                    response_id: None,
                    error: None,
                },
            )
            .await
            .unwrap();
            f.state.db.collection::<Document>("service_approval_configs").insert_one(doc! {"_id":uuid::Uuid::new_v4().to_string(),"user_id":&f.owner,"service_id":&connection,"service_name":"Phase B","approval_required":true,"approval_mode":"per_request","rules":[],"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
            let channel =
                crate::services::notification_service::get_or_create_channel(&f.state.db, &f.owner)
                    .await
                    .unwrap();
            f.state
                .db
                .collection::<Document>("notification_channels")
                .update_one(
                    doc! {"_id":channel.id},
                    doc! {"$set":{"approval_timeout_secs":1}},
                )
                .await
                .unwrap();
            let auth = crate::services::machine_gateway_service::job_auth(&f.state.db, &job)
                .await
                .unwrap();
            if outcome != "gap" {
                let mut grant =
                    permissions::grant(&f.state, &auth, &connection, "POST", "/upload").await;
                grant
                    .execution
                    .as_mut()
                    .unwrap()
                    .v1
                    .as_mut()
                    .unwrap()
                    .operations
                    .operations[0]
                    .inputs = Some(nyxid_permissions::values::InputRules {
                    body: Some(nyxid_permissions::google::JsonShape::Exact {
                        value: json!({"message":"hello"}),
                    }),
                    ..Default::default()
                });
                if outcome == "prohibited" {
                    grant.execution.as_mut().unwrap().version = 99;
                }
                f.state
                    .db
                    .collection("approval_grants")
                    .insert_one(grant)
                    .await
                    .unwrap();
            }
            let response = signed_call_body(&f, &n, id, "phase-b", true).await;
            if outcome == "covered" {
                assert!(
                    response.as_ref().is_ok_and(|r| r.status().is_success()),
                    "{response:?}"
                );
            } else {
                assert!(
                    response.is_err() || response.as_ref().is_ok_and(|r| !r.status().is_success()),
                    "{response:?}"
                );
            }
            assert_eq!(
                server.received_requests().await.unwrap().len(),
                usize::from(outcome == "covered")
            );
            assert_eq!(
                f.state
                    .db
                    .collection::<Document>("approval_requests")
                    .count_documents(doc! {"execution_proposal":{"$ne":null}})
                    .await
                    .unwrap(),
                0
            );
            if outcome == "covered" {
                assert_eq!(
                    f.state
                        .db
                        .collection::<Document>("approval_requests")
                        .count_documents(doc! {})
                        .await
                        .unwrap(),
                    0
                );
                let mut foreign = job.clone();
                foreign.user_id = uuid::Uuid::new_v4().to_string();
                assert!(
                    crate::services::machine_gateway_service::job_auth(&f.state.db, &foreign)
                        .await
                        .is_err()
                );
                f.state
                    .db
                    .collection::<Document>("assistant_messages")
                    .update_one(
                        doc! {"_id":root.task.root_id},
                        doc! {"$set":{"execution_task.cancelled":true}},
                    )
                    .await
                    .unwrap();
                assert!(signed_call_body(&f, &n, id, "phase-b", true).await.is_err());
                assert_eq!(server.received_requests().await.unwrap().len(), 1);
            }
            peer.abort();
            f.state.db.drop().await.unwrap();
        }
    }
}

#[tokio::test]
async fn machine_gateway_session_rewrites_location_and_forwards_response_metadata() {
    use wiremock::matchers::path;

    let f = orchestrator_fixture("machine_gateway_session_headers").await;
    let n = node(&f, &f.owner).await;
    let server = MockServer::start().await;
    let origin = server.uri();

    Mock::given(method("GET"))
        .and(path("/api/v2/item"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("etag", "\"ticket77-v1\"")
                .insert_header("last-modified", "Wed, 21 Oct 2015 07:28:00 GMT")
                .insert_header("accept-ranges", "bytes")
                .insert_header("vary", "Accept-Encoding")
                .insert_header("expires", "Thu, 01 Dec 2030 16:00:00 GMT")
                .insert_header("content-language", "en-US")
                .insert_header("set-cookie", "sid=secret")
                .insert_header("www-authenticate", "Bearer realm=\"api\"")
                .insert_header("proxy-authenticate", "Basic")
                .insert_header("link", "<https://example.invalid/next>; rel=\"next\"")
                .set_body_string("payload"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/not-modified"))
        .respond_with(
            ResponseTemplate::new(304)
                .insert_header("etag", "\"ticket77-v1\"")
                .insert_header("cache-control", "public, max-age=60")
                .insert_header("vary", "Accept-Encoding")
                .insert_header("expires", "Thu, 01 Dec 2030 16:00:00 GMT"),
        )
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v2/partial"))
        .respond_with(
            ResponseTemplate::new(206)
                .insert_header("content-range", "bytes 65536-131088/131089")
                .insert_header("accept-ranges", "bytes")
                .set_body_string("chunk"),
        )
        .mount(&server)
        .await;
    for (route, status, location) in [
        ("loc-path-abs", 201, "/api/v2/tickets/727".to_owned()),
        (
            "loc-abs",
            201,
            format!("{origin}/api/v2/tickets/728?view=full"),
        ),
        ("loc-rel", 201, "tickets/729".to_owned()),
        ("loc-outside-base", 201, "/other/727".to_owned()),
        (
            "loc-prefix-collision",
            201,
            "/api/v20/tickets/727".to_owned(),
        ),
        ("loc-rel-escape", 201, "../other-service/secret".to_owned()),
        (
            "loc-ext-201",
            201,
            "https://files.example.invalid/ticket/727".to_owned(),
        ),
        (
            "loc-ext-302",
            302,
            "https://files.example.invalid/archive?sig=abc%2f%FF".to_owned(),
        ),
        (
            "loc-loopback-302",
            302,
            "http://127.0.0.1:54321/s/other/secret".to_owned(),
        ),
        (
            "loc-proto-rel-302",
            302,
            "//files.example.invalid/archive".to_owned(),
        ),
    ] {
        Mock::given(method("POST"))
            .and(path(format!("/api/v2/{route}")))
            .respond_with(
                ResponseTemplate::new(status).insert_header("location", location.as_str()),
            )
            .mount(&server)
            .await;
    }

    let slug = "tickets";
    let base_url = format!("{origin}/api/v2");
    let service_id = connected(&f.state.db, &f.owner, slug, &base_url).await;
    f.state
        .db
        .collection::<Document>("api_keys")
        .update_one(
            doc! {"_id": &f.chat.api_key_id},
            doc! {"$addToSet": {"allowed_service_ids": &service_id}},
        )
        .await
        .unwrap();
    set_mode(&f, AccessMode::Autopilot).await;
    let chat = acks::for_key(&f.state.db, &f.owner, Some(&f.chat.api_key_id))
        .await
        .unwrap()
        .unwrap();
    let (task, mut requests) = peer(&f, &n, json!({"status":"running"})).await;
    let result = Box::pin(crate::handlers::machine_tools::call(
        &f.state,
        &chat,
        "nyx__machine_exec",
        json!({"machine": n.id, "command": "curl", "services": [service_id], "timeout_secs": 120}),
    ))
    .await
    .unwrap();
    assert_eq!(result["status"], "running");
    let issued = requests.recv().await.unwrap();
    let job_id = issued.parameters["job_id"].as_str().unwrap().to_owned();
    let secret =
        node_service::get_node_signing_secret(&f.state.db, &f.state.encryption_keys, &n.id)
            .await
            .unwrap();
    let row = f
        .state
        .db
        .collection::<Document>(JOBS)
        .find_one(doc! {"_id": &job_id})
        .await
        .unwrap()
        .unwrap();
    let authority_binding = row.get_document("machine_authority").ok().map(|authority| {
        json!({
            "context_id": authority.get_str("context_id").unwrap(),
            "revision": authority.get_i64("revision").unwrap(),
            "lease_id": authority.get_str("lease_id").unwrap(),
        })
    });

    let (sender, outbound) = mpsc::channel(32);
    let session = Session::new(sender);

    struct SessionCaller<'a> {
        f: &'a Fixture,
        session: &'a Arc<Session>,
        outbound: mpsc::Receiver<NodeOutboundMessage>,
        node: &'a crate::models::node::Node,
        secret: &'a [u8],
        job_id: &'a str,
        authority_binding: &'a Option<serde_json::Value>,
    }

    impl SessionCaller<'_> {
        async fn call(
            &mut self,
            http_method: &str,
            gateway_path: &str,
        ) -> (u16, Vec<(String, String)>, Vec<u8>) {
            let id = uuid::Uuid::new_v4();
            let mut parameters = json!({
                "job_id": self.job_id,
                "conversation_id": self.f.row.id,
                "runtime_id": self.node.machine.as_ref().unwrap().runtime_id,
                "method": http_method,
                "path": gateway_path,
                "headers": [],
            });
            if let Some(binding) = self.authority_binding {
                parameters["authority_binding"] = binding.clone();
            }
            let mut req = nyxid_machine::Request {
                version: 1,
                authority: None,
                external_authority: None,
                request_id: id.to_string(),
                node_id: self.node.id.clone(),
                operation: nyxid_machine::Operation::ServiceCall,
                parameters,
                timestamp: chrono::Utc::now().timestamp(),
                nonce: uuid::Uuid::new_v4().to_string(),
                signature: String::new(),
            };
            req.signature = nyxid_machine::signing::sign(&req, self.secret);
            self.session
                .start(self.f.state.clone(), &self.node.id, req)
                .await;
            self.session
                .receive(Frame {
                    kind: Kind::GatewayUpload,
                    end: true,
                    id,
                    sequence: 0,
                    bytes: &[],
                })
                .await;
            let meta: serde_json::Value = loop {
                match self.outbound.recv().await.unwrap() {
                    NodeOutboundMessage::Text(text) => {
                        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
                        if v["type"] == "machine_service_response"
                            && v["request_id"] == id.to_string()
                        {
                            break v;
                        }
                    }
                    _ => continue,
                }
            };
            let status = meta["status"].as_u64().unwrap() as u16;
            let headers = meta["headers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    (
                        p[0].as_str().unwrap().to_owned(),
                        p[1].as_str().unwrap().to_owned(),
                    )
                })
                .collect();
            let mut body = Vec::new();
            loop {
                if let NodeOutboundMessage::Binary(bytes) = self.outbound.recv().await.unwrap() {
                    let frame = Frame::decode(&bytes).unwrap();
                    if frame.id != id {
                        continue;
                    }
                    assert_eq!(frame.kind, Kind::GatewayDownload);
                    body.extend_from_slice(frame.bytes);
                    if frame.end {
                        break;
                    }
                }
            }
            (status, headers, body)
        }
    }

    let mut caller = SessionCaller {
        f: &f,
        session: &session,
        outbound,
        node: &n,
        secret: &secret,
        job_id: &job_id,
        authority_binding: &authority_binding,
    };

    let (status, headers, body) = caller.call("GET", "/s/tickets/item").await;
    assert_eq!(status, 200);
    assert_eq!(body, b"payload");
    fn header_val<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
    assert_eq!(header_val(&headers, "etag"), Some("\"ticket77-v1\""));
    assert_eq!(
        header_val(&headers, "last-modified"),
        Some("Wed, 21 Oct 2015 07:28:00 GMT")
    );
    assert_eq!(header_val(&headers, "accept-ranges"), Some("bytes"));
    assert_eq!(header_val(&headers, "vary"), Some("Accept-Encoding"));
    assert_eq!(
        header_val(&headers, "expires"),
        Some("Thu, 01 Dec 2030 16:00:00 GMT")
    );
    assert_eq!(header_val(&headers, "content-language"), Some("en-US"));
    for forbidden in [
        "set-cookie",
        "www-authenticate",
        "proxy-authenticate",
        "link",
    ] {
        assert_eq!(
            header_val(&headers, forbidden),
            None,
            "server hop must drop {forbidden}"
        );
    }

    let (status, headers, body) = caller.call("GET", "/s/tickets/not-modified").await;
    assert_eq!(status, 304);
    assert!(body.is_empty());
    assert_eq!(
        header_val(&headers, "cache-control"),
        Some("private, max-age=60")
    );
    assert_eq!(header_val(&headers, "cdn-cache-control"), Some("no-store"));
    assert_eq!(
        header_val(&headers, "cloudflare-cdn-cache-control"),
        Some("no-store")
    );
    assert_eq!(header_val(&headers, "etag"), Some("\"ticket77-v1\""));
    assert_eq!(header_val(&headers, "vary"), Some("Accept-Encoding"));

    let (status, headers, body) = caller.call("GET", "/s/tickets/partial").await;
    assert_eq!(status, 206);
    assert_eq!(body, b"chunk");
    assert_eq!(
        header_val(&headers, "content-range"),
        Some("bytes 65536-131088/131089")
    );
    assert_eq!(header_val(&headers, "accept-ranges"), Some("bytes"));

    for (route, expected_status, expected_location) in [
        ("loc-path-abs", 201, Some("/s/tickets/tickets/727")),
        ("loc-abs", 201, Some("/s/tickets/tickets/728?view=full")),
        ("loc-rel", 201, Some("/s/tickets/tickets/729")),
        ("loc-outside-base", 201, None),
        ("loc-prefix-collision", 201, None),
        ("loc-rel-escape", 201, None),
        ("loc-ext-201", 201, None),
        (
            "loc-ext-302",
            302,
            Some("https://files.example.invalid/archive?sig=abc%2f%FF"),
        ),
        ("loc-loopback-302", 302, None),
        ("loc-proto-rel-302", 302, None),
    ] {
        let (status, headers, _) = caller.call("POST", &format!("/s/tickets/{route}")).await;
        assert_eq!(status, expected_status, "route={route}");
        assert_eq!(
            header_val(&headers, "location"),
            expected_location,
            "route={route} headers={headers:?}"
        );
    }

    session.close().await;
    task.abort();
    f.state.db.drop().await.unwrap();
}

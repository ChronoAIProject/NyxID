//! Review regressions exercise Axum extraction and the real typed MCP builder.
use super::*;

async fn typed_request(f: &Fixture, slug: &str, operation: &str, range: &str) -> (bool, String) {
    typed_request_for_book(f, slug, operation, range, "book").await
}

async fn typed_request_for_book(
    f: &Fixture,
    slug: &str,
    operation: &str,
    range: &str,
    book: &str,
) -> (bool, String) {
    let mut arguments = json!({"spreadsheetId":book,"range":range,"body":{}});
    if operation != "sheets_clear_values" {
        arguments["valueInputOption"] = json!("RAW");
        arguments["body"] = json!({"values":[["reviewed","value"]]});
    }
    let response = f
        .router()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("x-api-key", &f.raw)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":format!("{slug}__{operation}"),"arguments":arguments}})
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let rpc: Value = serde_json::from_slice(&bytes).unwrap();
    assert!(rpc.get("error").is_none(), "{rpc}");
    (
        rpc["result"]["isError"] != true,
        rpc["result"]["content"][0]["text"].as_str().unwrap().into(),
    )
}

#[tokio::test]
async fn reviewed_typed_sheets_custom_methods_and_absolute_ranges_replay_and_repeat_exactly() {
    for (slug, product) in [
        ("api-google-workspace", GoogleProduct::Workspace),
        ("api-google-sheets", GoogleProduct::Sheets),
    ] {
        for (operation, method, suffix, range) in [
            (
                "sheets_append_values",
                "POST",
                ":append",
                "Acceptance!A1:B1",
            ),
            ("sheets_clear_values", "POST", ":clear", "Acceptance!A1:B1"),
            ("sheets_update_values", "PUT", "", "Acceptance!$A$1:$B$1"),
        ] {
            for choice in ["operation", "persistent"] {
                let (mut f, row) = assistant("reviewed_typed_sheets_paths").await;
                configure(&mut f, slug, product).await;
                let echo = Echo::start().await;
                proxy_service::TARGET_HTTP_CLIENT_BUILDER
                    .scope(echo.client_builder.clone(), async {
                        let initial = typed_request(&f, slug, operation, range).await;
                        assert!(!initial.0, "{}", initial.1);
                        let request = proposal(&f).await;
                        let p = proposals::proposal(&request).unwrap();
                        let scoped = &p.contract.operations.operations[0];
                        assert!(
                            scoped
                                .rule
                                .path_template
                                .ends_with(&format!("{{range}}{suffix}"))
                        );
                        assert_eq!(
                            scoped.inputs.as_ref().unwrap().path["range"],
                            nyxid_permissions::ValueRule::Exact {
                                value: json!(range)
                            }
                        );
                        assert!(echo.calls.lock().unwrap().is_empty());
                        proposals::decide(
                            &f.state,
                            &f.owner,
                            &request.id,
                            &decision(&request, choice),
                        )
                        .await
                        .unwrap();
                        finish(&f, &row, "Waiting for permission").await;
                        let resumed = event_turn(&f, &row).await;
                        let receipt = resume(&f, &resumed).await;
                        assert!(receipt.contains("HTTP 200"), "{receipt}");
                        let expected = format!(
                            "{method} /v4/spreadsheets/book/values/{}{suffix}{} HTTP/1.1",
                            urlencoding::encode(range),
                            if operation == "sheets_clear_values" {
                                ""
                            } else {
                                "?valueInputOption=RAW"
                            }
                        );
                        assert_eq!(echo.calls.lock().unwrap().len(), 1);
                        assert_eq!(echo.calls.lock().unwrap()[0]["request"], expected);
                        assert_eq!(resume(&f, &resumed).await, receipt);
                        assert_eq!(
                            echo.calls.lock().unwrap().len(),
                            1,
                            "redelivery cannot duplicate the write"
                        );
                        finish(&f, &resumed, &receipt).await;
                        if choice == "persistent" {
                            let next = engine::TurnRequest {
                                acknowledgement_id: None,
                                retry_of: None,
                                attachment_ids: Vec::new(),
                                agent_id: None,
                                conversation_id: Some(row.id.clone()),
                                text: "Repeat the reviewed write".into(),
                                model: None,
                                access_mode: None,
                            };
                            let mut start: engine::TurnStart = (&next).into();
                            start.execution_enrollment = true;
                            let repeated = engine::begin_turn(
                                &f.state.db,
                                &f.owner,
                                start,
                                &f.state.encryption_keys,
                            )
                            .await
                            .unwrap();
                            let baseline = (
                                count(&f, "approval_requests").await,
                                count(&f, "assistant_acknowledgements").await,
                                count(&f, "assistant_agent_consents").await,
                            );
                            let repeat = typed_request(&f, slug, operation, range).await;
                            assert!(repeat.0, "{}", repeat.1);
                            assert_eq!(echo.calls.lock().unwrap().len(), 2);
                            assert_eq!(echo.calls.lock().unwrap()[1]["request"], expected);
                            assert_eq!(
                                (
                                    count(&f, "approval_requests").await,
                                    count(&f, "assistant_acknowledgements").await,
                                    count(&f, "assistant_agent_consents").await
                                ),
                                baseline
                            );
                            // These calls go through the same builder and coverage matcher.
                            assert!(
                                !typed_request(&f, slug, operation, "Acceptance!C1:D1")
                                    .await
                                    .0
                            );
                            let other = if operation == "sheets_append_values" {
                                "sheets_clear_values"
                            } else {
                                "sheets_append_values"
                            };
                            assert!(!typed_request(&f, slug, other, range).await.0);
                            assert_eq!(
                                echo.calls.lock().unwrap().len(),
                                2,
                                "sibling range and other custom method are not covered"
                            );
                            finish(&f, &repeated, "Other operations require their own review")
                                .await;
                        }
                    })
                    .await;
                f.cleanup().await;
            }
        }
    }
}

async fn rest_async_call(f: &Fixture, route: &str) -> (StatusCode, String) {
    let response = f
        .router()
        .oneshot(
            Request::builder()
                .uri(route)
                .header("x-api-key", &f.raw)
                .header("X-NyxID-Approval-Mode", "async")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn rest_router_double_encoded_paths_never_borrow_literal_permission_or_create_proposals() {
    for (literal, wire) in [
        ("users/alice;role=viewer", "users/alice%253Brole=viewer"),
        ("items/Acceptance!A1", "items/Acceptance%2521A1"),
    ] {
        for by_slug in [false, true] {
            let f = Fixture::new("rest_double_encoded_coverage").await;
            f.enroll(true).await;
            // Exercise the connected legacy refusal with a bounded fixture wait.
            // Async opt-in does not make a non-retainable request asynchronous.
            let channel =
                crate::services::notification_service::get_or_create_channel(&f.state.db, &f.owner)
                    .await
                    .unwrap();
            f.state
                .db
                .collection::<Document>("notification_channels")
                .update_one(
                    doc! {"_id":channel.id},
                    doc! {"$set":{"approval_timeout_secs":1_i32}},
                )
                .await
                .unwrap();
            let mut grant = f.grant().await;
            grant
                .execution
                .as_mut()
                .unwrap()
                .v1
                .as_mut()
                .unwrap()
                .operations
                .operations[0]
                .rule
                .path_template = format!("/{literal}");
            f.store(&grant).await;
            let route = |path: &str| {
                if by_slug {
                    format!("/proxy/s/execution-fixture/{path}")
                } else {
                    format!("/proxy/{}/{path}", f.catalog)
                }
            };
            // A single wire layer is extracted to the intended literal and is covered.
            let control = f
                .call(&route(&urlencoding::encode(literal).replace("%2F", "/")))
                .await;
            assert_eq!(control.0, StatusCode::OK, "{}", control.1);
            let bad = rest_async_call(&f, &route(wire)).await;
            assert_ne!(
                bad.0,
                StatusCode::OK,
                "double-encoded path must reach legacy review, not Covered: {}",
                bad.1
            );
            assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
            assert_eq!(
                f.state
                    .db
                    .collection::<Document>("approval_requests")
                    .count_documents(doc! {"execution_proposal":{"$ne":null}})
                    .await
                    .unwrap(),
                0
            );
            // Legacy permission can independently allow the opaque residual bytes;
            // transport must send those same bytes without the second decode.
            f.state
                .db
                .collection::<Document>("service_approval_configs")
                .delete_many(doc! {})
                .await
                .unwrap();
            test_utils::set_test_approval_preference(&f.state.db, &f.owner, false).await;
            let allowed = f.call(&route(wire)).await;
            assert_eq!(allowed.0, StatusCode::OK, "{}", allowed.1);
            let requests = f.server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(
                requests[1].url.path(),
                format!("/{}", wire.replace("%25", "%"))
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
            f.cleanup().await;
        }
        // The assistant authoring lane must also use the legacy path, never
        // capture Axum's leftover %HH as a newly encoded prepared effect.
        let (f, row) = assistant("rest_double_encoded_retention").await;
        let channel =
            crate::services::notification_service::get_or_create_channel(&f.state.db, &f.owner)
                .await
                .unwrap();
        f.state
            .db
            .collection::<Document>("notification_channels")
            .update_one(
                doc! {"_id":channel.id},
                doc! {"$set":{"approval_timeout_secs":1_i32}},
            )
            .await
            .unwrap();
        let result = f.call(&format!("/proxy/{}/{wire}", f.catalog)).await;
        assert_ne!(result.0, StatusCode::OK, "{}", result.1);
        assert_eq!(
            f.state
                .db
                .collection::<Document>("approval_requests")
                .count_documents(doc! {"execution_proposal":{"$ne":null}})
                .await
                .unwrap(),
            0
        );
        assert!(f.server.received_requests().await.unwrap().is_empty());
        finish(&f, &row, "Legacy review required").await;
        f.cleanup().await;
    }
}

struct AssertRetainedEgress(Arc<dyn crate::services::platform_manager_contract::NyxAgentEgress>);

#[async_trait::async_trait]
impl crate::services::platform_manager_contract::NyxAgentEgress for AssertRetainedEgress {
    async fn resume_execution(
        &self,
        row: &AssistantConversation,
        resume: proposals::Resume,
    ) -> AppResult<axum::response::Response> {
        Ok(self
            .0
            .resume_execution(row, resume)
            .await
            .expect("exact typed replay admission"))
    }

    async fn request(
        &self,
        authority: &crate::services::platform_manager_contract::NyxAgentExecutionContext,
        credential: &crate::services::platform_manager_contract::RuntimeCredential,
        request: crate::services::platform_manager_contract::NyxAgentRequest,
    ) -> AppResult<axum::response::Response> {
        self.0.request(authority, credential, request).await
    }
}

#[tokio::test]
async fn reviewed_rest_concrete_colons_and_parentheses_replay_or_fall_back_before_review() {
    for segment in [
        "2026-12-01T10:00:00Z",
        "urn:foo:bar",
        "(sample)",
        "[sample]",
        "a|b",
    ] {
        let (f, row) = assistant("reviewed_rest_concrete_scope").await;
        let wire = format!(
            "/proxy/{}/events/{}",
            f.catalog,
            urlencoding::encode(segment)
        );
        let response = f
            .router()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(wire)
                    .header("x-api-key", &f.raw)
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"title":"Note"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(response.status(), StatusCode::OK);
        if segment.contains(['[', '|']) {
            // The existing exact-input grammar cannot represent these values.
            // It must leave a usable legacy action card, never a broken proposal.
            assert_eq!(count(&f, "approval_requests").await, 0);
            assert_eq!(count(&f, "assistant_acknowledgements").await, 1);
        } else {
            let request = proposal(&f).await;
            let scope = &proposals::proposal(&request).unwrap().contract.operations;
            assert_eq!(
                scope.operations[0].rule.path_template,
                "/{segment0}/{segment1}"
            );
            assert_eq!(
                scope.operations[0].inputs.as_ref().unwrap().path["segment1"],
                nyxid_permissions::ValueRule::Exact {
                    value: json!(segment)
                }
            );
            proposals::decide(
                &f.state,
                &f.owner,
                &request.id,
                &decision(&request, "persistent"),
            )
            .await
            .unwrap();
            finish(&f, &row, "Waiting for exact permission").await;
            let resumed = event_turn(&f, &row).await;
            let receipt = resume(&f, &resumed).await;
            assert!(receipt.contains("HTTP 200"), "{receipt}");
            let requests = f.server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].url.path(), format!("/events/{segment}"));
            finish(&f, &resumed, &receipt).await;
        }
        f.cleanup().await;
    }
}

#[tokio::test]
async fn reviewed_typed_replay_keeps_argument_colons_for_assistant_operation_scopes() {
    let (mut f, row) = assistant("reviewed_typed_colon_scope").await;
    configure(&mut f, "api-google-sheets", GoogleProduct::Sheets).await;
    // This case targets an unconstrained typed argument. The independent Sheets
    // catalog policy rejects ':' in spreadsheet IDs before permission admission.
    f.state
        .db
        .collection::<Document>("downstream_services")
        .update_one(
            doc! {"_id":&f.catalog},
            doc! {"$unset":{"proxy_operation_policy":""}},
        )
        .await
        .unwrap();
    let endpoint = f.state.db.collection::<crate::models::service_endpoint::ServiceEndpoint>("service_endpoints")
        .find_one(doc! {"service_id":&f.catalog,"method":"PUT","path":"/v4/spreadsheets/{spreadsheetId}/values/{range}"})
        .await.unwrap().unwrap();
    let scopes = std::collections::BTreeMap::from([(
        f.connection.clone(),
        crate::models::agent_operation_scope::AgentOperationScope {
            revision: 1,
            catalog_service_id: Some(f.catalog.clone()),
            operations: vec![crate::models::agent_operation_scope::ScopedOperation {
                endpoint_id: Some(endpoint.id.clone()),
                rule: crate::services::proxy_authorization::rule_from_endpoint(
                    &endpoint.method,
                    &endpoint.path,
                    endpoint.parameters.as_ref(),
                )
                .unwrap(),
                ..Default::default()
            }],
        },
    )]);
    let row = scoped_specialist(&mut f, &row, &scopes).await;
    let echo = Echo::start().await;
    proxy_service::TARGET_HTTP_CLIENT_BUILDER.scope(echo.client_builder.clone(), async {
        let first = typed_request_for_book(&f,"api-google-sheets","sheets_update_values","Acceptance!A1:B1","event:42").await;
        assert!(!first.0,"{}",first.1);
        assert_eq!(count(&f, "approval_requests").await, 1, "{}", first.1);
        let request=proposal(&f).await;
        proposals::decide(&f.state,&f.owner,&request.id,&decision(&request,"operation")).await.unwrap();
        finish(&f,&row,"Review the scoped operation").await;
        let resumed=event_turn(&f,&row).await;
        assert_eq!(f.auth().await.assistant_operation_scopes, scopes);
        let egress = AssertRetainedEgress(crate::handlers::assistant_nyxagent::http_egress(
            f.state.clone(), test_utils::test_auth_user(&f.owner),
        ));
        let credential = load_credential(&f, &resumed).await;
        let outcome = proposals::resume_turn(&f.state, &egress, &resumed, &credential)
            .await.unwrap().unwrap();
        if let proposals::ResumeOutcome::Continue(continuation) = &outcome {
            assert!(continuation.release(&f.state, &resumed, &credential).await.unwrap());
        }
        let receipt = outcome.into_text();
        assert!(receipt.contains("HTTP 200"),"{receipt}");
        assert_eq!(echo.calls.lock().unwrap().len(),1);
        assert_eq!(echo.calls.lock().unwrap()[0]["request"],"PUT /v4/spreadsheets/event%3A42/values/Acceptance%21A1%3AB1?valueInputOption=RAW HTTP/1.1");
        finish(&f,&resumed,&receipt).await;
    }).await;
    f.cleanup().await;
}

async fn scoped_specialist(
    f: &mut Fixture,
    row: &AssistantConversation,
    scopes: &crate::models::agent_operation_scope::OperationScopes,
) -> AssistantConversation {
    finish(f, row, "Use the scoped specialist").await;
    use crate::services::assistant_team_service as team;
    let (agent, home) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        team::CreateRequest {
            name: "path-review-worker".into(),
            description: "Typed operation replay fixture".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: team::GrantTargets {
                service_ids: vec![f.connection.clone()],
                ..Default::default()
            },
            account_read: false,
            specialty: None,
            created_by: "user",
            machines: None,
            logins: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    // Turn admission derives the key's scopes from its specialist, including
    // on resume. Editing only a NyxBot key would correctly invalidate authority.
    f.state
        .db
        .collection::<Document>("assistant_agents")
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{"operation_scopes":bson::to_bson(&scopes).unwrap()}},
        )
        .await
        .unwrap();
    let request = engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: Some(agent.id),
        conversation_id: Some(home.id),
        text: "Run the scoped typed operation".into(),
        model: None,
        access_mode: None,
    };
    let mut start: engine::TurnStart = (&request).into();
    start.execution_enrollment = true;
    let row = engine::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    f.key = row.credential_api_key_id.clone();
    f.raw = load_credential(f, &row).await.raw_key.to_string();
    assert_eq!(&f.auth().await.assistant_operation_scopes, scopes);
    row
}

async fn rest_json(f: &Fixture, method: &str, route: &str) -> (StatusCode, String) {
    let response = f
        .router()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(route)
                .header("x-api-key", &f.raw)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"values":[["reviewed","value"]]}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn repeat_rest_turn(f: &Fixture, row: &AssistantConversation) -> AssistantConversation {
    let request = engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: row.agent_id.clone(),
        conversation_id: Some(row.id.clone()),
        text: "Repeat the exact reviewed REST operation".into(),
        model: None,
        access_mode: None,
    };
    let mut start: engine::TurnStart = (&request).into();
    start.execution_enrollment = true;
    engine::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap()
}

async fn prompt_counts(f: &Fixture) -> (u64, u64, u64) {
    (
        count(f, "approval_requests").await,
        count(f, "assistant_acknowledgements").await,
        count(f, "assistant_agent_consents").await,
    )
}

#[tokio::test]
async fn rest_policy_forwarded_workspace_and_sheets_review_replay_repeat_and_refuse_residual_percent()
 {
    for (slug, product) in [
        ("api-google-workspace", GoogleProduct::Workspace),
        ("api-google-sheets", GoogleProduct::Sheets),
    ] {
        let (mut f, row) = assistant("rest_policy_forwarded_paths").await;
        configure(&mut f, slug, product).await;
        let echo = Echo::start().await;
        proxy_service::TARGET_HTTP_CLIENT_BUILDER.scope(echo.client_builder.clone(), async {
            let route = format!("/proxy/s/{slug}/v4/spreadsheets/book/values/Acceptance%21A1%3AB1?valueInputOption=RAW");
            let initial = rest_json(&f,"PUT",&route).await;
            assert_eq!(initial.0, StatusCode::FORBIDDEN, "{}", initial.1);
            let request = proposal(&f).await;
            let p = proposals::proposal(&request).unwrap();
            assert_eq!(p.review.operation,"PUT /v4/spreadsheets/book/values/Acceptance%21A1%3AB1");
            assert!(echo.calls.lock().unwrap().is_empty());
            proposals::decide(&f.state,&f.owner,&request.id,&decision(&request,"persistent")).await.unwrap();
            finish(&f,&row,"Review the exact REST operation").await;
            let resumed=event_turn(&f,&row).await;
            let receipt=resume(&f,&resumed).await;
            assert!(receipt.contains("HTTP 200"),"{receipt}");
            let expected="PUT /v4/spreadsheets/book/values/Acceptance%21A1%3AB1?valueInputOption=RAW HTTP/1.1";
            assert_eq!(echo.calls.lock().unwrap().len(),1);
            assert_eq!(echo.calls.lock().unwrap()[0]["request"],expected);
            assert_eq!(resume(&f,&resumed).await,receipt);
            assert_eq!(echo.calls.lock().unwrap().len(),1);
            finish(&f,&resumed,&receipt).await;
            let repeated=repeat_rest_turn(&f,&row).await;
            let baseline=prompt_counts(&f).await;
            let repeat=rest_json(&f,"PUT",&route).await;
            assert_eq!(repeat.0,StatusCode::OK,"{}",repeat.1);
            assert_eq!(echo.calls.lock().unwrap().len(),2);
            assert_eq!(echo.calls.lock().unwrap()[1]["request"],expected);
            assert_eq!(prompt_counts(&f).await,baseline);
            let residual=rest_json(&f,"PUT",&route.replace("%21","%2521")).await;
            // Existing catalog policy rejects a router-leftover percent before
            // admission. It cannot borrow the saved permission or create a review.
            assert_eq!(residual.0,StatusCode::BAD_REQUEST,"{}",residual.1);
            assert_eq!(prompt_counts(&f).await,baseline);
            assert_eq!(echo.calls.lock().unwrap().len(),2);
            let sibling=rest_json(&f,"PUT",&route.replace("A1%3AB1","C1%3AD1")).await;
            assert_ne!(sibling.0,StatusCode::OK,"{}",sibling.1);
            assert_eq!(echo.calls.lock().unwrap().len(),2);
            finish(&f,&repeated,"Other ranges need their own review").await;
        }).await;
        f.cleanup().await;
    }
}

#[tokio::test]
async fn rest_scoped_forwarding_keeps_decoded_timestamp_identity_for_review_replay_and_repeat() {
    use crate::models::{
        agent_operation_scope::{AgentOperationScope, ScopedOperation},
        downstream_service::{ProxyOperationRule, ProxyPathConstraint},
    };
    let (mut f, row) = assistant("rest_scoped_forwarded_timestamp").await;
    let scopes = std::collections::BTreeMap::from([(
        f.connection.clone(),
        AgentOperationScope {
            revision: 1,
            catalog_service_id: Some(f.catalog.clone()),
            operations: vec![ScopedOperation {
                rule: ProxyOperationRule {
                    method: "POST".into(),
                    path_template: "/events/{id}".into(),
                    path_parameter_constraints: std::collections::BTreeMap::from([(
                        "id".into(),
                        ProxyPathConstraint::MultiSegment,
                    )]),
                    ..Default::default()
                },
                ..Default::default()
            }],
        },
    )]);
    let row = scoped_specialist(&mut f, &row, &scopes).await;
    let route = format!("/proxy/{}/events/2026-12-01T10%3A00%3A00Z", f.catalog);
    let initial = rest_json(&f, "POST", &route).await;
    assert_eq!(initial.0, StatusCode::FORBIDDEN, "{}", initial.1);
    let request = proposal(&f).await;
    assert!(f.server.received_requests().await.unwrap().is_empty());
    proposals::decide(
        &f.state,
        &f.owner,
        &request.id,
        &decision(&request, "persistent"),
    )
    .await
    .unwrap();
    finish(&f, &row, "Review the scoped REST operation").await;
    let resumed = event_turn(&f, &row).await;
    assert_eq!(f.auth().await.assistant_operation_scopes, scopes);
    let receipt = resume(&f, &resumed).await;
    assert!(receipt.contains("HTTP 200"), "{receipt}");
    let requests = f.server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url.path(), "/events/2026-12-01T10%3A00%3A00Z");
    finish(&f, &resumed, &receipt).await;
    let repeated = repeat_rest_turn(&f, &row).await;
    let baseline = prompt_counts(&f).await;
    let repeat = rest_json(&f, "POST", &route).await;
    assert_eq!(repeat.0, StatusCode::OK, "{}", repeat.1);
    assert_eq!(prompt_counts(&f).await, baseline);
    let requests = f.server.received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].url.path(), requests[0].url.path());
    let residual = rest_json(&f, "POST", &route.replace("%3A", "%253A")).await;
    assert_eq!(residual.0, StatusCode::BAD_REQUEST, "{}", residual.1);
    assert_eq!(prompt_counts(&f).await, baseline);
    assert_eq!(f.server.received_requests().await.unwrap().len(), 2);
    finish(&f, &repeated, "Exact scoped replay completed").await;
    f.cleanup().await;
}

#[tokio::test]
async fn rest_residual_percent_channel_gap_refuses_before_any_legacy_review() {
    for mode in [
        crate::models::assistant_settings::AccessMode::AskEveryTime,
        crate::models::assistant_settings::AccessMode::Nyxmode,
    ] {
        let (f, _row, _) = channel_turn("rest_residual_channel_gap", false).await;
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
        let response = rest_json(&f, "POST", "/proxy/s/execution-fixture/status%2521").await;
        assert_eq!(response.0, StatusCode::FORBIDDEN, "{}", response.1);
        assert!(
            response.1.contains("use the NyxID web thread"),
            "{}",
            response.1
        );
        assert_eq!(prompt_counts(&f).await, (0, 0, 0));
        assert!(f.server.received_requests().await.unwrap().is_empty());
        f.cleanup().await;
    }
}

#[tokio::test]
async fn rest_residual_percent_preserves_task_collaboration_audience_and_voice_checks() {
    let (f, row) = assistant("rest_residual_common_fences").await;
    let auth = f.auth().await;
    let target = f.target().await;
    for case in [
        "task",
        "collaboration",
        "audience",
        "voice_floor",
        "voice_no_floor",
    ] {
        let mut chat = auth.assistant_chat.as_deref().unwrap().clone();
        match case {
            "task" => {
                chat.execution_task.as_mut().unwrap().hard_deadline =
                    Utc::now() - chrono::Duration::seconds(1)
            }
            "collaboration" => {
                chat.collaboration_thread = true;
                chat.execution_task = None;
            }
            "audience" => {
                chat.execution_task.as_mut().unwrap().audience = Audience::Private {
                    user_id: Uuid::new_v4().to_string(),
                }
            }
            _ => chat.execution_voice_task = true,
        }
        let context = RequestContext::enrolled(Some(1), &f.owner, &f.key, Some(&chat)).unwrap();
        let floors = if case == "voice_no_floor" {
            &[][..]
        } else {
            &[ExecutionFloor::PersonalServiceApproval][..]
        };
        let result = prepare(
            &f.state,
            Some(&context),
            Some(&chat),
            &f.key,
            Effect {
                connection: &f.connection,
                owner: &f.owner,
                target: &target,
                method: "GET",
                path: "status%21",
                rest_path: Some("status%21"),
                query: None,
                body: b"",
                content_type: None,
                headers: &[],
                endpoint: None,
                floors,
            },
        )
        .await;
        if case == "voice_no_floor" {
            assert!(matches!(result, Ok(None)), "{case}");
        } else {
            assert!(result.is_err(), "{case} must refuse before fallback");
        }
        assert!(context.permit().is_none());
        assert_eq!(prompt_counts(&f).await, (0, 0, 0));
    }
    assert!(f.server.received_requests().await.unwrap().is_empty());
    finish(&f, &row, "Non-retainable request fences checked").await;
    f.cleanup().await;
}

struct RefuseMismatchedPath {
    state: crate::AppState,
    inner: Arc<dyn crate::services::platform_manager_contract::NyxAgentEgress>,
}

#[async_trait::async_trait]
impl crate::services::platform_manager_contract::NyxAgentEgress for RefuseMismatchedPath {
    async fn resume_execution(
        &self,
        row: &AssistantConversation,
        resume: proposals::Resume,
    ) -> AppResult<axum::response::Response> {
        let key = self
            .state
            .db
            .collection::<crate::models::api_key::ApiKey>("api_keys")
            .find_one(doc! {"_id":&row.credential_api_key_id})
            .await?
            .unwrap();
        let mut auth =
            crate::mw::auth::api_key_auth_user(&self.state.db, &key, None, None, None).await?;
        RequestContext::for_resume(&mut auth, resume.clone())?;
        let target = proxy_service::read_proxy_authority_snapshot_by_user_service_id(
            &self.state.db,
            &self.state.encryption_keys,
            &row.user_id,
            &resume.effect.connection,
            None,
        )
        .await?
        .unwrap()
        .target;
        for suffix in ["-other", "-other%21"] {
            let path = format!("{}{suffix}", resume.effect.path);
            let result = prepare(
                &self.state,
                auth.execution_permission.as_ref(),
                auth.assistant_chat.as_deref(),
                &key.id,
                Effect {
                    connection: &resume.effect.connection,
                    owner: &row.user_id,
                    target: &target,
                    method: &resume.effect.method,
                    path: &path,
                    rest_path: Some(&path),
                    query: None,
                    body: b"{}",
                    content_type: Some("application/json"),
                    headers: &[],
                    endpoint: None,
                    floors: &[ExecutionFloor::AccessModeRisk],
                },
            )
            .await;
            assert!(
                matches!(result, Err(AppError::Forbidden(_))),
                "mismatched retained path must refuse"
            );
            assert!(
                auth.execution_permission
                    .as_ref()
                    .unwrap()
                    .permit()
                    .is_none()
            );
        }
        self.inner.resume_execution(row, resume).await
    }
    async fn request(
        &self,
        authority: &crate::services::platform_manager_contract::NyxAgentExecutionContext,
        credential: &crate::services::platform_manager_contract::RuntimeCredential,
        request: crate::services::platform_manager_contract::NyxAgentRequest,
    ) -> AppResult<axum::response::Response> {
        self.inner.request(authority, credential, request).await
    }
}

#[tokio::test]
async fn rest_resume_mismatched_paths_with_and_without_percent_refuse_without_consuming_original() {
    let (f, row) = assistant("rest_resume_path_mismatch").await;
    assert_eq!(write_call(&f).await.0, StatusCode::FORBIDDEN);
    let request = proposal(&f).await;
    proposals::decide(
        &f.state,
        &f.owner,
        &request.id,
        &decision(&request, "operation"),
    )
    .await
    .unwrap();
    finish(&f, &row, "Review the original effect").await;
    let resumed = event_turn(&f, &row).await;
    let egress = RefuseMismatchedPath {
        state: f.state.clone(),
        inner: crate::handlers::assistant_nyxagent::http_egress(
            f.state.clone(),
            test_utils::test_auth_user(&f.owner),
        ),
    };
    let credential = load_credential(&f, &resumed).await;
    let outcome = proposals::resume_turn(&f.state, &egress, &resumed, &credential)
        .await
        .unwrap()
        .unwrap();
    if let proposals::ResumeOutcome::Continue(continuation) = &outcome {
        assert!(
            continuation
                .release(&f.state, &resumed, &credential)
                .await
                .unwrap()
        );
    }
    let receipt = outcome.into_text();
    assert!(receipt.contains("HTTP 200"), "{receipt}");
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    assert_eq!(count(&f, "approval_requests").await, 1);
    finish(&f, &resumed, &receipt).await;
    f.cleanup().await;
}

#[tokio::test]
async fn rest_residual_percent_keeps_external_idempotency_conflict_detection() {
    let f = Fixture::new("rest_residual_idempotency").await;
    f.enroll(true).await;
    let id = Uuid::new_v4().to_string();
    for (path, expected) in [
        ("status", StatusCode::FORBIDDEN),
        ("status%2521", StatusCode::CONFLICT),
    ] {
        let response = f
            .router()
            .oneshot(
                Request::builder()
                    .uri(format!("/proxy/s/execution-fixture/{path}"))
                    .header("x-api-key", &f.raw)
                    .header("X-NyxID-Approval-Mode", "async")
                    .header("Idempotency-Key", &id)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(status, expected, "{}", String::from_utf8_lossy(&body));
        assert_eq!(count(&f, "approval_requests").await, 1);
    }
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.cleanup().await;
}

#[tokio::test]
async fn cma_sandbox_api_key_sheets_paths_forward_over_slug_and_uuid_routes() {
    for by_slug in [true, false] {
        let mut f = Fixture::new("cma_sandbox_sheets_paths").await;
        f.enroll(true).await;
        configure(&mut f, "api-google-drive", GoogleProduct::Drive).await;
        // Remove the fixture's all-requests config and choose Writes only, so
        // reads pass and writes reach approval (the #3197 CMA sandbox account).
        f.state
            .db
            .collection::<Document>("service_approval_configs")
            .delete_many(doc! {})
            .await
            .unwrap();
        let channel =
            crate::services::notification_service::get_or_create_channel(&f.state.db, &f.owner)
                .await
                .unwrap();
        f.state
            .db
            .collection::<Document>("notification_channels")
            .update_one(
                doc! {"_id": channel.id},
                doc! {"$set": {"approval_timeout_secs": 1_i32, "approval_writes_only": true}},
            )
            .await
            .unwrap();

        let route = |suffix: &str| {
            if by_slug {
                format!("/proxy/s/api-google-drive/{suffix}")
            } else {
                let sep = if suffix.contains('?') { '&' } else { '?' };
                format!(
                    "/proxy/{}/{suffix}{sep}_nyxid_via={}",
                    f.catalog, f.connection
                )
            }
        };

        let echo = Echo::start().await;
        proxy_service::TARGET_HTTP_CLIENT_BUILDER
            .scope(echo.client_builder.clone(), async {
                for (wire_suffix, expected_upstream) in [
                    (
                        "v4/spreadsheets/book?fields=properties.title,sheets.properties.title",
                        "GET /v4/spreadsheets/book?fields=properties.title,sheets.properties.title HTTP/1.1",
                    ),
                    (
                        "v4/spreadsheets/book/values/A1",
                        "GET /v4/spreadsheets/book/values/A1 HTTP/1.1",
                    ),
                    (
                        "v4/spreadsheets/book/values/A1:E2",
                        "GET /v4/spreadsheets/book/values/A1%3AE2 HTTP/1.1",
                    ),
                    (
                        "v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:Q3",
                        "GET /v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8%21A1%3AQ3 HTTP/1.1",
                    ),
                    (
                        "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B",
                        "GET /v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B HTTP/1.1",
                    ),
                    (
                        "v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
                        "GET /v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2 HTTP/1.1",
                    ),
                ] {
                    let resp = f.call(&route(wire_suffix)).await;
                    assert_eq!(resp.0, StatusCode::OK, "by_slug={by_slug} {wire_suffix}: {}", resp.1);
                    let calls = echo.calls.lock().unwrap();
                    assert_eq!(
                        calls.last().unwrap()["request"],
                        expected_upstream,
                        "by_slug={by_slug} {wire_suffix}"
                    );
                }
                assert_eq!(echo.calls.lock().unwrap().len(), 6);

                // POST :append writes reach approval (403), never 400 Invalid proxy path.
                let ascii_append = f
                    .router()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri(route(
                                "v4/spreadsheets/book/values/Sheet1!A1:append?valueInputOption=RAW",
                            ))
                            .header("x-api-key", &f.raw)
                            .header("X-NyxID-Approval-Mode", "async")
                            .header("content-type", "application/json")
                            .body(Body::from(r#"{"values":[["row"]]}"#))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let ascii_status = ascii_append.status();
                let ascii_body = axum::body::to_bytes(ascii_append.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                let ascii_text = String::from_utf8_lossy(&ascii_body);
                assert_eq!(ascii_status, StatusCode::FORBIDDEN, "{ascii_text}");
                assert!(ascii_text.contains("approval_required"), "{ascii_text}");

                let utf8_append = f
                    .router()
                    .oneshot(
                        Request::builder()
                            .method("POST")
                            .uri(route(
                                "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append?valueInputOption=RAW",
                            ))
                            .header("x-api-key", &f.raw)
                            .header("content-type", "application/json")
                            .body(Body::from(r#"{"values":[["row"]]}"#))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                let utf8_status = utf8_append.status();
                let utf8_body = axum::body::to_bytes(utf8_append.into_body(), 1024 * 1024)
                    .await
                    .unwrap();
                let utf8_text = String::from_utf8_lossy(&utf8_body);
                assert_eq!(utf8_status, StatusCode::FORBIDDEN, "{utf8_text}");
                assert!(utf8_text.contains("approval_failed"), "{utf8_text}");
                assert_eq!(echo.calls.lock().unwrap().len(), 6);

                // With approvals disabled, both :append writes forward directly to Google Sheets.
                test_utils::set_test_approval_preference(&f.state.db, &f.owner, false).await;
                for (wire_suffix, expected_upstream) in [
                    (
                        "v4/spreadsheets/book/values/Sheet1!A1:append?valueInputOption=RAW",
                        "POST /v4/spreadsheets/book/values/Sheet1%21A1:append?valueInputOption=RAW HTTP/1.1",
                    ),
                    (
                        "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append?valueInputOption=RAW",
                        "POST /v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B:append?valueInputOption=RAW HTTP/1.1",
                    ),
                ] {
                    let resp = rest_json(&f, "POST", &route(wire_suffix)).await;
                    assert_eq!(resp.0, StatusCode::OK, "by_slug={by_slug} {wire_suffix}: {}", resp.1);
                    let calls = echo.calls.lock().unwrap();
                    assert_eq!(
                        calls.last().unwrap()["request"],
                        expected_upstream,
                        "by_slug={by_slug} {wire_suffix}"
                    );
                }
                assert_eq!(echo.calls.lock().unwrap().len(), 8);

                // Malicious paths are still refused with 400 and never reach upstream.
                for bad in [
                    "v4/spreadsheets/book/values/%252e%252e",
                    "v4/spreadsheets/book/values/A1%2fE2",
                    "v4/spreadsheets/book/values/a%0ab",
                    "v4/spreadsheets/book/values/%FF/%252e%252e",
                    "https://evil.com/x",
                ] {
                    let resp = f.call(&route(bad)).await;
                    assert_eq!(resp.0, StatusCode::BAD_REQUEST, "by_slug={by_slug} {bad}: {}", resp.1);
                }
                assert_eq!(echo.calls.lock().unwrap().len(), 8);
            })
            .await;
        f.cleanup().await;
    }
}

#[tokio::test]
async fn rest_non_policy_proxy_forwards_colons_and_utf8_and_rejects_control_and_invalid_utf8_over_slug_and_uuid()
 {
    for (enrolled, by_slug) in [(true, true), (true, false), (false, true)] {
        let f = Fixture::new("rest_non_policy_paths").await;
        f.enroll(enrolled).await;
        f.state
            .db
            .collection::<Document>("service_approval_configs")
            .delete_many(doc! {})
            .await
            .unwrap();
        test_utils::set_test_approval_preference(&f.state.db, &f.owner, false).await;

        let route = |suffix: &str| {
            if by_slug {
                format!("/proxy/s/execution-fixture/{suffix}")
            } else {
                format!("/proxy/{}/{suffix}", f.catalog)
            }
        };

        for (wire_suffix, expected_upstream_path) in [
            (
                "v4/spreadsheets/book/values/A1:E2",
                "/v4/spreadsheets/book/values/A1:E2",
            ),
            (
                "v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:Q3",
                "/v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:Q3",
            ),
            (
                "v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B",
                "/v4/spreadsheets/book/values/%E8%B7%9F%E8%BF%9B",
            ),
            (
                "v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
                "/v4/spreadsheets/book/values/'Sheet'!A1:E2",
            ),
            (
                "v4/spreadsheets/book/values/Sheet1!A1:append",
                "/v4/spreadsheets/book/values/Sheet1!A1:append",
            ),
        ] {
            let resp = f.call(&route(wire_suffix)).await;
            assert_eq!(
                resp.0,
                StatusCode::OK,
                "enrolled={enrolled} by_slug={by_slug} {wire_suffix}: {}",
                resp.1
            );
            let reqs = f.server.received_requests().await.unwrap();
            assert_eq!(
                reqs.last().unwrap().url.path(),
                expected_upstream_path,
                "enrolled={enrolled} by_slug={by_slug} {wire_suffix}"
            );
        }
        let baseline = f.server.received_requests().await.unwrap().len();
        assert_eq!(baseline, 5);

        for bad in [
            "v1/a%0ab",
            "v1/a%0db",
            "v1/a%7fb",
            "v1/a%250ab",
            "v1/%FF",
            "v1/%C0%AF",
            "v1/%FF/%252e%252e",
            "v1/%25252525252525252f",
            "v1/a/../b",
            "v1/a/%2e%2e/b",
            "v1/a/%2f/b",
            "v1/a/%5c/b",
            "https://evil.com/x",
            "//evil.com/x",
        ] {
            let resp = f.call(&route(bad)).await;
            assert_eq!(
                resp.0,
                StatusCode::BAD_REQUEST,
                "enrolled={enrolled} by_slug={by_slug} {bad}: {}",
                resp.1
            );
        }
        assert_eq!(f.server.received_requests().await.unwrap().len(), baseline);
        f.cleanup().await;
    }
}

#[tokio::test]
async fn rest_scoped_sheets_input_limits_match_encoded_utf8_and_refuse_double_encoded() {
    use crate::models::agent_operation_scope::{AgentOperationScope, ScopedOperation};
    use nyxid_permissions::{ValueRule, values::InputRules};
    use std::collections::BTreeMap;

    let (mut f, row) = assistant("rest_scoped_sheets_utf8").await;
    configure(&mut f, "api-google-drive", GoogleProduct::Drive).await;
    f.state
        .db
        .collection::<Document>("service_approval_configs")
        .delete_many(doc! {})
        .await
        .unwrap();
    test_utils::set_test_approval_preference(&f.state.db, &f.owner, false).await;

    let rule = crate::services::proxy_authorization::rule_from_endpoint(
        "GET",
        "/v4/spreadsheets/{spreadsheetId}/values/{range}",
        Some(&json!([
            {"name": "spreadsheetId", "in": "path", "required": true},
            {"name": "range", "in": "path", "required": true, "x-nyxid-path-constraint": "sheets_a1_range"}
        ])),
    )
    .unwrap();
    let scopes = BTreeMap::from([(
        f.connection.clone(),
        AgentOperationScope {
            revision: 1,
            catalog_service_id: Some(f.catalog.clone()),
            operations: vec![
                ScopedOperation {
                    rule: rule.clone(),
                    inputs: Some(InputRules {
                        path: BTreeMap::from([(
                            "range".into(),
                            ValueRule::Exact {
                                value: json!("费用!A1:Q3"),
                            },
                        )]),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                ScopedOperation {
                    rule,
                    inputs: Some(InputRules {
                        path: BTreeMap::from([(
                            "range".into(),
                            ValueRule::Exact {
                                value: json!("'Sheet'!A1:E2"),
                            },
                        )]),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            ],
        },
    )]);
    let row = scoped_specialist(&mut f, &row, &scopes).await;

    let echo = Echo::start().await;
    proxy_service::TARGET_HTTP_CLIENT_BUILDER
        .scope(echo.client_builder.clone(), async {
            for suffix in [
                "v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:Q3",
                "v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8%21A1%3AQ3",
                "v4/spreadsheets/book/values/%27Sheet%27%21A1%3AE2",
            ] {
                let resp = f.call(&format!("/proxy/s/api-google-drive/{suffix}")).await;
                assert_eq!(resp.0, StatusCode::OK, "{suffix}: {}", resp.1);
            }
            assert_eq!(echo.calls.lock().unwrap().len(), 3);

            // Different ranges must not slip past the input limit.
            for denied in [
                "v4/spreadsheets/book/values/%E8%B4%B9%E7%94%A8!A1:Q4",
                "v4/spreadsheets/book/values/A1:E2",
                "v4/spreadsheets/book/values/%27Other%27%21A1%3AE2",
            ] {
                let resp = f.call(&format!("/proxy/s/api-google-drive/{denied}")).await;
                assert_eq!(resp.0, StatusCode::FORBIDDEN, "{denied}: {}", resp.1);
            }

            // Double-encoded forms must be refused with 400.
            for double_encoded in [
                "v4/spreadsheets/book/values/%25E8%25B4%25B9%25E7%2594%25A8!A1:Q3",
                "v4/spreadsheets/book/values/%2527Sheet%2527%2521A1%253AE2",
            ] {
                let resp = f
                    .call(&format!("/proxy/s/api-google-drive/{double_encoded}"))
                    .await;
                assert_eq!(
                    resp.0,
                    StatusCode::BAD_REQUEST,
                    "{double_encoded}: {}",
                    resp.1
                );
            }
            assert_eq!(echo.calls.lock().unwrap().len(), 3);
        })
        .await;
    finish(&f, &row, "Scoped Sheets input limits checked").await;
    f.cleanup().await;
}

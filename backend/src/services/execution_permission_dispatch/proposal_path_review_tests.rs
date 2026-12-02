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
    finish(&f, &row, "Use the scoped specialist").await;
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
    f.raw = load_credential(&f, &row).await.raw_key.to_string();
    assert_eq!(f.auth().await.assistant_operation_scopes, scopes);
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

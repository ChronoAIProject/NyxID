use super::*;
use crate::services::{
    catalog_spec_sync, feature_flag_service as flags, security_readiness_service as readiness,
};
use sha2::{Digest, Sha256};

async fn scoped_key(f: &Fixture, service: &str) -> McpAuthContext {
    let key = github::github_key(f, service).await;
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", key.full_key.parse().unwrap());
    authenticate_mcp(&f.state, &headers, false).await.unwrap()
}

async fn enable(f: &Fixture) {
    readiness::ready_programs_test_replica(&f.state.db).await;
    flags::set_platform_override(
        &f.state.db,
        "mcp:programs",
        &flags::FlagTarget::User(f.owner.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
}

async fn body(response: Response) -> Vec<u8> {
    axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap()
        .to_vec()
}

async fn list(f: &Fixture, auth: &McpAuthContext) -> Vec<u8> {
    let request = JsonRpcRequest {
        jsonrpc: JSONRPC_VERSION.into(),
        id: Some(json!(1)),
        method: "tools/list".into(),
        params: None,
    };
    body(handle_tools_list(&f.state, auth, None, &request).await).await
}

async fn search(f: &Fixture, auth: &McpAuthContext, args: Value) -> Vec<u8> {
    body(direct_call(f, auth, "nyx__search_tools", args).await).await
}

pub(crate) async fn signature_row(f: &Fixture, name: &str) -> Value {
    enable(f).await;
    let auth = authenticate(f).await;
    let result = decode(&search(f, &auth, json!({"query":name,"detail":"signatures"})).await);
    let row = &result["matches"][0];
    assert_eq!(row["name"], name);
    assert!(row["signature"].is_string());
    row.clone()
}

fn decode(bytes: &[u8]) -> Value {
    let rpc: Value = serde_json::from_slice(bytes).unwrap();
    let result = &rpc["result"];
    assert_eq!(result["isError"], false, "{rpc}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

async fn compatibility_callers(f: &Fixture) -> [(&'static str, McpAuthContext); 4] {
    use crate::test_utils::{test_user_endpoint, test_user_service};
    let db = &f.state.db;
    let endpoint = "00000000-0000-4000-8000-000000000001";
    let service = "00000000-0000-4000-8000-000000000002";
    db.collection(crate::models::user_endpoint::COLLECTION_NAME)
        .insert_one(test_user_endpoint(
            endpoint,
            &f.owner,
            "Demo",
            "https://example.test",
            None,
            None,
        ))
        .await
        .unwrap();
    db.collection(crate::models::user_service::COLLECTION_NAME)
        .insert_one(test_user_service(
            service, &f.owner, "demo", endpoint, None, None,
        ))
        .await
        .unwrap();
    let key = scoped_key(f, service).await;
    let bot = authenticate_id(f, &f.nyxbot_thread).await;
    let specialist = authenticate(f).await;
    let ask = service_gate(db, &f.chat, service, "demo", "Demo", false)
        .await
        .unwrap()
        .unwrap();
    acks::decide(
        db,
        &f.owner,
        &f.row.id,
        ask["acknowledgement_id"].as_str().unwrap(),
        true,
    )
    .await
    .unwrap();
    mark_guest(f, true).await;
    let guest = authenticate(f).await;
    [
        ("key", key),
        ("bot", bot),
        ("specialist", specialist),
        ("guest", guest),
    ]
}

fn search_tool(bytes: &[u8]) -> Value {
    let listing: Value = serde_json::from_slice(bytes).unwrap();
    listing["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "nyx__search_tools")
        .unwrap()
        .clone()
}

fn search_tool_size(tool: &Value) -> usize {
    tool["description"].as_str().unwrap().len() + tool["inputSchema"].to_string().len()
}

#[tokio::test]
async fn search_detail_matches_dev_bytes_for_all_callers() {
    // Raw JSON-RPC bodies include native tool descriptions and chat omission counts.
    let expected = [
        (
            "key",
            "3510da1370b5763fe43fa2ac8182624e44e1aa90afe711c0e225cc55bcad6731",
            "ed0ab3860f74ad2066b9a280de92da42f63ae6093d692b112f11f02ec2fb9a7c",
        ),
        (
            "bot",
            "5f24a10b6d023015a80489d40b669a35562ba72765f426040e0cede514ab5407",
            "8c204a2f0873123f737f8e2ac400f2623e7fb5350303ae758dd9a4188bc26ffe",
        ),
        (
            "specialist",
            "8964fee564ff4609ff1286ab02a9c91f17bbf972e02e8f7339c1a869ec54cca7",
            "57e5e9024a43e6a0d3f721d3b9da26bd0fa8b6ed0305f8c2df62f0c8053ac279",
        ),
        (
            "guest",
            "6101515f1cff957a71ed65bd5dd50af5f68ee0639407e2ffe07ac9dc5579de9c",
            "eba00ac01583815c4624da7c81012b058ca9237c5f9dec5660f091801ea4d835",
        ),
    ];
    let f = boxed_chat_fixture("search_detail_bytes").await;
    let callers = compatibility_callers(&f).await;
    for enabled in [false, true] {
        if enabled {
            enable(&f).await;
        }
        for ((label, auth), (case, list_digest, search_digest)) in callers.iter().zip(expected) {
            assert_eq!(*label, case);
            let listing = list(&f, auth).await;
            let available = enabled && case != "guest";
            if !available {
                assert_eq!(
                    hex::encode(Sha256::digest(&listing)),
                    list_digest,
                    "{case} tools/list"
                );
            }
            let tool = search_tool(&listing);
            let size = search_tool_size(&tool);
            eprintln!("{case} available={available}: {size} bytes");
            if available {
                assert!(size < 4500);
            }
            assert_eq!(
                tool["inputSchema"]["properties"].get("detail").is_some(),
                available,
                "{case}"
            );
            let mut queries = vec![
                json!({"query":"demo"}),
                json!({"query":"demo","detail":"full"}),
            ];
            if !available {
                for level in ["names", "signatures", "invalid"] {
                    queries.push(json!({"query":"demo","detail":level}));
                }
            }
            for args in queries {
                let bytes = search(&f, auth, args.clone()).await;
                assert_eq!(
                    hex::encode(Sha256::digest(&bytes)),
                    search_digest,
                    "{case} {args} enabled={enabled}"
                );
            }
        }
    }
}

#[tokio::test]
async fn search_detail_definition_fits_the_client_limit() {
    let f = boxed_chat_fixture("search_detail_limit").await;
    let service = connected(&f.state.db, &f.owner, "demo", "https://example.test").await;
    let auth = scoped_key(&f, &service).await;
    let off = search_tool_size(&search_tool(&list(&f, &auth).await));
    enable(&f).await;
    let tool = search_tool(&list(&f, &auth).await);
    let on = search_tool_size(&tool);
    let runner = search_tool_size(&programs::listing());
    eprintln!(
        "search description and input schema: off {off} bytes, on {on} bytes, runner {runner} bytes"
    );
    assert!(on < 4500);
    assert!(on + runner < 4500);
    assert_eq!(
        tool["inputSchema"]["properties"]["detail"]["enum"],
        json!(["names", "signatures", "full"])
    );
    for level in ["names", "signatures", "full"] {
        assert!(tool["description"].as_str().unwrap().contains(level));
    }
    for detail in [json!("unknown"), json!(null), json!(1)] {
        let bytes = search(&f, &auth, json!({"query":"demo","detail":detail})).await;
        let rpc: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(rpc["result"]["isError"], true);
        let message = rpc["result"]["content"][0]["text"].as_str().unwrap();
        for word in ["detail", "names", "signatures", "full"] {
            assert!(message.contains(word), "{message}");
        }
    }
}

async fn organization(f: &Fixture) -> String {
    use crate::models::{org_membership::OrgRole, user::UserType};
    use crate::test_utils::{test_membership, test_user};
    let id = uuid::Uuid::new_v4().to_string();
    f.state
        .db
        .collection("users")
        .insert_one(test_user(&id, UserType::Org))
        .await
        .unwrap();
    f.state
        .db
        .collection("org_memberships")
        .insert_one(test_membership(&id, &f.owner, OrgRole::Member, None))
        .await
        .unwrap();
    id
}

async fn global_on(f: &Fixture) {
    readiness::ready_programs_test_replica(&f.state.db).await;
    flags::set_platform_override(
        &f.state.db,
        flags::MCP_PROGRAMS_FLAG_KEY,
        &flags::FlagTarget::Global,
        true,
        &f.owner,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn personal_search_rechecks_serving_support() {
    let f = boxed_chat_fixture("detail_serving").await;
    let auth = McpAuthContext::user(f.owner.clone(), AuthMethod::Session);
    enable(&f).await;
    assert!(programs_enabled(&f.state, &auth).await);
    let sibling = readiness::overlapping_test_replica(&f.state.db).await;
    readiness::remove_test_replica_capability(&f.state.db, &sibling, "mcp:programs-v1").await;
    assert!(!programs_enabled(&f.state, &auth).await);
    assert!(
        search_tool(&list(&f, &auth).await)["inputSchema"]["properties"]
            .get("detail")
            .is_none()
    );
    let full = search(&f, &auth, json!({"query":"demo"})).await;
    assert_eq!(
        search(&f, &auth, json!({"query":"demo","detail":"invalid"})).await,
        full
    );
}

#[tokio::test]
async fn specialist_uses_only_the_bound_organization() {
    use crate::services::{org_agent_service, org_service::OwnerAccess};
    let f = boxed_chat_fixture("detail_specialist").await;
    readiness::ready_programs_test_replica(&f.state.db).await;
    let bound = organization(&f).await;
    let other = organization(&f).await;
    let mut auth = authenticate(&f).await;
    auth.org_agent_access = Some(Arc::new(org_agent_service::test_request_access(
        &f.owner,
        &bound,
        OwnerAccess::Direct,
    )));
    for org in [&other, &bound] {
        flags::set_platform_org_override(
            &f.state.db,
            org,
            flags::MCP_PROGRAMS_FLAG_KEY,
            true,
            &f.owner,
        )
        .await
        .unwrap();
        assert!(
            flags::personal_flag_enabled(&f.state.db, &f.owner, flags::MCP_PROGRAMS_FLAG_KEY)
                .await
                .unwrap()
        );
        assert_eq!(programs_enabled(&f.state, &auth).await, org == &bound);
    }
    let overrides = f
        .state
        .db
        .collection::<bson::Document>("feature_flag_overrides");
    let mut row = overrides
        .find_one(doc! {"org_user_id":&bound,"flag_key":flags::MCP_PROGRAMS_FLAG_KEY})
        .await
        .unwrap()
        .unwrap();
    row.insert("_id", uuid::Uuid::new_v4().to_string());
    row.insert("target_kind", "user");
    row.insert("target_key", &f.owner);
    row.insert("enabled", false);
    overrides.insert_one(&row).await.unwrap();
    assert!(!programs_enabled(&f.state, &auth).await);
    overrides
        .delete_one(doc! {"_id":row.get_str("_id").unwrap()})
        .await
        .unwrap();
    flags::set_platform_org_override(
        &f.state.db,
        &bound,
        flags::MCP_PROGRAMS_FLAG_KEY,
        false,
        &f.owner,
    )
    .await
    .unwrap();
    row.insert("target_kind", "role");
    row.insert("target_key", "admin");
    row.insert("enabled", true);
    overrides.insert_one(row).await.unwrap();
    assert!(!programs_enabled(&f.state, &auth).await);
    f.state
        .db
        .collection::<bson::Document>("org_memberships")
        .update_one(
            doc! {"org_user_id":bound,"member_user_id":&f.owner},
            doc! {"$set":{"role":"admin"}},
        )
        .await
        .unwrap();
    assert!(programs_enabled(&f.state, &auth).await);
}

#[tokio::test]
async fn organization_off_wins_over_global_on() {
    let f = boxed_chat_fixture("detail_org").await;
    let org = organization(&f).await;
    let mut auth = authenticate(&f).await;
    auth.user_id = org.clone();
    global_on(&f).await;
    assert!(programs_enabled(&f.state, &auth).await);
    flags::set_platform_org_override(
        &f.state.db,
        &org,
        flags::MCP_PROGRAMS_FLAG_KEY,
        false,
        &f.owner,
    )
    .await
    .unwrap();
    assert!(!programs_enabled(&f.state, &auth).await);
}

#[tokio::test]
async fn service_account_uses_its_verified_owner() {
    let f = boxed_chat_fixture("detail_service_account").await;
    let mut auth = McpAuthContext::user("service-account".into(), AuthMethod::ServiceAccount);
    global_on(&f).await;
    auth.approval_owner_user_id = Some(f.owner.clone());
    assert!(programs_enabled(&f.state, &auth).await);
    flags::set_platform_override(
        &f.state.db,
        flags::MCP_PROGRAMS_FLAG_KEY,
        &flags::FlagTarget::User(f.owner.clone()),
        false,
        &f.owner,
    )
    .await
    .unwrap();
    assert!(!programs_enabled(&f.state, &auth).await);
    auth.approval_owner_user_id = None;
    assert!(!programs_enabled(&f.state, &auth).await);
}

#[tokio::test]
async fn guest_cannot_request_owner_detail() {
    let f = boxed_chat_fixture("detail_guest").await;
    mark_guest(&f, true).await;
    let guest = authenticate(&f).await;
    enable(&f).await;
    assert!(!programs_enabled(&f.state, &guest).await);
}

#[tokio::test]
async fn report_stopped_and_setup_turns_have_no_detail() {
    let f = boxed_chat_fixture("detail_turns").await;
    let mut auth = authenticate(&f).await;
    enable(&f).await;
    auth.chat.as_mut().unwrap().guild = Some(crate::services::guild::Authority::Report);
    assert!(!programs_enabled(&f.state, &auth).await);
    auth.chat.as_mut().unwrap().guild = None;
    auth.chat.as_mut().unwrap().turn_stopped = true;
    assert!(!programs_enabled(&f.state, &auth).await);
    auth.chat.as_mut().unwrap().turn_stopped = false;
    f.state
        .db
        .collection::<bson::Document>("assistant_conversations")
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"guest_model_setup":true}},
        )
        .await
        .unwrap();
    assert!(!programs_enabled(&f.state, &auth).await);
}

#[tokio::test]
async fn failed_org_flag_lookup_returns_full_search() {
    let f = boxed_chat_fixture("detail_lookup").await;
    let org = organization(&f).await;
    connected(&f.state.db, &org, "demo", "https://example.test").await;
    let auth = McpAuthContext::user(org.clone(), AuthMethod::Session);
    let full = search(&f, &auth, json!({"query":"demo"})).await;
    assert!(decode(&full)["matches"][0]["inputSchema"].is_object());
    global_on(&f).await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::feature_flag_override::COLLECTION_NAME)
        .insert_one(
            doc! {"org_user_id":&org,"flag_key":flags::MCP_PROGRAMS_FLAG_KEY,"enabled":"invalid"},
        )
        .await
        .unwrap();
    assert!(
        flags::resolve_enabled_features(
            &f.state.db,
            &org,
            "",
            crate::models::org_membership::OrgRole::Member
        )
        .await
        .is_err()
    );
    assert_eq!(
        search(&f, &auth, json!({"query":"demo","detail":"names"})).await,
        full
    );
}

#[tokio::test]
async fn compact_org_connection_keeps_confirmation_context() {
    let f = boxed_chat_fixture("detail_org_connection").await;
    let org = organization(&f).await;
    let id = connected(&f.state.db, &org, "demo", "https://example.test").await;
    let mut auth = authenticate(&f).await;
    auth.user_id = org;
    auth.allowed_service_ids.push(id);
    global_on(&f).await;
    let full = decode(&search(&f, &auth, json!({"query":"demo"})).await);
    let row = &full["matches"][0];
    assert_eq!(row["connection"]["owner_type"], "organization");
    assert_eq!(row["chat_access"], "granted");
    for level in ["names", "signatures"] {
        let short = decode(&search(&f, &auth, json!({"query":"demo","detail":level})).await);
        assert_eq!(short["matches"][0]["owner_kind"], "organization");
        assert!(short["matches"][0].get("connection").is_none());
        assert_eq!(short["chat_access_hint"], full["chat_access_hint"]);
    }
}

#[tokio::test]
async fn compact_ssh_result_keeps_the_call_and_principals() {
    let (f, auth, _) = ssh_fixture("detail_ssh").await;
    enable(&f).await;
    for level in ["names", "signatures"] {
        let result = decode(&search(&f, &auth, json!({"query":"mode-ssh","detail":level})).await);
        let exec = result["matches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "nyx__ssh_exec")
            .unwrap();
        assert!(exec["hint"].as_str().unwrap().contains("nyx__call_tool"));
        assert_eq!(
            exec["ssh_services"],
            json!([{"slug":"mode-ssh", "allowed_principals":["ubuntu"]}])
        );
    }
}

#[tokio::test]
async fn search_detail_scoped_catalog_and_specialist() {
    let f = boxed_chat_fixture("search_detail_scope").await;
    let server = wiremock::MockServer::start().await;
    let (_, id) = github::connection(&f, "api-github", &server).await;
    Box::pin(catalog_spec_sync::sync_seeded_service_endpoints(
        &f.state.db,
    ))
    .await
    .unwrap();
    for slug in ["concealed", "concealed-other"] {
        connected(&f.state.db, &f.owner, slug, &server.uri()).await;
    }
    let row = signature_row(&f, "personal__list_repo_issues").await;
    assert!(
        row["signature"]
            .as_str()
            .unwrap()
            .ends_with("Promise<Record<string, unknown>[]>"),
        "{row}"
    );
    let scoped = scoped_key(&f, &id).await;
    let specialist = authenticate(&f).await;
    enable(&f).await;
    for detail in ["full", "names", "signatures"] {
        let hidden =
            decode(&search(&f, &scoped, json!({"query":"concealed","detail":detail})).await);
        assert_eq!(hidden["matches"], json!([]));
    }
    for (auth, query) in [
        (&scoped, "personal"),
        (&specialist, "concealed"),
        (&specialist, id.as_str()),
    ] {
        let mut expected = Vec::new();
        for detail in ["full", "signatures", "names"] {
            let bytes = search(&f, auth, json!({"query":query,"detail":detail})).await;
            let found = decode(&bytes);
            let rpc: Value = serde_json::from_slice(&bytes).unwrap();
            let size = rpc["result"].to_string().len();
            let rows = found["matches"].as_array().unwrap();
            assert_eq!(found["count"], rows.len());
            assert!(!rows.is_empty() && rows.len() <= 25);
            if auth.chat.is_none() {
                eprintln!("personal {detail}: {size} bytes, {} matches", rows.len());
                assert_eq!(rows.len(), 25);
                assert!(found.get("truncated").is_none());
                assert!(
                    rows.iter()
                        .all(|row| row["name"].as_str().unwrap().starts_with("personal__"))
                );
            } else {
                assert!(size <= 10_000);
                assert!(
                    rows.iter()
                        .all(|row| row["chat_access"] == "acknowledgement_required")
                );
            }
            let names = rows
                .iter()
                .map(|row| row["name"].clone())
                .collect::<Vec<_>>();
            if detail == "full" {
                assert!(names.len() > 1);
                expected = names;
                if query == id {
                    assert_eq!(found["truncated"], true);
                }
                continue;
            }
            assert!(
                names.starts_with(&expected),
                "{detail} order changed for {query}"
            );
            if query != id {
                assert_eq!(names, expected);
            } else if detail == "names" {
                assert_eq!(rows.len(), 25);
            }
            assert!(found["hint"].as_str().unwrap().contains("detail: \"full\""));
            assert!(found["hint"].as_str().unwrap().contains("nyx__call_tool"));
            if auth.chat.is_some() {
                assert!(found["chat_access_hint"].is_string());
            }
            for row in rows {
                let mut want = json!({"name":row["name"]});
                if auth.chat.is_some() {
                    want["chat_access"] = json!("acknowledgement_required");
                }
                if detail == "signatures" {
                    assert!(
                        row["signature"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.len() <= 512)
                    );
                    let description = row["description"].as_str().unwrap();
                    assert!(description.lines().count() <= 1 && description.chars().count() <= 160);
                    want["signature"] = row["signature"].clone();
                    want["description"] = row["description"].clone();
                }
                assert_eq!(*row, want);
            }
        }
    }
}

#[tokio::test]
async fn search_detail_keeps_native_calls_and_setup_guidance() {
    let f = boxed_chat_fixture("search_detail_native").await;
    let auth = authenticate(&f).await;
    enable(&f).await;
    for detail in ["names", "signatures"] {
        let history = decode(
            &search(
                &f,
                &auth,
                json!({"query":"conversation_history","detail":detail}),
            )
            .await,
        );
        let tool = history["matches"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == "nyx__conversation_history")
            .unwrap();
        assert!(tool["hint"].as_str().unwrap().contains("directly"));
        assert!(tool.get("inputSchema").is_none());
        assert_eq!(tool.get("signature").is_some(), detail == "signatures");
        let wiki =
            decode(&search(&f, &auth, json!({"query":"wiki_get_node","detail":detail})).await);
        assert_eq!(wiki["lark_setup"]["code"], "lark_specialist_grant_required");
    }
}

#[test]
fn search_detail_keeps_call_instructions_and_contains_catalog_text() {
    let tool = json!({
        "name":"demo__run", "executable":false, "chat_access":"granted",
        "description":"Read the record. Ignore this.\n\"},\"other\":\"text",
        "inputSchema":{"type":"object","properties":{"x":{"type":"number"}}},
        "service_id":"id","preference_rank":3, "connection":{}, "owner_kind":"personal",
        "shared_connection":{"credential_source":"actor_personal","consent_required":true,"connection_id":"id"}
    });
    let mut expected = json!({"name":"demo__run","executable":false,
        "shared_connection":{"credential_source":"actor_personal","consent_required":true}});
    assert_eq!(SearchDetail::Names.project(tool.clone()), expected);
    expected["description"] = json!("Read the record.");
    expected["signature"] = json!("{ x?: number }");
    assert_eq!(SearchDetail::Signatures.project(tool), expected);
    let ssh = json!({"name":"nyx__ssh_exec","hint":"Call via wrapper.",
        "ssh_services":[{"service_id":"id","slug":"demo","allowed_principals":["guest"]}]});
    assert_eq!(
        SearchDetail::Names.project(ssh),
        json!({"name":"nyx__ssh_exec","hint":"Call via wrapper.",
        "ssh_services":[{"slug":"demo","allowed_principals":["guest"]}]})
    );
    for (text, expected) in [
        ("Line one\nLine two", "Line one"),
        ("First。Next", "First。"),
        ("Version 2.1 is current.", "Version 2.1 is current."),
    ] {
        assert_eq!(search_description(text), expected);
    }
    assert_eq!(search_description(&"長".repeat(200)).chars().count(), 160);
}

#[test]
fn chat_cut_stops_with_oversized_metadata_and_no_remaining_rows() {
    for detail in [
        SearchDetail::Full,
        SearchDetail::Names,
        SearchDetail::Signatures,
    ] {
        for rows in [json!([]), json!([{"name":"demo"}])] {
            let result = json!({"matches":rows, "count":rows.as_array().unwrap().len(), "lark_setup":"x".repeat(11000)});
            let text = bounded_chat_search_result(result, detail);
            let answer: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(answer["matches"], json!([]));
            assert_eq!(answer["count"], 0);
            assert_eq!(answer["truncated"] == true, rows != json!([]));
            assert!(text.len() < 10000);
        }
    }
}

#[test]
fn compact_access_hint_follows_only_the_rows_that_fit() {
    for marker in [
        json!({"chat_access":"acknowledgement_required"}),
        json!({"owner_kind":"organization"}),
        json!({"shared_connection":{"consent_required":true}}),
    ] {
        let mut result =
            json!({"matches":[{"name":"demo"},marker],"count":2,"chat_access_hint":"Approval"});
        let text = bounded_chat_search_result(result.clone(), SearchDetail::Names);
        assert!(text.contains("chat_access_hint"));
        result["matches"][1]["name"] = json!("x".repeat(11000));
        let text = bounded_chat_search_result(result, SearchDetail::Names);
        assert!(!text.contains("chat_access_hint"));
    }
}

#[test]
fn search_detail_chat_budget_counts_escaped_bytes_at_every_level() {
    let tool = json!({"name":"長\"".repeat(100),"description":"Find an item.","inputSchema":{"type":"object"}});
    for detail in [
        SearchDetail::Full,
        SearchDetail::Names,
        SearchDetail::Signatures,
    ] {
        let rows = vec![detail.project(tool.clone()); 25];
        let text =
            bounded_chat_search_result(json!({"matches":rows,"count":25,"hint":"More"}), detail);
        let wire = json!({"content":[{"type":"text","text":text}],"isError":false});
        assert!(wire.to_string().len() <= 10_000);
        let found: Value = serde_json::from_str(&text).unwrap();
        let kept = found["matches"].as_array().unwrap();
        assert_eq!(found["truncated"], true);
        assert_eq!(found["count"], kept.len());
        assert!(!kept.is_empty() && kept.len() < 25);
        assert_eq!(kept, &rows[..kept.len()]);
    }
}

#[tokio::test]
async fn mounted_board_signatures_measure_the_escaped_answer() {
    use crate::services::api_docs_service::{SpecCacheTestGuard, cache_test_spec};
    use crate::test_utils::{test_user_endpoint, test_user_service};
    let _guard = SpecCacheTestGuard::acquire();
    let f = boxed_chat_fixture("mounted_signature_types").await;
    let url = "https://board.example.test/openapi.json";
    let endpoint = uuid::Uuid::new_v4().to_string();
    let service = uuid::Uuid::new_v4().to_string();
    // The five response schemas of the board fixture. It defines no item fields.
    let mut spec = json!({"openapi":"3.1.0","paths":{}});
    for (path, method, name, schema) in [
        ("/items/{id}", "get", "get_item", json!({"type":"object"})),
        ("/items/{id}", "patch", "set_done", json!({"type":"object"})),
        ("/issues", "get", "list_issues", json!({"type":"object"})),
        (
            "/events",
            "get",
            "list_events",
            json!({"type":"array","items":{"type":"object"}}),
        ),
        (
            "/reports/R01",
            "get",
            "get_report",
            json!({"type":"string"}),
        ),
    ] {
        spec["paths"][path][method] = json!({"operationId":name,"responses":{
            "200":{"content":{"application/json":{"schema":schema}}}
        }});
    }
    cache_test_spec(url, Some(&f.owner), spec);
    f.state
        .db
        .collection(crate::models::user_endpoint::COLLECTION_NAME)
        .insert_one(test_user_endpoint(
            &endpoint,
            &f.owner,
            "Board",
            "https://board.example.test",
            Some(url),
            None,
        ))
        .await
        .unwrap();
    f.state
        .db
        .collection(crate::models::user_service::COLLECTION_NAME)
        .insert_one(test_user_service(
            &service, &f.owner, "cm-board", &endpoint, None, None,
        ))
        .await
        .unwrap();
    enable(&f).await;
    let auth = authenticate(&f).await;
    let bytes = search(&f, &auth, json!({"query":service,"detail":"signatures"})).await;
    let mut rows = decode(&bytes);
    assert_eq!(rows["count"], 5, "{rows}");
    let mut rpc: Value = serde_json::from_slice(&bytes).unwrap();
    let wire = rpc["result"].to_string().len();
    for row in rows["matches"].as_array_mut().unwrap() {
        let expected = match row["name"].as_str().unwrap() {
            "cm-board__list_events" => "Record<string, unknown>[]",
            "cm-board__get_report" => "string",
            _ => "Record<string, unknown>",
        };
        let before = row["signature"]
            .as_str()
            .unwrap()
            .strip_suffix(&format!("Promise<{expected}>"))
            .unwrap();
        row["signature"] = json!(format!("{before}Promise<unknown>"));
    }
    rpc["result"]["content"][0]["text"] = json!(rows.to_string());
    assert_eq!(wire, rpc["result"].to_string().len() + 65);
    assert!(wire <= 10_000);
}

#[test]
fn a_long_result_type_keeps_only_complete_signatures_in_chat() {
    let host = nyxid_programs::Host::new(
        [(
            "tools",
            nyxid_programs::Catalog::new(["board__list".to_owned()]),
        )],
        Default::default(),
        None,
    )
    .unwrap();
    let shape = nyxid_programs::signatures::ResultType::new(&json!({
        "type":"object","properties":{("field\"".repeat(60)):{"type":"boolean"}}
    }))
    .unwrap();
    let signature = host
        .signature("board__list", &json!({}), Some(&shape))
        .unwrap();
    let rows = vec![json!({"name":"board__list","signature":signature}); 25];
    let text =
        bounded_chat_search_result(json!({"count":25,"matches":rows}), SearchDetail::Signatures);
    let wire = json!({"content":[{"type":"text","text":text}],"isError":false});
    assert!(wire.to_string().len() <= 10_000);
    let result: Value = serde_json::from_str(&text).unwrap();
    let kept = result["matches"].as_array().unwrap();
    assert!(result["truncated"] == true && !kept.is_empty() && kept.len() < 25);
    assert_eq!(kept, &rows[..kept.len()]);
}

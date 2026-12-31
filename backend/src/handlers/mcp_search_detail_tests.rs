use super::*;
use crate::services::{catalog_spec_sync, feature_flag_service as flags};
use sha2::{Digest, Sha256};

async fn scoped_key(f: &Fixture, service: &str) -> McpAuthContext {
    let key = github::github_key(f, service).await;
    let mut headers = HeaderMap::new();
    headers.insert("x-api-key", key.full_key.parse().unwrap());
    authenticate_mcp(&f.state, &headers, false).await.unwrap()
}

async fn enable(f: &Fixture) {
    flags::set_platform_override(
        &f.state.db,
        "mcp:code-mode",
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

fn decode(bytes: &[u8]) -> Value {
    let rpc: Value = serde_json::from_slice(bytes).unwrap();
    let result = &rpc["result"];
    assert_eq!(result["isError"], false, "{rpc}");
    serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn search_detail_preserves_list_and_full_response_bytes() {
    let f = boxed_chat_fixture("search_detail_compat").await;
    let service = connected(&f.state.db, &f.owner, "demo", "https://example.test").await;
    let auth = scoped_key(&f, &service).await;
    let listing = list(&f, &auth).await;
    let full = search(&f, &auth, json!({"query":"demo"})).await;
    assert!(decode(&full)["matches"][0]["inputSchema"].is_object());
    assert_eq!(
        hex::encode(Sha256::digest(&listing)),
        "acfe5edd01f624595e3d34f0463a4886afc766f53251d289f3f36fd91946f9a2",
        "default tools/list bytes changed"
    );
    for detail in ["names", "invalid"] {
        assert_eq!(
            search(&f, &auth, json!({"query":"demo","detail":detail})).await,
            full
        );
    }
    enable(&f).await;
    let enabled: Value = serde_json::from_slice(&list(&f, &auth).await).unwrap();
    let tool = enabled["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "nyx__search_tools")
        .unwrap();
    assert_eq!(
        tool["inputSchema"]["properties"]["detail"]["enum"],
        json!(["names", "signatures", "full"])
    );
    for level in ["names", "signatures", "full"] {
        assert!(tool["description"].as_str().unwrap().contains(level));
    }
    assert_eq!(search(&f, &auth, json!({"query":"demo"})).await, full);
    assert_eq!(
        search(&f, &auth, json!({"query":"demo","detail":"full"})).await,
        full
    );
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

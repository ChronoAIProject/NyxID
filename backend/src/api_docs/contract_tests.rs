use super::ApiDoc;
use utoipa::OpenApi;

#[test]
fn document_size_and_build_time() {
    let mut samples = Vec::new();
    let mut bytes = Vec::new();
    for _ in 0..21 {
        let start = std::time::Instant::now();
        let document = serde_json::to_value(ApiDoc::openapi()).unwrap();
        samples.push(start.elapsed());
        bytes = serde_json::to_vec(&document).unwrap();
    }
    // An offline generator can capture the same document without credentials
    // or a running server. Keep disk I/O out of the timings.
    if let Some(output) = std::env::var_os("NYXID_API_OPENAPI_OUT") {
        std::fs::write(output, &bytes).unwrap();
    }
    samples.sort_unstable();
    eprintln!(
        "OpenAPI: {} bytes, median build and conversion {:?}",
        bytes.len(),
        samples[10]
    );
}
use axum::{body::Body, http::Request};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::LazyLock;
use tower::ServiceExt;

static DOCUMENT: LazyLock<Value> =
    LazyLock::new(|| serde_json::to_value(ApiDoc::openapi()).unwrap());

fn selected(path: &str) -> bool {
    let Some(path) = path.strip_prefix("/api/v1/") else {
        return false;
    };
    // Node agent WebSocket traffic is described in AsyncAPI.
    if path == "nodes/ws" {
        return false;
    }
    // Separate protocols: provider-specific provisioning, guest policy and
    // activities, thread and CommonMark delivery, and relay history/lookup.
    if matches!(
        path,
        "channel-bots/meta-sessions/{id}"
            | "channel-bots/meta-sessions/{id}/finish"
            | "channel-bots/meta/{platform}/exchange"
            | "channel-bots/meta/{platform}/start"
            | "channel-bots/telegram-new"
            | "channel-bots/telegram-new/claims/preview"
            | "channel-bots/telegram-new/claims/redeem"
            | "channel-bots/telegram-new/requests/{id}"
            | "channel-bots/telegram-new/requests/{id}/connect"
            | "channel-bots/telegram-new/requests/{id}/creation-link"
            | "channel-bots/telegram-new/requests/{id}/launch"
            | "channel-bots/telegram-new/requests/{id}/regenerate-username"
            | "channel-bots/{id}/activities"
            | "channel-bots/{id}/customer-setup"
            | "channel-bots/{id}/delivery"
            | "channel-bots/{id}/guest-setup"
            | "channel-bots/{id}/guest-setup/apply"
            | "channel-bots/{id}/guest-setup/draft"
            | "channel-bots/{id}/guest-setup/prepare"
            | "channel-bots/{id}/guest-setup/preview"
            | "channel-bots/{id}/guest-setup/staging"
            | "channel-bots/{id}/guest-skills"
            | "channel-bots/{id}/native-whatsapp"
            | "channel-bots/{id}/native-whatsapp/relay-verify-token"
            | "channel-conversations/{id}/activities"
            | "channel-conversations/{id}/activity-callback"
            | "channel-relay/conversations/{id}/activity-capability"
            | "channel-relay/guest-tools"
            | "channel-relay/messages/{conversation_id}"
            | "channel-relay/reply/commonmark"
            | "channel-relay/reply/update/commonmark"
            | "channel-relay/resolve-sender"
            | "channel-relay/thread-reply"
            | "channel-relay/thread-reply/commonmark"
    ) {
        return false;
    }
    matches!(path, "llm/status" | "providers/{provider_id}/connect/oauth")
        || matches!(
            path.split('/').next(),
            Some(
                "channel-bots"
                    | "channel-conversations"
                    | "channel-platforms"
                    | "channel-relay"
                    | "nodes"
                    | "triggers"
                    | "api-keys"
                    | "user-services"
                    | "keys"
                    | "catalog"
                    | "connect-links"
            )
        )
}

#[test]
fn ids_are_unique_and_management_parameters_are_typed() {
    let mut ids = BTreeSet::new();
    for (path, item) in DOCUMENT["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            if !op["responses"].is_object() {
                continue;
            }
            let id = op["operationId"].as_str().unwrap();
            assert!(!id.is_empty() && ids.insert(id), "{id} at {method} {path}");
            if !selected(path) {
                continue;
            }
            assert!(
                op["x-nyxid-credentials"]
                    .as_array()
                    .is_some_and(|a| !a.is_empty()),
                "{method} {path}"
            );
            assert_eq!(op["x-nyxid-open-response-values"], true);
            let mut params = BTreeSet::new();
            for p in op["parameters"].as_array().into_iter().flatten() {
                let name = p["name"].as_str().unwrap();
                if p["in"] == "path" {
                    assert!(
                        path.contains(&format!("{{{name}}}")) && p["required"] == true,
                        "{path} {name}"
                    );
                }
                assert!(
                    params.insert((p["in"].as_str().unwrap(), name)),
                    "duplicate {name} at {method} {path}"
                );
                assert!(p["schema"].is_object(), "{method} {path} {name}");
            }
            for segment in path.split('/').filter(|s| s.starts_with('{')) {
                assert!(
                    params.contains(&("path", &segment[1..segment.len() - 1])),
                    "{method} {path} {segment}"
                );
            }
            for (status, response) in op["responses"].as_object().unwrap() {
                if status.starts_with('2') && status != "204" {
                    assert!(
                        response["content"]
                            .as_object()
                            .is_some_and(|c| c.values().all(|v| v["schema"].is_object())),
                        "{method} {path} {status}"
                    );
                } else if response["x-nyxid-errors"].is_object()
                    || !matches!(status.as_str(), "204" | "422" | "413" | "415")
                {
                    assert_eq!(
                        response["content"]["application/json"]["schema"]["$ref"],
                        "#/components/schemas/ErrorResponse",
                        "{method} {path} {status}"
                    );
                }
            }
        }
    }
}

// Axum exposes mounted templates in Router's Debug output, but no iterator.
// Use that only to discover candidate URLs. OPTIONS checks the actual merged
// method router, including routes registered in macros and nested routers.
#[tokio::test]
async fn mounted_operations_match_the_document() {
    let app = crate::routes::build_router()
        .1
        .with_state(crate::test_utils::test_app_state_no_db().await);
    let debug = format!("{app:?}");
    let templates = regex::Regex::new(r#""(/api/v1/[^"]+)""#).unwrap();
    let paths: BTreeSet<_> = templates
        .captures_iter(&debug)
        .map(|c| c.get(1).unwrap().as_str())
        .filter(|p| selected(p))
        .collect();
    assert!(paths.contains("/api/v1/api-keys"));
    let mut mounted = BTreeSet::new();
    let placeholder = regex::Regex::new(r"\{[^}]+\}").unwrap();
    for path in paths {
        let uri = placeholder.replace_all(path, "42");
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("OPTIONS")
                    .uri(&*uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let allow = response
            .headers()
            .get("allow")
            .unwrap_or_else(|| panic!("no Allow for {path}"))
            .to_str()
            .unwrap();
        for method in allow.split(',').map(str::trim).filter(|m| *m != "HEAD") {
            mounted.insert((path, method.to_ascii_lowercase()));
        }
    }
    let mut described = BTreeSet::new();
    for (path, item) in DOCUMENT["paths"].as_object().unwrap() {
        if selected(path) {
            for (method, op) in item.as_object().unwrap() {
                if op["responses"].is_object() {
                    described.insert((path.as_str(), method.clone()));
                }
            }
        }
    }
    let differences: Vec<_> = mounted.symmetric_difference(&described).collect();
    assert!(differences.is_empty(), "{differences:?}");
}

// Subset used by these serialized DTOs. Unknown schema types fail closed.
// Deliberately omit instance values from diagnostics, including credentials.
fn matches_schema(s: &Value, v: &Value) -> bool {
    if let Some(r) = s["$ref"].as_str() {
        return matches_schema(DOCUMENT.pointer(r.strip_prefix('#').unwrap()).unwrap(), v);
    }
    for (kind, exact) in [("oneOf", true), ("anyOf", false)] {
        if let Some(choices) = s[kind].as_array() {
            let n = choices.iter().filter(|c| matches_schema(c, v)).count();
            if n == 0 || (exact && n != 1) {
                return false;
            }
        }
    }
    if s["allOf"]
        .as_array()
        .is_some_and(|a| a.iter().any(|c| !matches_schema(c, v)))
    {
        return false;
    }
    let has_type = |t: &Value| match t.as_str() {
        Some("null") => v.is_null(),
        Some("boolean") => v.is_boolean(),
        Some("string") => v.is_string(),
        Some("number") => v.is_number(),
        Some("integer") => v.is_i64() || v.is_u64(),
        Some("object") => v.is_object(),
        Some("array") => v.is_array(),
        _ => false,
    };
    if let Some(t) = s.get("type")
        && !t
            .as_array()
            .map_or_else(|| has_type(t), |a| a.iter().any(has_type))
    {
        return false;
    }
    if s["enum"].as_array().is_some_and(|a| !a.contains(v)) {
        return false;
    }
    if let Some(object) = v.as_object() {
        for key in s["required"].as_array().into_iter().flatten() {
            if !object.contains_key(key.as_str().unwrap()) {
                eprintln!("missing property {key}");
                return false;
            }
        }
        for (key, value) in object {
            if let Some(schema) = s["properties"].get(key) {
                if !matches_schema(schema, value) {
                    eprintln!("invalid property {key}");
                    return false;
                }
            } else if s["additionalProperties"] == false
                || (s["additionalProperties"].is_object()
                    && !matches_schema(&s["additionalProperties"], value))
            {
                return false;
            }
        }
    }
    if let Some(items) = v.as_array()
        && let Some(schema) = s.get("items")
    {
        return items.iter().all(|item| matches_schema(schema, item));
    }
    true
}

pub(crate) fn check_json(path: &str, method: &str, status: &str, body: &Value) {
    let s = &DOCUMENT["paths"][path][method]["responses"][status]["content"]["application/json"]["schema"];
    assert!(
        s.is_object() && matches_schema(s, body),
        "schema mismatch at {method} {path} {status}"
    );
}

#[test]
fn omission_and_null_are_independent() {
    let schema = &DOCUMENT["components"]["schemas"]["CreateApiKeyResponse"];
    assert!(
        schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("description"))
    );
    assert!(
        !schema["required"]
            .as_array()
            .unwrap()
            .contains(&json!("platform"))
    );
    assert!(matches_schema(
        &schema["properties"]["description"],
        &Value::Null
    ));
    assert!(!matches_schema(
        &schema["properties"]["platform"],
        &Value::Null
    ));
    for (model, name) in [
        ("CreateApiKeyResponse", "full_key"),
        ("CreateKeyRequest", "credential"),
        ("UpdateKeyRequest", "oauth_client_secret"),
        ("DefaultRequestHeader", "value"),
        ("CreateConnectLinkResponse", "connect_url"),
        ("CompleteConnectLinkRequest", "token"),
        ("OAuthInitiateResponse", "authorization_url"),
        ("CreateGcpServiceAccountRequest", "key_json"),
    ] {
        assert_eq!(
            DOCUMENT["components"]["schemas"][model]["properties"][name]["x-nyxid-secret"], true,
            "{model}.{name}"
        );
    }
    assert!(!matches_schema(&json!({"type":"unknown"}), &json!("value")));
    let s = &DOCUMENT["components"]["schemas"]["OAuthInitiateResponse"];
    assert!(matches_schema(
        s,
        &json!({"authorization_url":"uri","added":true})
    ));
    for value in [
        json!({}),
        json!({"authorization_url":1}),
        json!({"authorization_url":null}),
    ] {
        assert!(!matches_schema(s, &value));
    }
    check_json("/api/v1/keys", "get", "200", &json!({"keys":[]}));
}

#[test]
fn node_and_trigger_contracts() {
    let schemas = &DOCUMENT["components"]["schemas"];
    for (name, field) in [
        ("CreateRegistrationTokenResponse", "token"),
        ("NodeRotateTokenResponse", "auth_token"),
        ("CreateTriggerResponse", "secret"),
        ("UpdateTriggerResponse", "delivery_signing_secret"),
        (
            "RotateTriggerDeliverySecretResponse",
            "delivery_signing_secret",
        ),
    ] {
        assert_eq!(
            schemas[name]["properties"][field]["x-nyxid-secret"], true,
            "{name}.{field}"
        );
    }
    assert!(matches_schema(
        &schemas["MachineProfile"],
        &serde_json::to_value(nyxid_machine::MachineProfile::default()).unwrap()
    ));
    let assistant = json!({"type":"assistant","instruction":"test","agent_id":"test"});
    assert!(matches_schema(&schemas["TriggerDelivery"], &assistant));
    assert!(!matches_schema(
        &schemas["TriggerDeliveryOutput"],
        &assistant
    ));
    let actual: crate::models::trigger::TriggerDelivery =
        serde_json::from_value(assistant).unwrap();
    assert!(matches_schema(
        &schemas["TriggerDeliveryOutput"],
        &serde_json::to_value(actual).unwrap()
    ));
    for name in ["TriggerDelivery", "TriggerDeliveryOutput"] {
        assert!(
            schemas[name]["oneOf"]
                .as_array()
                .unwrap()
                .iter()
                .any(|variant| variant["properties"]["instruction"]["x-nyxid-secret"] == true)
        );
    }
    let paths = &DOCUMENT["paths"];
    assert_eq!(
        paths["/api/v1/triggers/{id}/deliveries/replay"]["post"]["x-nyxid-credentials"],
        json!(["user_session"])
    );
    assert_eq!(
        paths["/api/v1/nodes/register-token"]["post"]["responses"]["403"]["x-nyxid-errors"]["api_key_scope_forbidden"],
        9000
    );
    assert!(matches_schema(
        &schemas["InjectionMethod"],
        &json!("query-param")
    ));
}

#[test]
fn channel_secrets_and_binary_delivery() {
    let schemas = &DOCUMENT["components"]["schemas"];
    for (model, field) in [
        ("CreateChannelBotRequest", "bot_token"),
        ("UpdateChannelBotRequest", "app_secret"),
        ("ChannelManagedStartResponse", "authorization_url"),
        ("AsyncReplyBody", "text"),
    ] {
        assert_eq!(
            schemas[model]["properties"][field]["x-nyxid-secret"], true,
            "{model}.{field}"
        );
    }
    assert_eq!(
        schemas["ChannelManagedCompleteRequest"]["x-nyxid-secret"],
        true
    );
    let paths = &DOCUMENT["paths"];
    assert_eq!(
        schemas["ChannelBotDetailResponse"]["properties"]["webhook_ingestion"]["type"],
        "boolean"
    );
    assert_eq!(
        schemas["ChannelBotDetailResponse"]["additionalProperties"]["type"],
        "string"
    );
    assert!(matches_schema(
        &schemas["ChannelManagedEvent"],
        &json!({"stage":"checking"})
    ));
    assert!(matches_schema(
        &schemas["ChannelManagedEvent"],
        &json!({"error":"bad_request","error_code":1000,"message":"invalid input"})
    ));
    let attachment =
        &paths["/api/v1/channel-relay/messages/{message_id}/attachments/{index}"]["get"];
    assert_eq!(
        attachment["responses"]["200"]["content"]["*/*"]["schema"]["format"],
        "binary"
    );
    assert_eq!(
        attachment["responses"]["413"]["x-nyxid-errors"]["channel_media_too_large"],
        10013
    );
    assert_eq!(
        attachment["x-nyxid-credentials"],
        json!(["api_key", "reply_token"])
    );
    assert_eq!(
        paths["/api/v1/channel-relay/send"]["post"]["x-nyxid-credentials"],
        json!(["user_session", "api_key"])
    );
    assert!(matches_schema(
        &schemas["OutboundAttachment"],
        &json!({"kind":"image","source":{"type":"url","url":"https://example.test/image"}})
    ));
    assert!(
        schemas["PlatformItem"]["properties"]["platform"]
            .get("enum")
            .is_none()
    );
}

#[test]
fn creation_retry_contract_has_a_typed_conflict_and_optional_header() {
    use crate::errors::CreationConflict;
    let paths: BTreeSet<_> = DOCUMENT["paths"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(_, item)| item["post"]["x-nyxid-idempotency"].is_object())
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(
        paths,
        BTreeSet::from([
            "/api/v1/api-keys",
            "/api/v1/keys",
            "/api/v1/triggers",
            "/api/v1/nodes/register-token"
        ])
    );
    for path in ["/api/v1/channel-bots", "/api/v1/channel-relay/send"] {
        let op = &DOCUMENT["paths"][path]["post"];
        assert!(op["requestBody"].is_object());
        assert!(!op["parameters"].as_array().is_some_and(|parameters| {
            parameters.iter().any(|p| p["name"] == "Idempotency-Key")
        }));
    }
    for path in [
        "/api/v1/connect-links",
        "/api/v1/api-keys/{key_id}/rotate",
        "/api/v1/channel-bots",
        "/api/v1/channel-bots/managed-onboarding/{platform}/start",
        "/api/v1/channel-bots/managed-onboarding/{platform}/complete",
        "/api/v1/nodes/{node_id}/rotate-token",
        "/api/v1/triggers/{id}/rotate-secret",
        "/api/v1/triggers/{id}/rotate-delivery-secret",
    ] {
        assert!(
            DOCUMENT["paths"][path]["post"]["description"]
                .as_str()
                .is_some_and(|description| description.contains("Idempotency-Key")),
            "missing retry guidance on {path}"
        );
    }
    for path in paths {
        let op = &DOCUMENT["paths"][path]["post"];
        assert!(
            op["description"]
                .as_str()
                .unwrap()
                .contains("Idempotency-Key")
        );
        assert!(
            op["parameters"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["name"] == "Idempotency-Key"
                    && p["in"] == "header"
                    && p["required"] != true)
        );
        assert_eq!(op["responses"]["409"]["x-nyxid-errors"]["conflict"], 1004);
        let retry = &op["x-nyxid-idempotency"];
        assert_eq!(retry["windowSeconds"], 86400);
        for reason in [
            CreationConflict::Mismatch,
            CreationConflict::Unsettled,
            CreationConflict::Completed {
                resource_id: "id".into(),
                secret_unavailable: true,
            },
        ] {
            let error = crate::errors::AppError::CreationConflict(reason).response_body();
            assert!(matches_schema(
                &retry["conflictDetails"],
                &error.details.unwrap()
            ));
        }
    }
}

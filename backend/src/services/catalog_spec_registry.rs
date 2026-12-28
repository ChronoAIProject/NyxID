//! Registry of NyxID-hosted curated OpenAPI overlays for seeded catalog
//! services.
//!
//! Each overlay is a small, hand-curated OpenAPI 3.1 document embedded at
//! compile time from `backend/specs/catalog/`, annotated with
//! `x-aevatar-tool` markers, and served publicly at
//! `/api/v1/catalog-specs/{spec_key}/openapi.json`. The overlays are the
//! source of truth for the `ServiceEndpoint` rows that
//! `catalog_spec_sync` materializes at startup, which in turn drive the
//! `service_id + endpoint_id` operation catalog consumed by Aevatar
//! workflow admission via `GET /api/v1/mcp/config` (issue #1290).
//!
//! Several catalog slugs can share one spec key when the underlying API
//! surface is identical (e.g. `api-github` / `api-github-pat`, or the
//! Lark / Feishu domain pairs).

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

const SPEC_PATH_PREFIX: &str = "/api/v1/catalog-specs/";
const SPEC_PATH_SUFFIX: &str = "/openapi.json";
pub(super) const GITHUB_CONTENTS: &str = "/repos/{owner}/{repo}/contents/{path}";
pub(crate) const GITHUB_REFS: &str = "/repos/{owner}/{repo}/git/refs/{ref}";
pub(super) const GITHUB_JOB_LOG: &str = "/repos/{owner}/{repo}/actions/jobs/{job_id}/logs";
pub(super) const GITHUB_MERGE: &str = "/repos/{owner}/{repo}/pulls/{pull_number}/merge";

/// Embedded overlay documents, keyed by the spec key used in the hosted
/// URL path.
const HOSTED_SPEC_SOURCES: &[(&str, &str)] = &[
    (
        "nyx-panel",
        include_str!("../../specs/catalog/nyx-panel.openapi.json"),
    ),
    (
        "stripe",
        include_str!("../../specs/catalog/stripe.openapi.json"),
    ),
    (
        "chrono-sandbox",
        include_str!("../../specs/catalog/chrono-sandbox.openapi.json"),
    ),
    (
        "cloudflare",
        include_str!("../../specs/catalog/cloudflare.openapi.json"),
    ),
    (
        "supabase-management",
        include_str!("../../specs/catalog/supabase-management.openapi.json"),
    ),
    (
        "railway",
        include_str!("../../specs/catalog/railway.openapi.json"),
    ),
    (
        "ifttt-mcp",
        include_str!("../../specs/catalog/ifttt-mcp.openapi.json"),
    ),
    (
        "ifttt",
        include_str!("../../specs/catalog/ifttt.openapi.json"),
    ),
    (
        "notion",
        include_str!("../../specs/catalog/notion.openapi.json"),
    ),
    (
        "aurinko",
        include_str!("../../specs/catalog/aurinko.openapi.json"),
    ),
    (
        "anthropic",
        include_str!("../../specs/catalog/anthropic.openapi.json"),
    ),
    (
        "cohere",
        include_str!("../../specs/catalog/cohere.openapi.json"),
    ),
    (
        "deepseek",
        include_str!("../../specs/catalog/deepseek.openapi.json"),
    ),
    (
        "discord",
        include_str!("../../specs/catalog/discord.openapi.json"),
    ),
    (
        "discord-bot",
        include_str!("../../specs/catalog/discord-bot.openapi.json"),
    ),
    (
        "elevenlabs",
        include_str!("../../specs/catalog/elevenlabs.openapi.json"),
    ),
    (
        "facebook",
        include_str!("../../specs/catalog/facebook.openapi.json"),
    ),
    (
        "firecrawl",
        include_str!("../../specs/catalog/firecrawl.openapi.json"),
    ),
    (
        "github",
        include_str!("../../specs/catalog/github.openapi.json"),
    ),
    (
        "google",
        include_str!("../../specs/catalog/google.openapi.json"),
    ),
    (
        "google-ai",
        include_str!("../../specs/catalog/google-ai.openapi.json"),
    ),
    (
        "google-calendar",
        include_str!("../../specs/catalog/google-calendar.openapi.json"),
    ),
    (
        "google-gmail",
        include_str!("../../specs/catalog/google-gmail.openapi.json"),
    ),
    (
        "google-drive",
        include_str!("../../specs/catalog/google-drive.openapi.json"),
    ),
    (
        "google-docs",
        include_str!("../../specs/catalog/google-docs.openapi.json"),
    ),
    (
        "google-sheets",
        include_str!("../../specs/catalog/google-sheets.openapi.json"),
    ),
    (
        "google-slides",
        include_str!("../../specs/catalog/google-slides.openapi.json"),
    ),
    (
        "lark",
        include_str!("../../specs/catalog/lark.openapi.json"),
    ),
    (
        "lark-bot",
        include_str!("../../specs/catalog/lark-bot.openapi.json"),
    ),
    (
        "linkedin",
        include_str!("../../specs/catalog/linkedin.openapi.json"),
    ),
    (
        "microsoft-graph",
        include_str!("../../specs/catalog/microsoft-graph.openapi.json"),
    ),
    (
        "mistral",
        include_str!("../../specs/catalog/mistral.openapi.json"),
    ),
    (
        "openai",
        include_str!("../../specs/catalog/openai.openapi.json"),
    ),
    (
        "openrouter",
        include_str!("../../specs/catalog/openrouter.openapi.json"),
    ),
    (
        "reddit",
        include_str!("../../specs/catalog/reddit.openapi.json"),
    ),
    (
        "slack",
        include_str!("../../specs/catalog/slack.openapi.json"),
    ),
    (
        "spotify",
        include_str!("../../specs/catalog/spotify.openapi.json"),
    ),
    (
        "telegram-bot",
        include_str!("../../specs/catalog/telegram-bot.openapi.json"),
    ),
    (
        "telnyx",
        include_str!("../../specs/catalog/telnyx.openapi.json"),
    ),
    (
        "twitch",
        include_str!("../../specs/catalog/twitch.openapi.json"),
    ),
    (
        "twilio",
        include_str!("../../specs/catalog/twilio.openapi.json"),
    ),
    (
        "twitter",
        include_str!("../../specs/catalog/twitter.openapi.json"),
    ),
];

/// Catalog service slug -> spec key.
const SLUG_TO_SPEC_KEY: &[(&str, &str)] = &[
    ("chrono-sandbox", "chrono-sandbox"),
    ("api-ifttt", "ifttt"),
    ("api-ifttt-mcp", "ifttt-mcp"),
    ("api-notion", "notion"),
    ("api-stripe", "stripe"),
    ("api-aurinko", "aurinko"),
    ("api-discord", "discord"),
    ("api-discord-bot", "discord-bot"),
    ("api-cloudflare", "cloudflare"),
    ("api-supabase-management", "supabase-management"),
    ("api-railway", "railway"),
    ("api-elevenlabs", "elevenlabs"),
    ("api-facebook", "facebook"),
    ("api-feishu", "lark"),
    ("api-feishu-bot", "lark-bot"),
    ("api-firecrawl", "firecrawl"),
    ("api-github", "github"),
    ("api-github-pat", "github"),
    ("api-google", "google"),
    ("api-google-workspace", "google-workspace"),
    ("api-google-calendar", "google-calendar"),
    ("api-google-drive", "google-drive"),
    ("api-google-gmail", "google-gmail"),
    ("api-google-docs", "google-docs"),
    ("api-google-sheets", "google-sheets"),
    ("api-google-slides", "google-slides"),
    ("api-lark", "lark"),
    ("api-lark-bot", "lark-bot"),
    ("api-linkedin", "linkedin"),
    ("api-microsoft", "microsoft-graph"),
    ("api-reddit", "reddit"),
    ("api-slack", "slack"),
    ("api-slack-bot", "slack"),
    ("api-spotify", "spotify"),
    ("api-telegram-bot", "telegram-bot"),
    ("api-telnyx", "telnyx"),
    ("api-twitch", "twitch"),
    ("api-twilio", "twilio"),
    ("api-twitter", "twitter"),
    ("llm-anthropic", "anthropic"),
    ("llm-cohere", "cohere"),
    ("llm-deepseek", "deepseek"),
    ("llm-google-ai", "google-ai"),
    ("llm-mistral", "mistral"),
    ("llm-openai", "openai"),
    ("llm-openrouter", "openrouter"),
];

static PARSED_SPECS: LazyLock<HashMap<&'static str, Arc<serde_json::Value>>> = LazyLock::new(
    || {
        let mut specs: HashMap<_, _> = HOSTED_SPEC_SOURCES
            .iter()
            .map(|(key, source)| {
                let parsed =
                    serde_json::from_str::<serde_json::Value>(source).unwrap_or_else(|error| {
                        panic!("embedded catalog spec '{key}' is not valid JSON: {error}")
                    });
                (*key, Arc::new(parsed))
            })
            .collect();
        // Drive owns the editor bundle; Workspace adds Calendar and Gmail.
        let mut drive = (*specs["google-drive"]).clone();
        drive["info"]["description"] =
            "Google Drive file operations and Docs, Sheets, and Slides editing through one Google OAuth connection. Editor paths declare their Google API servers and accept the full Drive scope, subject to file permissions. Startup automatically activates recognized seeded editor routing. If reconciliation is incomplete, workspace_destinations_not_activated (12300) directs operators to the startup logs and service configuration."
                .into();
        for key in ["google-docs", "google-sheets", "google-slides"] {
            let servers = specs[key]["servers"].clone();
            for (path, item) in specs[key]["paths"].as_object().expect("Product paths") {
                let mut item = item.clone();
                item["servers"] = servers.clone();
                assert!(
                    drive["paths"]
                        .as_object_mut()
                        .expect("Drive paths")
                        .insert(path.clone(), item)
                        .is_none(),
                    "Duplicate Drive path"
                );
            }
        }
        specs.insert("google-drive", Arc::new(drive.clone()));
        let mut workspace = drive;
        workspace["info"]["title"] = "Google Workspace".into();
        workspace["info"]["description"] =
            "Google Workspace uses one Google OAuth connection for Drive, Calendar, Gmail, Docs, Sheets, and Slides. The root server https://www.googleapis.com serves Drive, Calendar, and Gmail; Docs, Sheets, and Slides paths declare their respective https://docs.googleapis.com, https://sheets.googleapis.com, and https://slides.googleapis.com servers. Standard OpenAPI server precedence applies: operation servers override path servers, which override the root server. Startup automatically activates recognized seeded editor routing. If reconciliation is incomplete, workspace_destinations_not_activated (12300) directs operators to the startup logs and service configuration."
                .into();
        for key in ["google-calendar", "google-gmail"] {
            for (path, item) in specs[key]["paths"].as_object().expect("Product paths") {
                assert!(
                    workspace["paths"]
                        .as_object_mut()
                        .expect("Workspace paths")
                        .insert(path.clone(), item.clone())
                        .is_none(),
                    "Duplicate Workspace path"
                );
            }
        }
        specs.insert("google-workspace", Arc::new(workspace));
        specs
    },
);

/// What an overlay says about an operation's effect on existing data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OperationMarks {
    /// `x-aevatar-tool.destructive`: the operation deletes or replaces data.
    pub destructive: bool,
    /// NyxID's `x-nyxid-changes-existing`: whether the operation changes or
    /// removes what exists, where its method says otherwise (a POST that
    /// edits, a PUT that only acts). `None` leaves it to the method.
    /// Aevatar's marker is Aevatar's contract; NyxID adds its own rather
    /// than change it.
    pub changes_existing: Option<bool>,
    /// NyxID-owned append-only attestation, matched by exact route only.
    pub append_only: bool,
    pub append_only_query: Option<&'static serde_json::Map<String, serde_json::Value>>,
}

impl OperationMarks {
    pub fn of(operation: &'static serde_json::Value) -> Self {
        Self {
            destructive: operation["x-aevatar-tool"]["destructive"].as_bool() == Some(true),
            changes_existing: operation["x-nyxid-changes-existing"].as_bool(),
            append_only: operation["x-nyxid-append-only"].as_bool() == Some(true),
            append_only_query: operation["x-nyxid-append-only-query"].as_object(),
        }
    }
}

/// The marks of each overlay's operations, by spec key, keyed by endpoint
/// name (sanitized operation ID) and by `METHOD path` route.
static OPERATION_MARKS: LazyLock<HashMap<&'static str, HashMap<String, OperationMarks>>> =
    LazyLock::new(|| {
        PARSED_SPECS
            .iter()
            .map(|(key, spec)| {
                let mut operations = HashMap::new();
                for (path, item) in spec["paths"].as_object().into_iter().flatten() {
                    for (method, operation) in item.as_object().into_iter().flatten() {
                        let marks = OperationMarks::of(operation);
                        if marks == OperationMarks::default() {
                            continue;
                        }
                        operations.insert(format!("{} {path}", method.to_ascii_uppercase()), marks);
                        if let Some(id) = operation["operationId"].as_str() {
                            operations.insert(super::openapi_parser::sanitize_name(id), marks);
                        }
                    }
                }
                (*key, operations)
            })
            .collect()
    });

/// What the hosted overlay of a catalog service says about this operation,
/// matched literally by name or route. Marks that narrow (destructive,
/// changes existing) match either; "only acts" (`changes_existing: false`)
/// needs the exact route, since it widens what guests may do.
pub fn operation_marks(slug: &str, method: &str, path: &str, name: &str) -> OperationMarks {
    let Some(operations) = spec_key_for_slug(slug).and_then(|key| OPERATION_MARKS.get(key)) else {
        return OperationMarks::default();
    };
    let by_name = operations.get(name).copied().unwrap_or_default();
    let by_route = operations
        .get(&format!("{} {path}", method.to_ascii_uppercase()))
        .copied()
        .unwrap_or_default();
    OperationMarks {
        destructive: by_name.destructive || by_route.destructive,
        append_only: by_route.append_only,
        append_only_query: by_route.append_only_query,
        changes_existing: if by_name.changes_existing == Some(true)
            || by_route.changes_existing == Some(true)
        {
            Some(true)
        } else {
            by_route.changes_existing
        },
    }
}

type CompiledRoute = (
    crate::models::downstream_service::ProxyOperationRule,
    super::mcp_service::McpDurableEndpointMetadata,
);

/// Use the same constrained templates for raw HTTP and generic MCP calls.
static COMPILED_ROUTES: LazyLock<HashMap<&'static str, Vec<CompiledRoute>>> = LazyLock::new(|| {
    let mut specs = HashMap::new();
    for (&key, spec) in PARSED_SPECS.iter() {
        let mut routes = Vec::new();
        for (template, item) in spec["paths"].as_object().into_iter().flatten() {
            for (method, operation) in item.as_object().into_iter().flatten() {
                if operation.get("operationId").is_none() {
                    continue;
                }
                let Ok(rule) = super::proxy_authorization::rule_from_endpoint(
                    method,
                    template,
                    operation.get("parameters"),
                ) else {
                    continue;
                };
                let marks = OperationMarks::of(operation);
                let risk = operation["x-aevatar-tool"]["readOnly"]
                    .as_bool()
                    .map(|read| {
                        use crate::models::service_endpoint::EndpointRisk;
                        if read {
                            EndpointRisk::Read
                        } else {
                            EndpointRisk::Write
                        }
                    });
                routes.push((
                    rule,
                    super::mcp_service::McpDurableEndpointMetadata {
                        catalog_contract: true,
                        risk,
                        destructive: marks.destructive,
                        changes_existing: marks.changes_existing,
                        append_only: marks.append_only,
                        append_only_query: marks.append_only_query,
                        ..Default::default()
                    },
                ));
            }
        }
        specs.insert(key, routes);
    }
    specs
});

pub(crate) fn matched_template(
    slug: &str,
    method: &str,
    path: &super::proxy_authorization::CanonicalPath,
) -> Option<&'static str> {
    COMPILED_ROUTES
        .get(spec_key_for_slug(slug)?)?
        .iter()
        .find_map(|(rule, _)| {
            super::proxy_authorization::rule_matches(rule, method, path)
                .then_some(rule.path_template.as_str())
        })
}

pub(crate) fn compiled_effects(
    key: &str,
    method: &reqwest::Method,
    path: &super::proxy_authorization::CanonicalPath,
    query: Option<&str>,
    method_override: bool,
) -> Option<super::mcp_service::OperationEffects> {
    let mut effects = None;
    for (rule, metadata) in COMPILED_ROUTES.get(key)? {
        if super::proxy_authorization::rule_matches(rule, method.as_str(), path) {
            effects = Some(super::agent_operation_scope_service::intersect_effects(
                effects,
                super::mcp_service::request_effects(method, *metadata, query, method_override),
            ));
        }
    }
    effects
}

/// Parsed overlay document for a spec key (the `{spec_key}` URL segment).
pub fn spec_for_key(spec_key: &str) -> Option<Arc<serde_json::Value>> {
    PARSED_SPECS.get(spec_key).cloned()
}

/// Spec key registered for a catalog service slug, if the slug is hydrated.
pub fn spec_key_for_slug(slug: &str) -> Option<&'static str> {
    SLUG_TO_SPEC_KEY
        .iter()
        .find(|(candidate, _)| *candidate == slug)
        .map(|(_, key)| *key)
}

/// Parsed overlay document for a catalog service slug.
pub fn spec_for_slug(slug: &str) -> Option<Arc<serde_json::Value>> {
    spec_key_for_slug(slug).and_then(spec_for_key)
}

/// Resolve either supported identifier on the hosted spec route.
pub fn spec_for_key_or_slug(key_or_slug: &str) -> Option<Arc<serde_json::Value>> {
    spec_for_key(key_or_slug).or_else(|| spec_for_slug(key_or_slug))
}

/// Relative hosted path (`/api/v1/catalog-specs/{spec_key}/openapi.json`)
/// for a catalog service slug.
pub fn spec_path_for_slug(slug: &str) -> Option<String> {
    spec_key_for_slug(slug).map(|key| format!("{SPEC_PATH_PREFIX}{key}{SPEC_PATH_SUFFIX}"))
}

/// Parsed overlay document for a hosted URL path, used to short-circuit
/// spec fetches that point back at this deployment.
pub fn spec_for_url_path(path: &str) -> Option<Arc<serde_json::Value>> {
    let spec_key = path
        .strip_prefix(SPEC_PATH_PREFIX)?
        .strip_suffix(SPEC_PATH_SUFFIX)?;
    if spec_key.is_empty() || spec_key.contains('/') {
        return None;
    }
    spec_for_key_or_slug(spec_key)
}

/// Catalog service slugs that have a hosted overlay.
pub fn hydrated_slugs() -> impl Iterator<Item = &'static str> {
    SLUG_TO_SPEC_KEY.iter().map(|(slug, _)| *slug)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_instance_contract_exposes_camera_images_without_management() {
        let spec = spec_for_key("nyx-panel").unwrap();
        let endpoints =
            super::super::openapi_parser::parse_hosted_openapi_spec_value(&spec).unwrap();
        let camera = endpoints
            .iter()
            .find(|endpoint| endpoint.name == "take_camera_photo")
            .unwrap();
        assert_eq!(camera.method, "POST");
        assert_eq!(camera.path, "/camera/capture");
        assert_eq!(camera.response.content_types, vec!["image/jpeg"]);
        for endpoint in &endpoints {
            assert!(matches!(
                endpoint.path.as_str(),
                "/status"
                    | "/openapi.json"
                    | "/camera"
                    | "/camera/capture"
                    | "/camera/snapshot.jpg"
                    | "/lcd/snapshot.jpg"
                    | "/lcd/screen"
                    | "/lcd/image"
                    | "/lcd/text"
                    | "/lcd/clear"
                    | "/lcd/default-image"
                    | "/lcd/brightness"
                    | "/config/audio"
                    | "/voice/input-mode"
                    | "/voice"
                    | "/voice/open"
                    | "/voice/agents"
                    | "/voice/agents/refresh"
                    | "/voice/start"
                    | "/voice/hold"
                    | "/voice/say"
                    | "/voice/microphone"
                    | "/voice/stop"
            ));
            assert!(
                endpoint.origin.is_none(),
                "Device routing belongs to the connection"
            );
        }
        assert_eq!(endpoints.len(), 27);
        let mode = endpoints
            .iter()
            .find(|e| e.name == "set_voice_input_mode")
            .unwrap();
        let schema = mode.request_body_schema.as_ref().unwrap();
        assert_eq!(schema["additionalProperties"], false);
        assert!(schema["properties"].get("agent_id").is_none());
        assert!(spec_for_slug("nyx-panel").is_none());
    }

    /// Guests' default access follows what overlays say about an operation:
    /// Aevatar's destructive marker and NyxID's own changes-existing marker,
    /// matched by endpoint name or route.
    #[test]
    fn overlays_say_what_operations_do_to_existing_data() {
        let marks = operation_marks;
        assert!(
            marks(
                "api-telegram-bot",
                "POST",
                "/deleteMessage",
                "delete_message"
            )
            .destructive
        );
        assert!(marks("api-telegram-bot", "post", "/deleteMessage", "renamed").destructive);
        assert_eq!(
            marks("api-telegram-bot", "POST", "/sendMessage", "send_message"),
            OperationMarks::default()
        );
        assert!(
            marks(
                "api-google-sheets",
                "POST",
                "/v4/spreadsheets/{spreadsheetId}/values/{range}:clear",
                "sheets_clear_values"
            )
            .destructive
        );
        // A POST that edits, and a PUT that only acts.
        assert_eq!(
            marks("api-slack", "POST", "/chat.update", "x").changes_existing,
            Some(true)
        );
        assert_eq!(
            marks(
                "api-telegram-bot",
                "POST",
                "/editMessageText",
                "edit_message_text"
            )
            .changes_existing,
            Some(true)
        );
        assert_eq!(
            marks("api-spotify", "PUT", "/me/player/play", "start_playback").changes_existing,
            Some(false)
        );
        // "Only acts" widens, so it needs the exact route, not just a name.
        assert_eq!(
            marks("api-spotify", "PATCH", "/anything", "start_playback").changes_existing,
            None
        );
        // "Edits" narrows, so a name is enough.
        assert_eq!(
            marks("api-slack", "POST", "/elsewhere", "chat_update").changes_existing,
            Some(true)
        );
        // A PATCH update is left to its method; Aevatar's markers are as they were.
        assert_eq!(
            marks("api-google", "PATCH", "/nowhere", "calendar_update_event"),
            OperationMarks::default()
        );
        assert_eq!(
            marks("custom-service", "DELETE", "/x", "delete_x"),
            OperationMarks::default()
        );
    }

    /// Frozen from 28fd2c44, including the original eight api-google operations.
    /// Six Drive contracts were deliberately corrected for automatic activation;
    /// the Sheets metadata read also accepts repeated A1 ranges.
    #[test]
    fn google_upload_projection_and_full_http_contracts_are_pinned() {
        let contracts: serde_json::Value = serde_json::from_str(include_str!(
            "../../specs/fixtures/google-http-contracts.json"
        ))
        .unwrap();
        for slug in ["api-google-drive", "api-google-workspace"] {
            let spec = spec_for_slug(slug).unwrap();
            let parsed =
                crate::services::openapi_parser::parse_hosted_openapi_spec_value(&spec).unwrap();
            assert_eq!(
                parsed.len(),
                if slug.ends_with("workspace") { 38 } else { 22 }
            );
            for endpoint in parsed {
                let contract = &contracts[&endpoint.name];
                let operation = &spec["paths"][&endpoint.path][endpoint.method.to_lowercase()];
                assert_eq!(
                    operation["parameters"], contract["parameters"],
                    "{}",
                    endpoint.name
                );
                assert_eq!(
                    operation["requestBody"], contract["requestBody"],
                    "{}",
                    endpoint.name
                );
                assert_eq!(endpoint.method, contract["method"]);
                assert_eq!(endpoint.path, contract["path"]);
                if !matches!(
                    endpoint.name.as_str(),
                    "drive_upload_file" | "drive_upload_file_content"
                ) {
                    continue;
                }
                assert_eq!(
                    operation["requestBody"]["content"]["multipart/related"]["schema"]["type"],
                    "string"
                );
                assert!(
                    operation["requestBody"]["content"]["multipart/related"]["schema"]["example"]
                        .as_str()
                        .unwrap()
                        .contains("text/html")
                );
                let param = endpoint
                    .parameters
                    .as_ref()
                    .unwrap()
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["name"] == "uploadType")
                    .unwrap();
                assert_eq!(param["schema"]["enum"], serde_json::json!(["media"]));
                assert_eq!(param["x-nyxid-mcp-enum"], serde_json::json!(["media"]));
                let full_param = operation["parameters"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["name"] == "uploadType")
                    .unwrap();
                assert_eq!(
                    full_param["schema"]["enum"],
                    serde_json::json!(["media", "multipart"])
                );
                assert_eq!(
                    endpoint.request_content_type.as_deref(),
                    Some("application/octet-stream")
                );
            }
        }
    }

    #[test]
    fn existing_google_operation_contracts_are_additive() {
        use sha2::{Digest, Sha256};
        let frozen: serde_json::Value = serde_json::from_str(include_str!(
            "../../specs/fixtures/google-existing-operations.json"
        ))
        .unwrap();
        for (slug, operations) in frozen.as_object().unwrap() {
            let spec = spec_for_slug(slug).unwrap();
            for pinned in operations.as_array().unwrap() {
                let path = pinned["path"].as_str().unwrap();
                let method = pinned["method"].as_str().unwrap().to_ascii_lowercase();
                let operation = &spec["paths"][path][&method];
                assert_eq!(
                    operation["operationId"], pinned["operation_id"],
                    "{slug} {method} {path}"
                );
                let mut canonical = operation.clone();
                canonical.sort_all_objects();
                let digest = hex::encode(Sha256::digest(serde_json::to_vec(&canonical).unwrap()));
                assert_eq!(
                    digest, pinned["operation_sha256"],
                    "changed existing contract: {slug} {method} {path}"
                );
            }
        }
    }

    #[test]
    fn google_editor_operations_have_verified_origins_scopes_and_policies() {
        use crate::services::google_workspace::{DRIVE, GoogleProduct};
        let evidence: serde_json::Value = serde_json::from_str(include_str!(
            "../../specs/fixtures/google-editor-scope-acceptance.json"
        ))
        .unwrap();
        for (slug, proof) in evidence.as_object().unwrap() {
            let product = GoogleProduct::from_slug(slug).unwrap();
            let spec = spec_for_slug(slug).unwrap();
            assert_eq!(
                spec["servers"],
                serde_json::json!([{ "url": proof["origin"] }])
            );
            let policy = product.operation_policy().unwrap();
            let operations = proof["operations"].as_object().unwrap();
            assert_eq!(policy.rules.len(), operations.len());
            let defaults = product.default_scopes();
            let allowed = product.allowed_scopes();
            assert!(defaults.iter().any(|scope| scope == DRIVE));
            for (id, operation) in operations {
                let path = operation["path"].as_str().unwrap();
                let method = operation["method"].as_str().unwrap();
                assert_eq!(
                    spec["paths"][path][method.to_ascii_lowercase()]["operationId"],
                    *id
                );
                let scopes = operation["accepted_scopes"].as_array().unwrap();
                assert!(
                    scopes.iter().any(|scope| scope == DRIVE),
                    "{id} does not accept Drive"
                );
                assert!(
                    scopes
                        .iter()
                        .any(|scope| defaults.iter().any(|s| scope == s))
                );
                assert!(
                    scopes
                        .iter()
                        .any(|scope| allowed.iter().any(|s| scope == s))
                );
                let rule = policy
                    .rules
                    .iter()
                    .find(|rule| rule.method == method && rule.path_template == path)
                    .unwrap();
                if path.contains("{range}") {
                    assert_eq!(
                        rule.path_parameter_constraints.get("range"),
                        Some(
                            &crate::models::downstream_service::ProxyPathConstraint::SheetsA1Range
                        )
                    );
                } else {
                    assert!(rule.path_parameter_constraints.is_empty());
                }
            }
        }
    }
    use std::collections::HashSet;

    use crate::services::openapi_parser;

    #[test]
    fn lark_base_write_registry_exposes_readonly_field_pages_and_closed_trusted_composite_for_all_four_slugs()
     {
        for slug in ["api-lark", "api-lark-bot", "api-feishu", "api-feishu-bot"] {
            let spec = spec_for_slug(slug).unwrap();
            let endpoints = openapi_parser::parse_openapi_spec_value(&spec).unwrap();
            let fields = endpoints
                .iter()
                .find(|ep| ep.name == "bitable_fields_list")
                .unwrap();
            assert_eq!(fields.method, "GET");
            assert_eq!(
                fields.path,
                "/bitable/v1/apps/{app_token}/tables/{table_id}/fields"
            );
            assert_eq!(
                fields.risk,
                Some(crate::models::service_endpoint::EndpointRisk::Read)
            );
            let parameters = fields.parameters.as_ref().unwrap().as_array().unwrap();
            for name in ["page_size", "page_token"] {
                assert!(
                    parameters
                        .iter()
                        .any(|p| p["name"] == name && p["in"] == "query" && p["required"] == false)
                );
            }
            let composite = endpoints
                .iter()
                .find(|ep| ep.name == "bitable_record_create_with_attachments")
                .unwrap();
            assert_eq!(composite.method, "POST");
            assert_eq!(
                composite.path,
                crate::services::lark_attachment_tool::COMPOSITE_PATH
            );
            assert_eq!(
                composite.request_content_type.as_deref(),
                Some("application/json")
            );
            let body = composite.request_body_schema.as_ref().unwrap();
            assert_eq!(
                body["required"],
                serde_json::json!(["fields", "attachments"])
            );
            assert_eq!(body["additionalProperties"], false);
            let mark = &spec["paths"][crate::services::lark_attachment_tool::COMPOSITE_PATH]["post"]
                ["x-nyxid-managed-operation"];
            assert_eq!(
                mark,
                &serde_json::json!({"kind":"lark_bitable_record_with_attachments","version":1,
                "fields_operation":"bitable_fields_list","upload_operation":"bitable_media_upload","create_operation":"bitable_record_create"})
            );
        }
    }

    #[test]
    fn lark_wiki_lookup_registered_for_four_slugs_with_raw_read_contract() {
        for slug in super::super::lark_wiki::SLUGS {
            let spec = spec_for_slug(slug).unwrap();
            let inputs = crate::services::openapi_parser::parse_openapi_spec_value(&spec).unwrap();
            let endpoint = inputs.iter().find(|e| e.name == "wiki_get_node").unwrap();
            assert_eq!(endpoint.method, "GET");
            let mark = &spec["paths"][&endpoint.path]["get"]["x-aevatar-tool"];
            assert_eq!(mark["readOnly"], true);
            assert_eq!(mark["destructive"], false);
            assert_eq!(mark["requiresApproval"], false);
            let schema = &spec["paths"][&endpoint.path]["get"]["parameters"];
            assert_eq!(schema.as_array().unwrap().len(), 1);
            assert_eq!(schema[0]["name"], "token");
            assert_eq!(schema[0]["in"], "query");
            assert_eq!(schema[0]["required"], true);
            assert!(
                mark["description"]
                    .as_str()
                    .unwrap()
                    .contains("SAME connection")
            );
            assert!(endpoint.path.ends_with("/wiki/v2/spaces/get_node"));
        }
    }

    #[test]
    fn lark_approval_forwarding_uses_user_routes_and_mutation_marks() {
        for slug in ["api-lark", "api-feishu"] {
            let spec = spec_for_slug(slug).unwrap();
            let endpoints = openapi_parser::parse_openapi_spec_value(&spec).unwrap();
            let list = endpoints
                .iter()
                .find(|endpoint| endpoint.name == "approval_tasks_query")
                .unwrap();
            assert_eq!(list.method, "GET");
            assert_eq!(list.path, "/approval/v4/tasks");
            assert_eq!(
                list.risk,
                Some(crate::models::service_endpoint::EndpointRisk::Read)
            );
            let forward = endpoints
                .iter()
                .find(|endpoint| endpoint.name == "approval_task_forward")
                .unwrap();
            assert_eq!(forward.method, "POST");
            assert_eq!(forward.path, "/approval/v4/tasks/forward");
            assert!(forward.request_body_required);
            assert_eq!(
                forward.request_content_type.as_deref(),
                Some("application/json")
            );
            let schema = forward.request_body_schema.as_ref().unwrap();
            assert_eq!(
                schema["required"],
                serde_json::json!(["instance_code", "task_id", "transfer_user_id"])
            );
            assert_eq!(schema["additionalProperties"], false);
            let parameters = forward.parameters.as_ref().unwrap().as_array().unwrap();
            assert_eq!(parameters[0]["name"], "user_id_type");
            assert_eq!(parameters[0]["required"], true);
            assert_eq!(
                parameters[0]["schema"]["enum"],
                serde_json::json!(["open_id", "union_id", "user_id", "user_key"])
            );
            assert!(forward.destructive);
            assert_eq!(forward.changes_existing, Some(true));
            assert_eq!(
                operation_marks(slug, "POST", &forward.path, "renamed").changes_existing,
                Some(true)
            );
            assert!(operation_marks(slug, "POST", &forward.path, "renamed").destructive);
            assert!(spec["paths"].get("/approval/v4/tasks/transfer").is_none());
        }
    }

    #[test]
    fn cma_uses_remote_discovery_without_a_hosted_overlay() {
        assert!(spec_for_slug("cma").is_none());
        assert!(spec_path_for_slug("cma").is_none());
        for (method, path, name) in [
            ("POST", "/api/v1/agents", "create_agent"),
            ("POST", "/api/v1/agents", "post_api_v1_agents"),
            (
                "POST",
                "/api/v2/agents/{agent_id}/responses/{response_id}/controls",
                "control_task",
            ),
            (
                "POST",
                "/api/v2/agents/{agent_id}/responses/{response_id}/controls",
                "post_api_v2_agents_agent_id_responses_response_id_controls",
            ),
        ] {
            assert_eq!(
                operation_marks("cma", method, path, name),
                OperationMarks::default()
            );
        }
    }

    #[test]
    fn github_projects_reads_are_typed_for_oauth_and_pat_catalogs() {
        for slug in ["api-github", "api-github-pat"] {
            let spec = spec_for_slug(slug).unwrap();
            for prefix in ["/orgs/{org}", "/users/{username}"] {
                for suffix in [
                    "",
                    "/{project_number}",
                    "/{project_number}/fields",
                    "/{project_number}/items",
                ] {
                    let path = format!("{prefix}/projectsV2{suffix}");
                    let methods = spec["paths"][&path].as_object().unwrap();
                    assert_eq!(methods.len(), 1, "Projects overlay is read-only");
                    let op = &methods["get"];
                    assert_eq!(op["x-aevatar-tool"]["readOnly"], true);
                    assert_eq!(op["x-aevatar-tool"]["destructive"], false);
                    assert!(
                        op["parameters"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|p| p["in"] == "path" && p["required"] == true)
                    );
                    if !suffix.is_empty() {
                        assert!(op["parameters"].as_array().unwrap().iter().any(|p| {
                            p["name"] == "project_number" && p["schema"]["type"] == "integer"
                        }));
                    }
                }
            }
        }
    }

    #[test]
    fn every_embedded_spec_parses_as_openapi_with_operations() {
        for key in PARSED_SPECS.keys() {
            let spec = spec_for_key(key).expect("registered spec");
            assert!(
                spec.get("openapi").is_some(),
                "spec '{key}' missing openapi version"
            );
            let endpoints = openapi_parser::parse_hosted_openapi_spec_value(&spec)
                .unwrap_or_else(|error| panic!("spec '{key}' failed to parse: {error:?}"));
            assert!(!endpoints.is_empty(), "spec '{key}' has no operations");
        }
    }

    #[test]
    fn firecrawl_overlay_exposes_render_cache_sitemap_and_provenance() {
        let spec = spec_for_slug("api-firecrawl").unwrap();
        let endpoints = openapi_parser::parse_hosted_openapi_spec_value(&spec).unwrap();
        let scrape = endpoints
            .iter()
            .find(|endpoint| endpoint.name == "scrape")
            .unwrap();
        let map = endpoints
            .iter()
            .find(|endpoint| endpoint.name == "map_site")
            .unwrap();
        let scrape_request = scrape.request_body_schema.as_ref().unwrap();
        let map_request = map.request_body_schema.as_ref().unwrap();
        assert_eq!(scrape_request["additionalProperties"], true);
        for control in ["formats", "waitFor", "timeout", "maxAge", "storeInCache"] {
            assert!(
                scrape_request["properties"].get(control).is_some(),
                "scrape {control}"
            );
        }
        for control in [
            "sitemap",
            "ignoreQueryParameters",
            "ignoreCache",
            "limit",
            "timeout",
        ] {
            assert!(
                map_request["properties"].get(control).is_some(),
                "map {control}"
            );
        }
        assert_eq!(
            map_request["properties"]["sitemap"]["enum"],
            serde_json::json!(["include", "only", "skip"])
        );
        let scrape_response = &spec["paths"]["/v2/scrape"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["properties"]["data"];
        assert_eq!(scrape_response["properties"]["markdown"]["type"], "string");
        for field in ["sourceURL", "url", "statusCode", "provider"] {
            assert!(
                scrape_response["properties"]["metadata"]["properties"]
                    .get(field)
                    .is_some(),
                "scrape metadata {field}"
            );
        }
        assert_eq!(
            scrape_response["properties"]["metadata"]["properties"]["provider"]["properties"]["id"]
                ["type"],
            "string"
        );
        let map_response = &spec["paths"]["/v2/map"]["post"]["responses"]["200"]["content"]["application/json"]
            ["schema"]["properties"]["links"];
        assert_eq!(map_response["type"], "array");
    }

    #[test]
    fn google_workspace_is_the_union_of_all_six_products() {
        let workspace = spec_for_slug("api-google-workspace").unwrap();
        let drive = spec_for_slug("api-google-drive").unwrap();
        let calendar = spec_for_slug("api-google-calendar").unwrap();
        let gmail = spec_for_slug("api-google-gmail").unwrap();
        let paths = workspace["paths"].as_object().unwrap();
        assert_eq!(
            paths.len(),
            drive["paths"].as_object().unwrap().len()
                + calendar["paths"].as_object().unwrap().len()
                + gmail["paths"].as_object().unwrap().len()
        );
        assert_eq!(workspace["servers"][0]["url"], "https://www.googleapis.com");
        assert_eq!(
            openapi_parser::parse_hosted_openapi_spec_value(&drive)
                .unwrap()
                .len(),
            22
        );
        assert_eq!(
            crate::services::openapi_parser::parse_hosted_openapi_spec_value(&workspace)
                .unwrap()
                .len(),
            38
        );
        for key in ["google-docs", "google-sheets", "google-slides"] {
            let product = spec_for_key(key).unwrap();
            for (path, item) in product["paths"].as_object().unwrap() {
                let mut expected = item.clone();
                expected["servers"] = product["servers"].clone();
                assert_eq!(paths[path], expected);
                assert_eq!(drive["paths"][path], expected);
            }
        }
        for spec in [drive, calendar, gmail] {
            for (path, item) in spec["paths"].as_object().unwrap() {
                assert_eq!(&paths[path], item);
            }
        }
    }

    /// Aevatar's workflow admission proof builder
    /// (`NyxIdOperationAdmissionProofBuilder`) accepts only this fixed
    /// schema-keyword whitelist and drops the whole endpoint on any other
    /// keyword, an unresolved `$ref`, or a union `type` array. Every
    /// schema exposed through /mcp/config must stay inside the subset or the
    /// operation becomes invisible to workflow binding (see NyxID#1296).
    /// Hosted IM adapters have a separate server contract: the legacy bridge
    /// keeps raw message strings and omits image materialization entirely.
    const AEVATAR_SCHEMA_KEYWORDS: &[&str] = &[
        "type",
        "enum",
        "properties",
        "required",
        "items",
        "additionalProperties",
        "title",
        "description",
        "default",
        "example",
        "examples",
        "deprecated",
    ];

    fn im_contracts(
        key: &str,
        spec: &serde_json::Value,
    ) -> HashMap<String, crate::services::mcp_service::McpToolEndpoint> {
        use crate::services::{
            catalog_spec_sync, lark_attachment_tool, lark_im_tool, mcp_service,
            service_endpoint_service,
        };
        let slug = match key {
            "lark" => "api-lark",
            "lark-bot" => "api-lark-bot",
            _ => return HashMap::new(),
        };
        let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
        catalog.slug = slug.into();
        catalog.created_by = "system".into();
        catalog_spec_sync::destination_endpoint_inputs(&catalog, spec)
            .unwrap()
            .into_iter()
            .filter_map(|input| {
                let row = service_endpoint_service::endpoint_from_input(
                    &catalog.id,
                    input,
                    crate::models::service_endpoint::PublicationState::Published,
                );
                let mut endpoint = mcp_service::service_endpoints_to_mcp(&[&row])
                    .pop()
                    .unwrap();
                endpoint.attachment_input =
                    lark_attachment_tool::stored_projection(Some(&catalog), &endpoint);
                lark_im_tool::kind(&endpoint).map(|_| (endpoint.name.clone(), endpoint))
            })
            .collect()
    }

    fn assert_admissible_schema(spec_key: &str, context: &str, schema: &serde_json::Value) {
        let Some(object) = schema.as_object() else {
            return;
        };
        for (key, value) in object {
            assert!(
                AEVATAR_SCHEMA_KEYWORDS.contains(&key.as_str()),
                "spec '{spec_key}' {context}: keyword '{key}' is outside the aevatar admission subset"
            );
            match key.as_str() {
                "type" => assert!(
                    value.is_string(),
                    "spec '{spec_key}' {context}: union type arrays are inadmissible"
                ),
                "properties" | "additionalProperties" | "items" => {
                    if let Some(children) = value.as_object() {
                        if key == "properties" {
                            for (name, child) in children {
                                assert_admissible_schema(
                                    spec_key,
                                    &format!("{context}.{name}"),
                                    child,
                                );
                            }
                        } else {
                            assert_admissible_schema(spec_key, context, value);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn every_schema_stays_inside_aevatar_admission_subset() {
        for (key, _) in HOSTED_SPEC_SOURCES {
            let spec = spec_for_key(key).expect("registered spec");
            let contracts = im_contracts(key, &spec);
            assert!(
                spec.pointer("/components/schemas").is_none(),
                "spec '{key}' must inline schemas; aevatar rejects unresolved $refs"
            );
            let paths = spec
                .get("paths")
                .and_then(|paths| paths.as_object())
                .unwrap_or_else(|| panic!("spec '{key}' missing paths"));
            for (path, item) in paths {
                let Some(item) = item.as_object() else {
                    continue;
                };
                for method in ["get", "post", "put", "patch", "delete"] {
                    let Some(operation) = item.get(method) else {
                        continue;
                    };
                    assert!(
                        !serde_json::to_string(operation)
                            .expect("serialize")
                            .contains("$ref"),
                        "spec '{key}' {method} {path} contains a $ref"
                    );
                    let mut legacy = operation["operationId"]
                        .as_str()
                        .and_then(|id| contracts.get(id))
                        .cloned();
                    if let Some(endpoint) = legacy.as_mut() {
                        if crate::services::lark_im_tool::kind(endpoint)
                            == Some(crate::services::lark_im_tool::Kind::Image)
                        {
                            // This server-only adapter is absent from /mcp/config.
                            continue;
                        }
                        crate::services::lark_im_tool::legacy_message_contract(endpoint);
                    }
                    for param in operation
                        .get("parameters")
                        .and_then(|params| params.as_array())
                        .into_iter()
                        .flatten()
                    {
                        if let Some(schema) = param.get("schema") {
                            let name = param.get("name").and_then(|n| n.as_str()).unwrap_or("?");
                            assert_admissible_schema(
                                key,
                                &format!("{method} {path} param {name}"),
                                schema,
                            );
                        }
                    }
                    if let Some(content) = operation
                        .pointer("/requestBody/content")
                        .and_then(|content| content.as_object())
                    {
                        for (content_type, media) in content {
                            if let Some(schema) = media.get("schema") {
                                let schema = if content_type == "application/json" {
                                    legacy
                                        .as_ref()
                                        .and_then(|ep| ep.request_body_schema.as_ref())
                                        .unwrap_or(schema)
                                } else {
                                    schema
                                };
                                assert_admissible_schema(
                                    key,
                                    &format!("{method} {path} body"),
                                    schema,
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn every_operation_has_unique_operation_id_and_its_owners_marker() {
        for (key, _) in HOSTED_SPEC_SOURCES {
            let spec = spec_for_key(key).expect("registered spec");
            let contracts = im_contracts(key, &spec);
            let paths = spec
                .get("paths")
                .and_then(|paths| paths.as_object())
                .unwrap_or_else(|| panic!("spec '{key}' missing paths"));

            let mut operation_ids = HashSet::new();
            for (path, item) in paths {
                let Some(item) = item.as_object() else {
                    continue;
                };
                for method in ["get", "post", "put", "patch", "delete"] {
                    let Some(operation) = item.get(method) else {
                        continue;
                    };
                    let operation_id = operation
                        .get("operationId")
                        .and_then(|id| id.as_str())
                        .unwrap_or_else(|| {
                            panic!("spec '{key}' {method} {path} missing operationId")
                        });
                    assert!(
                        operation_ids.insert(operation_id.to_string()),
                        "spec '{key}' duplicate operationId '{operation_id}'"
                    );
                    if contracts
                        .get(operation_id)
                        .and_then(crate::services::lark_im_tool::kind)
                        == Some(crate::services::lark_im_tool::Kind::Image)
                    {
                        // No Aevatar authority is invented for a NyxID-only
                        // adapter omitted by the legacy workflow bridge.
                        assert!(operation.get("x-aevatar-tool").is_none());
                        assert_eq!(
                            operation["x-nyxid-managed-operation"],
                            serde_json::json!({"kind":"lark_im_image","version":1})
                        );
                        continue;
                    }
                    let marker = operation.get("x-aevatar-tool").unwrap_or_else(|| {
                        panic!("spec '{key}' {method} {path} missing x-aevatar-tool")
                    });
                    assert!(
                        marker.get("readOnly").is_some_and(|v| v.is_boolean()),
                        "spec '{key}' {method} {path} marker missing readOnly"
                    );
                }
            }
        }
    }

    #[test]
    fn every_slug_mapping_targets_a_registered_spec() {
        for (slug, spec_key) in SLUG_TO_SPEC_KEY {
            assert!(
                spec_for_key(spec_key).is_some(),
                "slug '{slug}' maps to unregistered spec key '{spec_key}'"
            );
        }
    }

    #[test]
    fn spec_for_url_path_resolves_hosted_paths_only() {
        assert!(spec_for_url_path("/api/v1/catalog-specs/firecrawl/openapi.json").is_some());
        assert_eq!(
            spec_for_url_path("/api/v1/catalog-specs/api-firecrawl/openapi.json"),
            spec_for_url_path("/api/v1/catalog-specs/firecrawl/openapi.json")
        );
        assert!(spec_for_url_path("/api/v1/catalog-specs/elevenlabs/openapi.json").is_some());
        assert!(spec_for_url_path("/api/v1/catalog-specs/twilio/openapi.json").is_some());
        assert!(spec_for_url_path("/api/v1/catalog-specs/lark-bot/openapi.json").is_some());
        assert!(spec_for_url_path("/api/v1/catalog-specs/unknown/openapi.json").is_none());
        assert!(spec_for_url_path("/api/v1/catalog-specs//openapi.json").is_none());
        assert!(spec_for_url_path("/api/v1/catalog-specs/a/b/openapi.json").is_none());
        assert!(spec_for_url_path("/other/firecrawl/openapi.json").is_none());
    }

    #[test]
    fn spec_path_for_slug_builds_hosted_path() {
        assert_eq!(
            spec_path_for_slug("api-firecrawl").as_deref(),
            Some("/api/v1/catalog-specs/firecrawl/openapi.json")
        );
        assert_eq!(
            spec_path_for_slug("api-github-pat").as_deref(),
            Some("/api/v1/catalog-specs/github/openapi.json")
        );
        assert_eq!(
            spec_path_for_slug("api-elevenlabs").as_deref(),
            Some("/api/v1/catalog-specs/elevenlabs/openapi.json")
        );
        assert_eq!(
            spec_path_for_slug("api-twilio").as_deref(),
            Some("/api/v1/catalog-specs/twilio/openapi.json")
        );
        assert!(spec_path_for_slug("llm-openclaw").is_none());
    }
}

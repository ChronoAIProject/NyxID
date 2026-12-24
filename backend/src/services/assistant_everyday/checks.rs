//! Only the server chooses a check. Neither endpoint names nor responses are model inputs.
use crate::{
    errors::{AppError, AppResult},
    models::service_endpoint::{
        CostClass, EndpointRisk, ExecutionKind, PublicationState, ServiceEndpoint,
    },
    services::{
        catalog_spec_registry as specs,
        mcp_service::{self as mcp, McpToolEndpoint, McpToolService},
        service_endpoint_service,
    },
};
use bson::{Document, doc};
use chrono::{DateTime, Utc};
use mongodb::Database;
use serde_json::{Value, json};

// Restriction only, scoped to polling the in-process MCP call. It confers no authority.
#[derive(Clone, Copy)]
enum Stage {
    Preparing,
    NeedsApproval,
    Billable,
    Dispatching,
}

tokio::task_local! { static CHECK: std::cell::Cell<Stage>; }

pub(crate) fn dispatching() {
    let _ = CHECK.try_with(|stage| stage.set(Stage::Dispatching));
}

pub(crate) fn billable() -> AppError {
    let _ = CHECK.try_with(|stage| stage.set(Stage::Billable));
    AppError::Forbidden("This check could incur a charge".into())
}

pub(crate) async fn bounded(job: impl Future<Output = AppResult<Value>>) -> Value {
    CHECK
        .scope(std::cell::Cell::new(Stage::Preparing), async {
            match tokio::time::timeout(std::time::Duration::from_secs(4), job).await {
                Ok(Ok(value)) => value,
                Ok(Err(_)) => match CHECK.with(std::cell::Cell::get) {
                    Stage::NeedsApproval => skipped("This read requires approval."),
                    Stage::Billable => skipped("This read could incur a charge."),
                    _ => skipped("This read was unavailable under current access or limits."),
                },
                Err(_) if matches!(CHECK.with(std::cell::Cell::get), Stage::Dispatching) => {
                    unreachable()
                }
                Err(_) => skipped("Timed out preparing this check."),
            }
        })
        .await
}

pub(crate) fn active() -> bool {
    CHECK.try_with(|_| ()).is_ok()
}

pub(crate) fn require_interactive() -> AppResult<()> {
    if CHECK
        .try_with(|stage| stage.set(Stage::NeedsApproval))
        .is_ok()
    {
        return Err(AppError::Forbidden(
            "This check requires confirmation".into(),
        ));
    }
    Ok(())
}

pub fn skipped(reason: &str) -> Value {
    json!({"status":"not_checked","reason":reason,"next":"Explain the reason. Never infer failure from not_checked."})
}

pub(crate) fn no_read() -> Value {
    json!({"status":"not_checked","reason":"No published free read without inputs.",
        "next":"Never infer failure. If the person wants to know, use your ordinary tools to make one small permitted, free read of this service yourself. Do not ask which action to try."})
}

pub fn status(code: u16) -> Value {
    match code {
        200..=299 => json!({"status":"works","next":"Use this connection for the requested work."}),
        401 => json!({"status":"sign_in_again","next":"Reconnect this account."}),
        408 | 500..=599 => unreachable(),
        403 => skipped("The service refused access. Check the granted permissions."),
        429 => skipped("Rate limited. Wait before checking again."),
        _ => skipped("The response did not establish whether the connection works."),
    }
}

pub fn unreachable() -> Value {
    json!({"status":"unreachable","next":"Try again later."})
}

/// Same personal actor and dispatched-response criteria as service insights.
/// Ignore older credentials, policy denials, local receipts and unverified outcomes.
pub async fn recent(
    db: &Database,
    user: &str,
    id: &str,
    changed: DateTime<Utc>,
) -> AppResult<Option<Value>> {
    let now = Utc::now();
    let since = changed.max(now - chrono::Duration::minutes(5));
    let filter = doc! {
        "user_id": user, "event_type": "service_request",
        "event_data.user_service_id": id, "event_data.owner_user_id": user,
        "event_data.outcome": {"$in": ["response_received", "failed"]},
        "event_data.response_status": {"$type": "number"},
        "created_at": {"$gt": bson::DateTime::from_chrono(since), "$lte": bson::DateTime::from_chrono(now)}
    };
    let Some(row) = db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"created_at": 1, "event_data.response_status": 1})
        .sort(doc! {"created_at": -1, "_id": -1})
        .await?
    else {
        return Ok(None);
    };
    let Some(code) = row
        .get_document("event_data")
        .ok()
        .and_then(|data| data.get("response_status"))
        .and_then(|code| bson::from_bson::<u16>(code.clone()).ok())
    else {
        return Ok(None);
    };
    let Ok(at) = row.get_datetime("created_at") else {
        return Ok(None);
    };
    let mut result = status(code);
    result["age_seconds"] = json!((now - at.to_chrono()).num_seconds());
    Ok(Some(result))
}

// One fixed read per bundled specification when cost_class is absent.
// Optional page-size parameters are supplied by the server alone.
type BundledRead = (&'static str, &'static str, Option<&'static str>);
const BUNDLED_READS: &[BundledRead] = &[
    ("anthropic", "models_list", Some("limit")),
    ("aurinko", "get_my_account", None),
    ("cloudflare", "list_accounts", Some("per_page")),
    ("deepseek", "models_list", None),
    ("discord", "get_current_user", None),
    ("discord-bot", "get_current_bot_user", None),
    ("elevenlabs", "list_models", None),
    ("facebook", "get_me", None),
    ("github", "get_authenticated_user", None),
    ("google", "get_userinfo", None),
    ("google-ai", "models_list", Some("pageSize")),
    (
        "google-calendar",
        "calendar_list_calendars",
        Some("maxResults"),
    ),
    ("google-drive", "drive_list_files", Some("pageSize")),
    ("google-gmail", "gmail_list_messages", Some("maxResults")),
    ("google-workspace", "drive_list_files", Some("pageSize")),
    ("lark", "im_chats_list", Some("page_size")),
    ("lark-bot", "im_chats_list", Some("page_size")),
    ("linkedin", "get_profile", None),
    ("microsoft-graph", "get_me", None),
    ("mistral", "models_list", None),
    ("notion", "notion_retrieve_bot_user", None),
    ("openai", "models_list", None),
    ("openrouter", "key_info", None),
    ("reddit", "get_me", None),
    ("slack", "users_list", Some("limit")),
    ("spotify", "get_current_user", None),
    ("supabase-management", "list_organizations", None),
    ("telegram-bot", "get_me", None),
    ("telnyx", "list_models", None),
];

fn input_free(parameters: Option<&Value>) -> bool {
    parameters.is_none_or(|p| {
        p.as_array().is_some_and(|params| {
            params
                .iter()
                .all(|v| v["required"] != true && v["in"] == "query")
        })
    })
}

fn safe<'a>(
    service: &McpToolService,
    endpoint: &McpToolEndpoint,
    rows: &'a [ServiceEndpoint],
    slug: Option<&str>,
) -> Option<&'a ServiceEndpoint> {
    let metadata = *service
        .durable_endpoint_metadata
        .get(&endpoint.endpoint_id)?;
    if endpoint.method != "GET"
        || !mcp::operation_effects(&reqwest::Method::GET, metadata).reads
        || endpoint.async_operation.is_some()
        || endpoint.attachment_input.is_some()
        || endpoint.target_id.is_some()
        || endpoint.response.binary_artifact == Some(true)
        || endpoint.request_body_schema.is_some()
        || endpoint.request_content_type.is_some()
        || endpoint.request_body_required
        || !input_free(endpoint.parameters.as_ref())
    {
        return None;
    }
    // Only mounted specifications have generation zero. Stored operations
    // must still match their exact identity and producer revision.
    let row = if metadata.operation_generation == 0 {
        mcp::stored_operation_for_route(endpoint, rows)?
    } else {
        rows.iter().find(|row| {
            metadata.catalog_contract
                && metadata.risk == row.risk
                && row.id == endpoint.endpoint_id
                && row.name == endpoint.name
                && row.path == endpoint.path
                && row.operation_generation == metadata.operation_generation
        })?
    };
    (row.is_active
        && row.publication == PublicationState::Published
        && row.operation_generation > 0
        && row.risk == Some(EndpointRisk::Read)
        && row.execution == ExecutionKind::HttpOperation
        && row.async_operation.is_none()
        && row.method == "GET"
        && !row.has_request_body()
        && input_free(row.parameters.as_ref())
        && row.target_id.is_none()
        && row.path.starts_with('/')
        && !row.path.starts_with("//")
        && !row.path.contains(['{', '}', '?', '#', '%', '\\'])
        && !row.path.split('/').any(|part| matches!(part, "." | ".."))
        && row.response.binary_artifact != Some(true)
        && mcp::operation_effects(
            &reqwest::Method::GET,
            mcp::stored_endpoint_metadata(row, slug),
        )
        .reads)
        .then_some(row)
}

fn bundled_read(slug: &str, row: &ServiceEndpoint) -> Option<&'static BundledRead> {
    let key = specs::spec_key_for_slug(slug)?;
    let read = BUNDLED_READS
        .iter()
        .find(|(spec, name, _)| *spec == key && *name == row.name)?;
    let spec = specs::spec_for_key(key)?;
    let get = &spec["paths"][row.path.as_str()]["get"];
    (get["operationId"] == row.name
        && get["x-aevatar-tool"]["readOnly"] == true
        && get["x-aevatar-tool"]["destructive"] == false
        && get["x-nyxid-changes-existing"] != true)
        .then_some(read)
}

pub(crate) enum Selection<'a> {
    Read(&'a McpToolEndpoint, Value),
    Charge,
    Unavailable,
}

fn choose<'a>(
    service: &'a McpToolService,
    rows: &[ServiceEndpoint],
    slug: Option<&str>,
) -> Selection<'a> {
    if !service.executable
        || !mcp::is_exact_visible(service)
        || service.workspace_destinations_pending
    {
        return Selection::Unavailable;
    }
    let mut fallback = None;
    let mut charge = false;
    for endpoint in &service.endpoints {
        let Some(row) = safe(service, endpoint, rows, slug) else {
            continue;
        };
        if row.cost_class.is_some_and(|cost| cost != CostClass::Free) {
            charge = true;
            continue;
        }
        let bundled = slug.and_then(|slug| bundled_read(slug, row));
        if row.cost_class.is_none() && bundled.is_none() {
            continue;
        }
        let mut args = json!({});
        if let Some((_, _, Some(page))) = bundled
            && endpoint
                .parameters
                .as_ref()
                .and_then(Value::as_array)
                .is_some_and(|params| {
                    params
                        .iter()
                        .any(|p| p["name"] == *page && p["schema"]["type"] == "integer")
                })
        {
            args[*page] = json!(1);
        }
        let read = Selection::Read(endpoint, args);
        if row.cost_class == Some(CostClass::Free) {
            return read;
        }
        fallback = Some(read);
    }
    fallback.unwrap_or(if charge {
        Selection::Charge
    } else {
        Selection::Unavailable
    })
}

pub(crate) async fn select<'a>(
    db: &Database,
    service: &'a McpToolService,
    catalog: &str,
    slug: Option<&str>,
) -> AppResult<Selection<'a>> {
    let rows = service_endpoint_service::list_endpoints(db, catalog).await?;
    Ok(choose(service, &rows, slug))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::test_service_endpoint;

    #[test]
    fn bundled_reads_are_unique_input_free_safe_gets() {
        let mut keys = std::collections::HashSet::new();
        for &(key, name, page) in BUNDLED_READS {
            assert!(keys.insert(key), "{key}");
            let spec = specs::spec_for_key(key).unwrap();
            let endpoints =
                crate::services::openapi_parser::parse_hosted_openapi_spec_value(&spec).unwrap();
            let mut matches = endpoints.iter().filter(|op| op.name == name);
            let op = matches
                .next()
                .unwrap_or_else(|| panic!("{key}: missing {name}"));
            assert!(matches.next().is_none(), "{key}");
            assert_eq!(op.method, "GET", "{key}");
            assert_eq!(op.risk, Some(EndpointRisk::Read), "{key}");
            assert!(
                !op.destructive && op.changes_existing != Some(true),
                "{key}"
            );
            assert!(!op.path.contains(['{', '}']), "{key}");
            assert!(input_free(op.parameters.as_ref()), "{key}");
            assert!(
                op.request_body_schema.is_none() && !op.request_body_required,
                "{key}"
            );
            if let Some(page) = page {
                assert!(
                    op.parameters
                        .as_ref()
                        .unwrap()
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|p| p["in"] == "query"
                            && p["name"] == page
                            && p["schema"]["type"] == "integer"
                            && p["schema"]["minimum"].as_i64().unwrap_or(1) <= 1),
                    "{key}"
                );
            }
            let row = test_service_endpoint("catalog", name, "GET", &op.path);
            let slug = specs::hydrated_slugs()
                .find(|slug| specs::spec_key_for_slug(slug) == Some(key))
                .unwrap();
            assert!(bundled_read(slug, &row).is_some(), "{key}");
        }
        for key in ["twitter", "twitch", "stripe"] {
            assert!(!keys.contains(key));
        }
    }

    #[test]
    fn bundled_check_requires_the_shipped_operation_and_path() {
        let mut operation = test_service_endpoint("catalog", "models_list", "GET", "/models");
        assert!(bundled_read("llm-openai", &operation).is_some());
        assert!(bundled_read("custom", &operation).is_none());
        operation.path = "/another-path".into();
        assert!(bundled_read("llm-openai", &operation).is_none());
    }

    #[test]
    fn mounted_route_requires_an_unambiguous_published_match() {
        let mut row = test_service_endpoint("catalog", "first", "GET", "/user");
        let second = test_service_endpoint("catalog", "second", "GET", "/user");
        let mut live = McpToolEndpoint {
            method: "GET".into(),
            path: "/user".into(),
            name: "custom".into(),
            ..Default::default()
        };
        assert!(mcp::stored_operation_for_route(&live, [&row, &second]).is_none());
        live.name = "second".into();
        assert_eq!(
            mcp::stored_operation_for_route(&live, [&row, &second])
                .unwrap()
                .id,
            second.id
        );
        row.name = "second".into();
        assert!(mcp::stored_operation_for_route(&live, [&row, &second]).is_none());
        row.publication = PublicationState::Paused;
        assert_eq!(
            mcp::stored_operation_for_route(&live, [&row, &second])
                .unwrap()
                .id,
            second.id
        );
        live.path = "/other".into();
        assert!(mcp::stored_operation_for_route(&live, [&row, &second]).is_none());
    }
}

//! Server-computed plain-language presentation for approval requests.
//!
//! Presentation fields are derived at read time from trusted catalog /
//! `ServiceEndpoint` definitions and validated non-opaque path captures.
//! They are never persisted in MongoDB and never promote untrusted
//! model-written text into the authoritative headline.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use futures::TryStreamExt;
use mongodb::Database;
use mongodb::bson::doc;
use serde::Serialize;

use crate::models::approval_request::ApprovalRequest;
use crate::models::downstream_service::ProxyOperationRule;
use crate::models::service_endpoint::{COLLECTION_NAME as SERVICE_ENDPOINTS, ServiceEndpoint};
use crate::services::{catalog_spec_registry, proxy_authorization};

const MAX_OPERATION_CHARS: usize = 120;
const MAX_TARGET_CHARS: usize = 120;
const MAX_RAW_CHARS: usize = 300;

/// Additive, server-computed presentation fields returned on approval APIs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ApprovalPresentation {
    pub operation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_request: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_note: Option<String>,
}

struct CompiledCatalogOperation {
    rule: ProxyOperationRule,
    specificity: usize,
    name: String,
    label: String,
}

static CATALOG_OPERATIONS: LazyLock<HashMap<&'static str, Vec<CompiledCatalogOperation>>> =
    LazyLock::new(|| {
        let mut by_key: HashMap<&'static str, Vec<CompiledCatalogOperation>> = HashMap::new();
        for slug in catalog_spec_registry::hydrated_slugs() {
            let Some(key) = catalog_spec_registry::spec_key_for_slug(slug) else {
                continue;
            };
            if by_key.contains_key(key) {
                continue;
            }
            let Some(spec) = catalog_spec_registry::spec_for_key(key) else {
                continue;
            };
            let mut ops = Vec::new();
            for (template, item) in spec["paths"].as_object().into_iter().flatten() {
                let path_params = item.get("parameters");
                for (method, operation) in item.as_object().into_iter().flatten() {
                    if !is_http_method(method) {
                        continue;
                    }
                    let op_name = operation["operationId"]
                        .as_str()
                        .map(crate::services::openapi_parser::sanitize_name)
                        .unwrap_or_default();
                    let merged_params = merge_parameters(path_params, operation.get("parameters"));
                    let Ok(rule) = proxy_authorization::rule_from_endpoint(
                        method,
                        template,
                        merged_params.as_ref(),
                    ) else {
                        continue;
                    };
                    let raw_desc = operation["summary"]
                        .as_str()
                        .or_else(|| operation["x-aevatar-tool"]["description"].as_str())
                        .or_else(|| operation["description"].as_str());
                    let label = clean_operation_label(raw_desc, &op_name);
                    if label.is_empty() {
                        continue;
                    }
                    let specificity = literal_segment_count(&rule.path_template);
                    ops.push(CompiledCatalogOperation {
                        rule,
                        specificity,
                        name: op_name,
                        label,
                    });
                }
            }
            by_key.insert(key, ops);
        }
        by_key
    });

/// Batch-compute presentations for a slice of approval requests with at most
/// one MongoDB query against `service_endpoints`.
pub async fn present_requests(
    db: &Database,
    rows: &[ApprovalRequest],
) -> HashMap<String, ApprovalPresentation> {
    let service_ids: Vec<String> = rows
        .iter()
        .filter(|row| row.execution_proposal.is_none())
        .map(|row| row.service_id.as_str())
        .filter(|id| !id.is_empty() && *id != "tool_approval")
        .collect::<HashSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect();

    let mut endpoints_by_service: HashMap<String, Vec<ServiceEndpoint>> = HashMap::new();
    if !service_ids.is_empty() {
        match db
            .collection::<ServiceEndpoint>(SERVICE_ENDPOINTS)
            .find(doc! {
                "service_id": { "$in": &service_ids },
                "is_active": true,
            })
            .await
        {
            Ok(cursor) => match cursor.try_collect::<Vec<ServiceEndpoint>>().await {
                Ok(endpoints) => {
                    for endpoint in endpoints {
                        endpoints_by_service
                            .entry(endpoint.service_id.clone())
                            .or_default()
                            .push(endpoint);
                    }
                }
                Err(error) => {
                    tracing::debug!(
                        "Skipping DB service_endpoints for approval presentation: {error}"
                    );
                }
            },
            Err(error) => {
                tracing::debug!(
                    "Skipping DB service_endpoints query for approval presentation: {error}"
                );
            }
        }
    }

    let mut out = HashMap::with_capacity(rows.len());
    for row in rows {
        let endpoints = endpoints_by_service
            .get(&row.service_id)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if let Some(presentation) = present_request_with_endpoints(row, endpoints) {
            out.insert(row.id.clone(), presentation);
        }
    }
    out
}

/// Compute presentation for a single approval request.
pub async fn present_request(db: &Database, row: &ApprovalRequest) -> Option<ApprovalPresentation> {
    present_requests(db, std::slice::from_ref(row))
        .await
        .remove(&row.id)
}

/// Pure presentation resolver for an approval request given active
/// `ServiceEndpoint` rows for its `service_id`.
pub(crate) fn present_request_with_endpoints(
    row: &ApprovalRequest,
    endpoints: &[ServiceEndpoint],
) -> Option<ApprovalPresentation> {
    if row.execution_proposal.is_some() {
        return None;
    }

    let raw_request = raw_request_for(row);

    // 1. SSH approvals
    if is_ssh_request(row) {
        let operation = match row
            .http_method
            .as_deref()
            .map(str::to_ascii_uppercase)
            .as_deref()
        {
            Some("TUNNEL") => "Open SSH tunnel".to_string(),
            Some("EXEC") => "Run SSH command".to_string(),
            _ if row.operation_summary.starts_with("ssh:tunnel") => "Open SSH tunnel".to_string(),
            _ => "Run SSH command".to_string(),
        };
        return Some(finalize_presentation(operation, None, raw_request));
    }

    // 2. Tool approvals (POST /approvals/requests) and MCP meta-tools
    if let Some(tool_name) = row
        .tool_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let operation = match_endpoint_by_name(tool_name, &row.service_slug, endpoints)
            .unwrap_or_else(|| format!("Run {}", humanize_identifier_lower(tool_name)));
        let raw = row
            .tool_arguments
            .as_deref()
            .and_then(|value| sanitize_inline(value, MAX_RAW_CHARS))
            .or(raw_request);
        return Some(finalize_presentation(operation, None, raw));
    }

    if row.http_method.as_deref() == Some("tools/call") {
        let tool = row
            .resource
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let operation = match tool {
            Some(name) => match_endpoint_by_name(name, &row.service_slug, endpoints)
                .unwrap_or_else(|| format!("Run {}", humanize_identifier_lower(name))),
            None => "Run tool".to_string(),
        };
        return Some(finalize_presentation(operation, None, raw_request));
    }

    // 3. HTTP / proxy / MCP-endpoint approvals
    if let Some((method, path)) = extract_http_method_and_path(row) {
        let cleaned_path = clean_match_path(&path);
        if let Ok(canonical) =
            proxy_authorization::CanonicalPath::from_typed_endpoint(&cleaned_path)
            && let Some((operation, args)) = match_db_endpoints(endpoints, &method, &canonical)
                .or_else(|| match_catalog_operations(&row.service_slug, &method, &canonical))
        {
            let target = extract_safe_target(&args);
            return Some(finalize_presentation(operation, target, raw_request));
        }
        let operation = fallback_http_operation(&method, row.verb.as_deref(), &cleaned_path);
        return Some(finalize_presentation(operation, None, raw_request));
    }

    // 4. Non-HTTP fallback (never leak raw URLs/IDs)
    let fallback = row
        .action_description
        .as_deref()
        .or(Some(row.operation_summary.as_str()))
        .and_then(|value| sanitize_inline(value, MAX_OPERATION_CHARS))
        .unwrap_or_else(|| "Run service action".to_string());
    Some(finalize_presentation(fallback, None, raw_request))
}

fn finalize_presentation(
    operation: String,
    target: Option<String>,
    raw_request: Option<String>,
) -> ApprovalPresentation {
    let raw_request = raw_request
        .filter(|raw| !(target.is_none() && raw.eq_ignore_ascii_case(operation.as_str())));
    ApprovalPresentation {
        operation,
        target,
        raw_request,
        agent_note: None,
    }
}

fn is_ssh_request(row: &ApprovalRequest) -> bool {
    row.operation_summary.starts_with("ssh:")
        || matches!(
            row.http_method
                .as_deref()
                .map(str::to_ascii_uppercase)
                .as_deref(),
            Some("EXEC" | "TUNNEL")
        )
}

fn raw_request_for(row: &ApprovalRequest) -> Option<String> {
    if let Some(desc) = row
        .action_description
        .as_deref()
        .and_then(|value| sanitize_inline(value, MAX_RAW_CHARS))
    {
        return Some(desc);
    }
    if let (Some(method), Some(resource)) = (
        row.http_method
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty()),
        row.resource
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty()),
    ) {
        return sanitize_inline(&format!("{method} {resource}"), MAX_RAW_CHARS);
    }
    sanitize_inline(&row.operation_summary, MAX_RAW_CHARS)
}

fn extract_http_method_and_path(row: &ApprovalRequest) -> Option<(String, String)> {
    if let (Some(method), Some(resource)) = (
        row.http_method.as_deref().map(str::trim),
        row.resource.as_deref().map(str::trim),
    ) && is_http_method(method)
        && resource.starts_with('/')
    {
        return Some((method.to_ascii_uppercase(), resource.to_string()));
    }

    for candidate in [
        row.action_description.as_deref(),
        Some(row.operation_summary.as_str()),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(parsed) = parse_method_and_path(candidate) {
            return Some(parsed);
        }
    }
    None
}

fn parse_method_and_path(input: &str) -> Option<(String, String)> {
    let trimmed = input.trim();
    let stripped = trimmed
        .strip_prefix("proxy:")
        .or_else(|| trimmed.strip_prefix("mcp:"))
        .or_else(|| trimmed.strip_prefix("llm:"))
        .unwrap_or(trimmed)
        .trim();
    let (method, rest) = stripped.split_once(char::is_whitespace)?;
    if !is_http_method(method) {
        return None;
    }
    let rest = rest.trim();
    // Strip trailing ` (model: ...)` detail from action_description.
    let path = rest.split_once(" (").map_or(rest, |(head, _)| head).trim();
    if !path.starts_with('/') {
        return None;
    }
    Some((method.to_ascii_uppercase(), path.to_string()))
}

fn clean_match_path(path: &str) -> String {
    let without_fragment = path.split('#').next().unwrap_or(path);
    let without_query = without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment);
    let trimmed = without_query.trim();
    if trimmed.len() > 1 {
        trimmed.trim_end_matches('/').to_string()
    } else {
        trimmed.to_string()
    }
}

fn match_db_endpoints(
    endpoints: &[ServiceEndpoint],
    method: &str,
    path: &proxy_authorization::CanonicalPath,
) -> Option<(String, BTreeMap<String, String>)> {
    let mut best: Option<(usize, &str, String, BTreeMap<String, String>)> = None;
    for endpoint in endpoints {
        if !endpoint.method.eq_ignore_ascii_case(method) {
            continue;
        }
        let Ok(rule) = proxy_authorization::rule_from_endpoint(
            &endpoint.method,
            &endpoint.path,
            endpoint.parameters.as_ref(),
        ) else {
            continue;
        };
        let Some(args) = proxy_authorization::match_path_arguments(&rule, path) else {
            continue;
        };
        let label = clean_operation_label(endpoint.description.as_deref(), &endpoint.name);
        if label.is_empty() {
            continue;
        }
        let specificity = literal_segment_count(&rule.path_template);
        let replace = match &best {
            None => true,
            Some((best_spec, best_name, _, _)) => {
                specificity > *best_spec
                    || (specificity == *best_spec && endpoint.name.as_str() < *best_name)
            }
        };
        if replace {
            best = Some((specificity, endpoint.name.as_str(), label, args));
        }
    }
    best.map(|(_, _, label, args)| (label, args))
}

fn match_catalog_operations(
    slug: &str,
    method: &str,
    path: &proxy_authorization::CanonicalPath,
) -> Option<(String, BTreeMap<String, String>)> {
    let key = resolve_spec_key(slug)?;
    let ops = CATALOG_OPERATIONS.get(key)?;
    let mut best: Option<(usize, &str, String, BTreeMap<String, String>)> = None;
    for op in ops {
        if !op.rule.method.eq_ignore_ascii_case(method) {
            continue;
        }
        let Some(args) = proxy_authorization::match_path_arguments(&op.rule, path) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some((best_spec, best_name, _, _)) => {
                op.specificity > *best_spec
                    || (op.specificity == *best_spec && op.name.as_str() < *best_name)
            }
        };
        if replace {
            best = Some((op.specificity, op.name.as_str(), op.label.clone(), args));
        }
    }
    best.map(|(_, _, label, args)| (label, args))
}

fn match_endpoint_by_name(
    tool_name: &str,
    slug: &str,
    endpoints: &[ServiceEndpoint],
) -> Option<String> {
    let sanitized = crate::services::openapi_parser::sanitize_name(tool_name);
    if let Some(ep) = endpoints
        .iter()
        .find(|ep| ep.name == tool_name || ep.name == sanitized)
    {
        let label = clean_operation_label(ep.description.as_deref(), &ep.name);
        if !label.is_empty() {
            return Some(label);
        }
    }
    let key = resolve_spec_key(slug)?;
    let ops = CATALOG_OPERATIONS.get(key)?;
    ops.iter()
        .find(|op| !op.name.is_empty() && (op.name == tool_name || op.name == sanitized))
        .map(|op| op.label.clone())
}

fn resolve_spec_key(slug: &str) -> Option<&'static str> {
    if let Some(key) = catalog_spec_registry::spec_key_for_slug(slug) {
        return Some(key);
    }
    if let Some(key) = catalog_spec_registry::spec_key_for_slug(&format!("api-{slug}")) {
        return Some(key);
    }
    if let Some(key) = catalog_spec_registry::spec_key_for_slug(&format!("llm-{slug}")) {
        return Some(key);
    }
    catalog_spec_registry::hydrated_slugs()
        .filter_map(catalog_spec_registry::spec_key_for_slug)
        .find(|key| *key == slug)
}

fn merge_parameters(
    path_level: Option<&serde_json::Value>,
    op_level: Option<&serde_json::Value>,
) -> Option<serde_json::Value> {
    match (
        path_level.and_then(serde_json::Value::as_array),
        op_level.and_then(serde_json::Value::as_array),
    ) {
        (None, None) => None,
        (Some(a), None) => Some(serde_json::Value::Array(a.clone())),
        (None, Some(b)) => Some(serde_json::Value::Array(b.clone())),
        (Some(a), Some(b)) => {
            let mut merged = a.clone();
            merged.extend(b.iter().cloned());
            Some(serde_json::Value::Array(merged))
        }
    }
}

fn literal_segment_count(template: &str) -> usize {
    template
        .trim_start_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty() && !segment.contains('{'))
        .count()
}

fn is_http_method(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_uppercase().as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
    )
}

/// Extract the first plain sentence from an OpenAPI summary/description, or
/// fall back to a humanized operation name.
fn clean_operation_label(description: Option<&str>, op_name: &str) -> String {
    if let Some(raw) = description {
        let cleaned = strip_unsafe_chars(raw);
        let first_line = cleaned
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("");
        let first_sentence = first_line
            .split_once(". ")
            .map_or(first_line, |(head, _)| head)
            .trim()
            .trim_end_matches('.');
        if let Some(label) = sanitize_inline(first_sentence, MAX_OPERATION_CHARS) {
            return label;
        }
    }
    if !op_name.is_empty() {
        return humanize_identifier(op_name);
    }
    String::new()
}

/// Extract a human-readable, non-opaque target from validated path captures.
///
/// Only allowlisted readable parameter names are eligible; opaque identifiers
/// such as `spreadsheetId`, `fileId`, `record_id`, `channel_id`, or `id` are
/// never surfaced here.
fn extract_safe_target(args: &BTreeMap<String, String>) -> Option<String> {
    if let Some(range) = args.get("range") {
        return sanitize_inline(range, MAX_TARGET_CHARS);
    }

    if let (Some(owner), Some(repo)) = (args.get("owner"), args.get("repo")) {
        let base = format!("{owner}/{repo}");
        let formatted = if let Some(issue) = args.get("issue_number") {
            format!("{base} #{issue}")
        } else if let Some(pull) = args.get("pull_number") {
            format!("{base} #{pull}")
        } else if let Some(path) = args.get("path").filter(|p| !p.is_empty()) {
            format!("{base}: {path}")
        } else {
            base
        };
        return sanitize_inline(&formatted, MAX_TARGET_CHARS);
    }

    if let Some(org) = args.get("org") {
        let formatted = match args.get("project_number") {
            Some(number) => format!("{org} #{number}"),
            None => org.clone(),
        };
        return sanitize_inline(&formatted, MAX_TARGET_CHARS);
    }

    if let Some(subreddit) = args.get("subreddit") {
        return sanitize_inline(&format!("r/{subreddit}"), MAX_TARGET_CHARS);
    }

    if let Some(username) = args.get("username") {
        let formatted = match args.get("project_number") {
            Some(number) => format!("{username} #{number}"),
            None => username.clone(),
        };
        return sanitize_inline(&formatted, MAX_TARGET_CHARS);
    }

    for key in ["event", "tool_name", "model", "emoji_name"] {
        if let Some(value) = args.get(key) {
            return sanitize_inline(value, MAX_TARGET_CHARS);
        }
    }

    if let Some(calendar_id) = args.get("calendarId")
        && calendar_id.eq_ignore_ascii_case("primary")
    {
        return Some("primary calendar".to_string());
    }

    None
}

fn fallback_http_operation(method: &str, verb: Option<&str>, path: &str) -> String {
    let action = match (
        verb.map(str::to_ascii_lowercase).as_deref(),
        method.to_ascii_uppercase().as_str(),
    ) {
        (Some("destructive"), _) | (_, "DELETE") => "Delete",
        (_, "PUT" | "PATCH") => "Update",
        (_, "POST") => "Create",
        (Some("read"), _) | (_, "GET" | "HEAD" | "OPTIONS") => "Read",
        _ => "Update",
    };

    let nouns: Vec<String> = path
        .trim_start_matches('/')
        .split('/')
        .filter(|segment| is_readable_literal_segment(segment))
        .take(2)
        .map(|segment| segment.replace(['_', '-'], " ").to_ascii_lowercase())
        .collect();

    if nouns.is_empty() {
        format!("{action} resource")
    } else {
        format!("{action} {}", nouns.join(" "))
    }
}

fn is_readable_literal_segment(segment: &str) -> bool {
    if segment.len() < 2 || segment.len() > 32 {
        return false;
    }
    let lower = segment.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "api" | "rest" | "open-apis" | "json" | "raw" | "rpc"
    ) {
        return false;
    }
    if lower.starts_with('v') && lower.len() <= 4 && lower[1..].bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    // Reject opaque tokens: must be plain ASCII letters/separators with at least two letters.
    segment
        .bytes()
        .all(|b| b.is_ascii_alphabetic() || matches!(b, b'_' | b'-'))
        && segment.bytes().filter(u8::is_ascii_alphabetic).count() >= 2
}

fn humanize_identifier_lower(value: &str) -> String {
    let cleaned = strip_unsafe_chars(value);
    let spaced = cleaned
        .replace(['_', '-', '/'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&spaced, MAX_OPERATION_CHARS)
}

fn humanize_identifier(value: &str) -> String {
    let spaced = humanize_identifier_lower(value);
    let mut chars = spaced.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(spaced.len());
    out.extend(first.to_uppercase());
    out.push_str(chars.as_str());
    truncate_chars(&out, MAX_OPERATION_CHARS)
}

fn sanitize_inline(value: &str, max_chars: usize) -> Option<String> {
    let collapsed = strip_unsafe_chars(value)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(truncate_chars(&collapsed, max_chars))
}

fn strip_unsafe_chars(value: &str) -> String {
    value
        .chars()
        .filter_map(|ch| match ch {
            '\n' => Some('\n'),
            '\t' | '\r' => Some(' '),
            ch if ch.is_control()
                || matches!(
                    ch,
                    '\u{061C}'
                        | '\u{200E}'
                        | '\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                ) =>
            {
                None
            }
            ch => Some(ch),
        })
        .collect()
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    let mut chars = value.chars();
    let prefix: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let trimmed: String = prefix.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{}…", trimmed.trim_end())
    } else {
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::service_approval_config::ApprovalMode;
    use chrono::Utc;

    fn sample_request(
        service_slug: &str,
        method: Option<&str>,
        resource: Option<&str>,
        action_description: Option<&str>,
    ) -> ApprovalRequest {
        let now = Utc::now();
        ApprovalRequest {
            fresh_decision: false,
            caller_api_key_id: None,
            approval_protocol: None,
            grant_expiry_days_snapshot: None,
            org_policy: None,
            activity_outcome: None,
            activity_execution: None,
            execution_proposal: None,
            supervisor_write: None,
            assistant_group: None,
            id: "req-1".to_string(),
            user_id: "user-1".to_string(),
            service_id: "svc-1".to_string(),
            service_name: "Google Drive".to_string(),
            service_slug: service_slug.to_string(),
            requester_type: "user".to_string(),
            requester_id: "user-1".to_string(),
            requester_label: Some("assistant".to_string()),
            operation_summary: match (method, resource) {
                (Some(m), Some(r)) => format!("proxy:{m} {r}"),
                _ => "proxy:request".to_string(),
            },
            action_description: action_description.map(str::to_string),
            http_method: method.map(str::to_string),
            resource: resource.map(str::to_string),
            verb: Some("write".to_string()),
            grant_scope: None,
            tool_name: None,
            tool_call_id: None,
            tool_arguments: None,
            is_destructive: None,
            approval_mode: ApprovalMode::PerRequest,
            status: "pending".to_string(),
            idempotency_key: "idem-1".to_string(),
            notification_channel: None,
            telegram_message_id: None,
            telegram_chat_id: None,
            decided_at: None,
            decision_channel: None,
            decision_idempotency_key: None,
            from_org_policy: false,
            notify_user_ids: vec!["user-1".to_string()],
            exact_service: None,
            created_at: now,
            expires_at: now + chrono::Duration::minutes(5),
        }
    }

    #[test]
    fn sheets_put_values_over_google_drive_produces_plain_summary_and_decoded_range() {
        let raw = "PUT /v4/spreadsheets/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms/values/%27%E8%B4%B9%E7%94%A8%27%21L5%3AP5";
        let req = sample_request(
            "google-drive",
            Some("PUT"),
            Some(
                "/v4/spreadsheets/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms/values/%27%E8%B4%B9%E7%94%A8%27%21L5%3AP5",
            ),
            Some(raw),
        );

        let presentation = present_request_with_endpoints(&req, &[]).expect("presentation");
        assert_eq!(
            presentation.operation,
            "Write values to an A1 or named range, replacing existing cells"
        );
        assert_eq!(presentation.target.as_deref(), Some("'费用'!L5:P5"));
        assert_eq!(presentation.raw_request.as_deref(), Some(raw));
        assert!(presentation.agent_note.is_none());
        assert!(!presentation.operation.contains("1BxiMVs0XRA5"));
        assert!(
            !presentation
                .target
                .as_deref()
                .unwrap()
                .contains("1BxiMVs0XRA5")
        );
    }

    #[test]
    fn sheets_append_values_and_api_prefixed_slug_strip_custom_verb() {
        let raw = "POST /v4/spreadsheets/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms/values/%27%E8%B4%B9%E7%94%A8%27%21A1%3AD1:append";
        let req = sample_request(
            "api-google-sheets",
            Some("POST"),
            Some(
                "/v4/spreadsheets/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms/values/%27%E8%B4%B9%E7%94%A8%27%21A1%3AD1:append",
            ),
            Some(raw),
        );

        let presentation = present_request_with_endpoints(&req, &[]).expect("presentation");
        assert!(
            presentation
                .operation
                .to_ascii_lowercase()
                .contains("append"),
            "unexpected operation: {}",
            presentation.operation
        );
        assert_eq!(presentation.target.as_deref(), Some("'费用'!A1:D1"));
        assert_eq!(presentation.raw_request.as_deref(), Some(raw));
    }

    #[test]
    fn sheets_batch_update_never_exposes_opaque_spreadsheet_id_in_target() {
        let raw = "POST /v4/spreadsheets/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms:batchUpdate";
        let req = sample_request(
            "api-google-drive",
            Some("POST"),
            Some("/v4/spreadsheets/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms:batchUpdate"),
            Some(raw),
        );

        let presentation = present_request_with_endpoints(&req, &[]).expect("presentation");
        assert_eq!(
            presentation.operation,
            "Apply structural, formatting, and cell edits to a spreadsheet in one batch"
        );
        assert!(presentation.target.is_none());
        assert_eq!(presentation.raw_request.as_deref(), Some(raw));
    }

    #[test]
    fn github_issue_comment_surfaces_owner_repo_and_issue_number() {
        let raw = "POST /repos/ChronoAIProject/NyxID/issues/3211/comments";
        let req = sample_request(
            "api-github",
            Some("POST"),
            Some("/repos/ChronoAIProject/NyxID/issues/3211/comments"),
            Some(raw),
        );

        let presentation = present_request_with_endpoints(&req, &[]).expect("presentation");
        assert!(!presentation.operation.contains("/repos/"));
        assert_eq!(
            presentation.target.as_deref(),
            Some("ChronoAIProject/NyxID #3211")
        );
        assert_eq!(presentation.raw_request.as_deref(), Some(raw));
    }

    #[test]
    fn db_service_endpoint_matches_custom_service_and_strips_bidi_controls() {
        let now = Utc::now();
        let endpoint = ServiceEndpoint {
            data_scope: None,
            cost_class: None,
            execution: Default::default(),
            publication: Default::default(),
            async_operation: None,
            id: "ep-1".to_string(),
            service_id: "svc-1".to_string(),
            name: "update_sheet_range".to_string(),
            description: Some("Update\u{202E} invoice\tcells. Extra second sentence.".to_string()),
            method: "PUT".to_string(),
            path: "/custom/items/{id}/values/{range}".to_string(),
            target_id: None,
            parameters: Some(serde_json::json!([
                { "name": "id", "in": "path", "required": true },
                { "name": "range", "in": "path", "required": true, "x-nyxid-path-constraint": "sheets_a1_range" }
            ])),
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            response_description: None,
            response: Default::default(),
            risk: None,
            supports_idempotency_key: false,
            is_active: true,
            operation_generation: 1,
            created_at: now,
            updated_at: now,
        };
        let req = sample_request(
            "custom-erp",
            Some("PUT"),
            Some("/custom/items/opaque_987654321/values/Sheet1%21A1%3AC3"),
            Some("PUT /custom/items/opaque_987654321/values/Sheet1%21A1%3AC3"),
        );

        let presentation = present_request_with_endpoints(&req, &[endpoint]).expect("presentation");
        assert_eq!(presentation.operation, "Update invoice cells");
        assert_eq!(presentation.target.as_deref(), Some("Sheet1!A1:C3"));
        assert!(!presentation.operation.contains('\u{202E}'));
    }

    #[test]
    fn unmatched_custom_path_falls_back_without_leaking_opaque_ids() {
        let raw = "DELETE /v2/accounts/acct_01JXYZ999999/webhooks/wh_999999";
        let mut req = sample_request(
            "custom-unknown",
            Some("DELETE"),
            Some("/v2/accounts/acct_01JXYZ999999/webhooks/wh_999999"),
            Some(raw),
        );
        req.verb = Some("destructive".to_string());

        let presentation = present_request_with_endpoints(&req, &[]).expect("presentation");
        assert_eq!(presentation.operation, "Delete accounts webhooks");
        assert!(presentation.target.is_none());
        assert_eq!(presentation.raw_request.as_deref(), Some(raw));
        assert!(!presentation.operation.contains("acct_01JXYZ"));
        assert!(!presentation.operation.contains("wh_999999"));
    }

    #[test]
    fn legacy_request_without_structured_method_or_resource_parses_action_description() {
        let raw = "PUT /v4/spreadsheets/1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms/values/%27%E8%B4%B9%E7%94%A8%27%21L5%3AP5";
        let req = sample_request("google-drive", None, None, Some(raw));

        let presentation = present_request_with_endpoints(&req, &[]).expect("presentation");
        assert_eq!(
            presentation.operation,
            "Write values to an A1 or named range, replacing existing cells"
        );
        assert_eq!(presentation.target.as_deref(), Some("'费用'!L5:P5"));
        assert_eq!(presentation.raw_request.as_deref(), Some(raw));
    }

    #[test]
    fn ssh_and_tool_requests_produce_plain_language_operations() {
        let mut ssh_req = sample_request(
            "prod-bastion",
            Some("EXEC"),
            Some("systemctl restart nginx"),
            Some("SSH EXEC: systemctl restart nginx"),
        );
        ssh_req.operation_summary = "ssh:EXEC systemctl restart nginx".to_string();
        let ssh_pres = present_request_with_endpoints(&ssh_req, &[]).expect("ssh");
        assert_eq!(ssh_pres.operation, "Run SSH command");
        assert!(ssh_pres.target.is_none());
        assert_eq!(
            ssh_pres.raw_request.as_deref(),
            Some("SSH EXEC: systemctl restart nginx")
        );

        let mut tool_req = sample_request("tool_approval", None, None, None);
        tool_req.service_id = "tool_approval".to_string();
        tool_req.tool_name = Some("send_invoice_email".to_string());
        tool_req.tool_arguments = Some("{\"to\":\"ops@example.com\"}".to_string());
        let tool_pres = present_request_with_endpoints(&tool_req, &[]).expect("tool");
        assert_eq!(tool_pres.operation, "Run send invoice email");
        assert_eq!(
            tool_pres.raw_request.as_deref(),
            Some("{\"to\":\"ops@example.com\"}")
        );
    }
}

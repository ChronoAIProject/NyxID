use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::{
    DownstreamService, ProxyOperationPolicy, ProxyOperationRule, ProxyPathConstraint,
};

/// A normalized downstream path used for both policy matching and forwarding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanonicalPath {
    segments: Vec<String>,
    // A typed endpoint encodes argument colons and leaves its declared verb literal.
    // Raw and decoded paths have no such evidence.
    argument_colons: std::collections::BTreeMap<usize, Option<String>>,
}

impl CanonicalPath {
    /// Construct from an Axum-decoded REST wildcard after the raw OriginalUri
    /// has passed `validate_requested_proxy_path`. Reject every remaining
    /// percent sign, including literal data, to forbid another decoding layer.
    pub fn from_rest_decoded(path: &str) -> AppResult<Self> {
        Self::from_decoded(path)
    }

    /// Construct from a caller-supplied MCP generic path. Percent signs are
    /// rejected because MCP arguments are literal rather than router-decoded.
    pub fn from_mcp_literal(path: &str) -> AppResult<Self> {
        Self::from_decoded(path)
    }

    /// Construct from a typed MCP endpoint after its declared path parameters
    /// have been substituted and encoded by the existing argument builder.
    pub fn from_mcp_built(path: &str) -> AppResult<Self> {
        reject_common_ambiguity(path, false)?;
        let decoded = percent_decode_path(path)?;
        Self::from_decoded(&decoded)
    }

    pub(crate) fn from_typed_endpoint(wire_path: &str) -> AppResult<Self> {
        let mut path = Self::from_mcp_built(wire_path)?;
        for (index, segment) in wire_path.trim_start_matches('/').split('/').enumerate() {
            if segment
                .as_bytes()
                .windows(3)
                .any(|bytes| bytes.eq_ignore_ascii_case(b"%3a"))
            {
                let verb = segment.split_once(':').map(|(_, verb)| verb.to_owned());
                path.argument_colons.insert(index, verb);
            }
        }
        Ok(path)
    }

    fn from_decoded(path: &str) -> AppResult<Self> {
        reject_common_ambiguity(path, true)?;
        let trimmed = path.strip_prefix('/').unwrap_or(path);
        if trimmed.is_empty() {
            return Ok(Self {
                segments: vec![],
                argument_colons: Default::default(),
            });
        }
        let segments = trimmed.split('/').map(str::to_string).collect();
        Ok(Self {
            segments,
            argument_colons: Default::default(),
        })
    }

    pub fn as_policy_path(&self) -> String {
        if self.segments.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", self.segments.join("/"))
        }
    }
}

fn reject_common_ambiguity(path: &str, reject_percent: bool) -> AppResult<()> {
    if path.contains('?')
        || path.contains('#')
        || path.contains('\\')
        || (reject_percent && path.contains('%'))
        || path.bytes().any(|byte| byte < b' ' || byte == 0x7f)
        || path.starts_with("//")
        || path.contains("//")
        || (path.len() > 1 && path.ends_with('/'))
    {
        return Err(AppError::BadRequest("Invalid proxy path".to_string()));
    }

    let trimmed = path.strip_prefix('/').unwrap_or(path);
    if trimmed
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(AppError::BadRequest("Invalid proxy path".to_string()));
    }
    Ok(())
}

fn percent_decode_path(path: &str) -> AppResult<String> {
    let bytes = path.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            decoded.push(bytes[index]);
            index += 1;
            continue;
        }
        if index + 2 >= bytes.len() {
            return Err(AppError::BadRequest("Invalid proxy path".to_string()));
        }
        let high = hex_value(bytes[index + 1])
            .ok_or_else(|| AppError::BadRequest("Invalid proxy path".to_string()))?;
        let low = hex_value(bytes[index + 2])
            .ok_or_else(|| AppError::BadRequest("Invalid proxy path".to_string()))?;
        let byte = (high << 4) | low;
        if matches!(byte, b'/' | b'\\' | b'%' | 0) {
            return Err(AppError::BadRequest("Invalid proxy path".to_string()));
        }
        decoded.push(byte);
        index += 3;
    }
    String::from_utf8(decoded).map_err(|_| AppError::BadRequest("Invalid proxy path".to_string()))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn normalize_policy(policy: ProxyOperationPolicy) -> AppResult<ProxyOperationPolicy> {
    if policy.rules.len() > 256 {
        return Err(AppError::ValidationError(
            "proxy_operation_policy must not exceed 256 rules".to_string(),
        ));
    }
    let mut rules = Vec::with_capacity(policy.rules.len());
    for rule in policy.rules {
        let method = rule.method.trim().to_ascii_uppercase();
        if !matches!(
            method.as_str(),
            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
        ) {
            return Err(AppError::ValidationError(format!(
                "Unsupported proxy operation method: {}",
                rule.method
            )));
        }
        validate_rule(&rule)?;
        if let Some(id) = &rule.target_id {
            super::destination_routing::validate_target_id(id)?;
        }
        if rules.iter().any(|existing: &ProxyOperationRule| {
            existing.method == method
                && existing.path_template == rule.path_template
                && existing.target_id != rule.target_id
        }) {
            return Err(AppError::ValidationError(
                "Identical operations may not select different targets".into(),
            ));
        }
        rules.push(ProxyOperationRule {
            method,
            target_id: rule.target_id,
            path_template: rule.path_template,
            path_parameter_constraints: rule.path_parameter_constraints,
        });
    }
    Ok(ProxyOperationPolicy { rules })
}

pub(crate) fn validate_template(template: &str) -> AppResult<()> {
    if template.len() > 2048 {
        return Err(AppError::ValidationError(
            "proxy operation path template exceeds 2048 bytes".to_string(),
        ));
    }
    if template.contains(' ') || !template.starts_with('/') {
        return Err(AppError::ValidationError(
            "proxy operation paths must be root-anchored".to_string(),
        ));
    }
    reject_common_ambiguity(template, true).map_err(|_| {
        AppError::ValidationError("Invalid proxy operation path template".to_string())
    })?;
    if template == "/" {
        return Ok(());
    }
    for segment in template.trim_start_matches('/').split('/') {
        validate_template_segment(segment)?;
    }
    Ok(())
}

fn invalid_template() -> AppError {
    AppError::ValidationError("Invalid proxy operation path template".to_string())
}

/// Split a path-template segment into its resource part and optional AIP
/// custom-method verb: `{documentId}:batchUpdate` -> `("{documentId}", Some("batchUpdate"))`.
///
/// Separate the proxy resource template from its literal custom-method suffix.
pub(crate) fn split_template_segment(segment: &str) -> (&str, Option<&str>) {
    match segment.split_once(':') {
        Some((resource, verb)) => (resource, Some(verb)),
        None => (segment, None),
    }
}

/// Strip a custom-method verb from an actual (non-template) segment, yielding
/// the resource part. Returns `None` when the suffix differs or the resource
/// part is empty. The parameter constraint validates the capture.
pub(crate) fn strip_custom_method<'a>(actual: &'a str, verb: &str) -> Option<&'a str> {
    let resource = actual.strip_suffix(verb)?.strip_suffix(':')?;
    (!resource.is_empty()).then_some(resource)
}

/// A template segment is a literal, a whole parameter (`{name}`), or an AIP
/// custom method: a resource part, one `:`, and a literal verb
/// (`{documentId}:batchUpdate`, `spreadsheets:batchGet`).
fn validate_template_segment(segment: &str) -> AppResult<()> {
    let (resource, verb) = split_template_segment(segment);

    if let Some(verb) = verb {
        // One colon only, and the verb is a bare literal: it is compared
        // exactly, so it must never carry a parameter or further structure.
        if verb.is_empty() || !verb.chars().all(|ch| ch.is_ascii_alphanumeric()) {
            return Err(invalid_template());
        }
        if resource.is_empty() {
            return Err(invalid_template());
        }
    }

    if resource.starts_with('{') || resource.ends_with('}') {
        let well_formed = resource.starts_with('{')
            && resource.ends_with('}')
            && resource.len() > 2
            && !resource[1..resource.len() - 1]
                .chars()
                .any(|ch| !ch.is_ascii_alphanumeric() && ch != '_');
        if !well_formed {
            return Err(invalid_template());
        }
    } else if resource.contains(['*', '[', ']', '(', ')', '|', '{', '}']) {
        return Err(invalid_template());
    }
    Ok(())
}

/// Read the parameter-level extension, outside the restricted JSON Schema subset.
/// The same rule builder is used by product policies and selected MCP endpoints.
pub(crate) fn rule_from_endpoint(
    method: &str,
    path: &str,
    parameters: Option<&serde_json::Value>,
) -> AppResult<ProxyOperationRule> {
    let mut rule = ProxyOperationRule {
        method: method.trim().to_ascii_uppercase(),
        path_template: path.to_string(),
        ..Default::default()
    };
    for parameter in parameters
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        if parameter["in"] != "path" {
            if parameter.get("x-nyxid-path-constraint").is_some() {
                return Err(invalid_template());
            }
            continue;
        }
        let name = parameter["name"].as_str().ok_or_else(invalid_template)?;
        let multi_segment = parameter["allowReserved"].as_bool() == Some(true)
            || parameter["x-nyxid-path-segments"].as_bool() == Some(true);
        if multi_segment
            && rule
                .path_parameter_constraints
                .insert(name.to_string(), ProxyPathConstraint::MultiSegment)
                .is_some()
        {
            return Err(invalid_template());
        }
        if let Some(constraint) = parameter.get("x-nyxid-path-constraint") {
            let constraint =
                serde_json::from_value(constraint.clone()).map_err(|_| invalid_template())?;
            if rule
                .path_parameter_constraints
                .insert(name.to_string(), constraint)
                .is_some()
            {
                return Err(invalid_template());
            }
        }
    }
    validate_rule(&rule)?;
    Ok(rule)
}

fn parameter_name(resource: &str) -> Option<&str> {
    resource.strip_prefix('{')?.strip_suffix('}')
}

fn validate_rule(rule: &ProxyOperationRule) -> AppResult<()> {
    validate_template(&rule.path_template)?;
    for name in rule.path_parameter_constraints.keys() {
        if !rule
            .path_template
            .split('/')
            .any(|segment| parameter_name(split_template_segment(segment).0) == Some(name.as_str()))
        {
            return Err(invalid_template());
        }
    }
    Ok(())
}

/// Bind decoded captures only after matching the selected template and its
/// value grammars. Callers must never decode these values again.
pub(crate) fn match_path_arguments(
    rule: &ProxyOperationRule,
    path: &CanonicalPath,
) -> Option<std::collections::BTreeMap<String, String>> {
    validate_rule(rule).ok()?;
    let template_segments: Vec<&str> = rule
        .path_template
        .trim_start_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let mut arguments = std::collections::BTreeMap::new();
    let mut actual_index = 0;
    for (template_index, template) in template_segments.iter().enumerate() {
        let (resource, verb) = split_template_segment(template);
        let Some(name) = parameter_name(resource) else {
            if path.argument_colons.contains_key(&actual_index) {
                return None;
            }
            if path.segments.get(actual_index)?.as_str() != *template {
                return None;
            }
            actual_index += 1;
            continue;
        };
        let multi_segment =
            rule.path_parameter_constraints.get(name) == Some(&ProxyPathConstraint::MultiSegment);
        let value = if multi_segment {
            let remaining = template_segments.len().saturating_sub(template_index + 1);
            let take = path.segments.len().checked_sub(actual_index + remaining)?;
            if take == 0 {
                String::new()
            } else {
                let values = &path.segments[actual_index..actual_index + take];
                if values.iter().any(|value| {
                    value.is_empty()
                        || value == "."
                        || value == ".."
                        || value.contains(['%', '\\', '?', '#'])
                        || value.chars().any(char::is_control)
                }) {
                    return None;
                }
                actual_index += take;
                values.join("/")
            }
        } else {
            let actual = path.segments.get(actual_index)?.as_str();
            actual_index += 1;
            actual.to_string()
        };
        let argument_colons = actual_index
            .checked_sub(1)
            .and_then(|i| path.argument_colons.get(&i));
        if argument_colons.is_some_and(|wire_verb| wire_verb.as_deref() != verb) {
            return None;
        }
        let value = match verb {
            Some(verb) => strip_custom_method(&value, verb)?.to_string(),
            None => value,
        };
        if !multi_segment
            && !parameter_matches(
                rule.path_parameter_constraints.get(name),
                &value,
                argument_colons.is_some(),
            )
        {
            return None;
        }
        if let Some(previous) = arguments.get(name) {
            if previous != &value {
                return None;
            }
        } else {
            arguments.insert(name.to_string(), value);
        }
    }
    (actual_index == path.segments.len()).then_some(arguments)
}

pub(crate) fn rule_matches(rule: &ProxyOperationRule, method: &str, path: &CanonicalPath) -> bool {
    rule.method == method && match_path_arguments(rule, path).is_some()
}

/// Preserve only the custom-method suffix declared by the matched rule.
/// Colons inside a constrained parameter remain encoded as data (as in
/// Google's generated Sheets clients), so they cannot become method delimiters.
pub(crate) fn rule_forwarding_path(
    rule: &ProxyOperationRule,
    method: &str,
    path: &CanonicalPath,
) -> Option<String> {
    if !rule_matches(rule, method, path) {
        return None;
    }
    let arguments = match_path_arguments(rule, path)?;
    let segments = rule
        .path_template
        .trim_start_matches('/')
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(|template| {
            let (resource, verb) = split_template_segment(template);
            let name = parameter_name(resource);
            let value = name
                .and_then(|name| arguments.get(name).map(String::as_str))
                .unwrap_or(resource);
            let encoded = if name.is_some_and(|name| {
                rule.path_parameter_constraints.get(name)
                    == Some(&ProxyPathConstraint::MultiSegment)
            }) {
                value
                    .split('/')
                    .map(urlencoding::encode)
                    .collect::<Vec<_>>()
                    .join("/")
            } else {
                urlencoding::encode(value).into_owned()
            };
            Some(match verb {
                Some(verb) => format!("{encoded}:{verb}"),
                None => encoded,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some(segments.join("/"))
}

fn parameter_matches(
    constraint: Option<&ProxyPathConstraint>,
    value: &str,
    encoded_colons: bool,
) -> bool {
    if matches!(value, "" | "." | "..")
        || value.contains(['%', '/', '\\', '?', '#'])
        || value.chars().any(char::is_control)
    {
        return false;
    }
    match constraint {
        Some(ProxyPathConstraint::SheetsA1Range) => sheets_a1_range(value),
        Some(ProxyPathConstraint::MultiSegment) => true,
        None => (encoded_colons || !value.contains(':')) && !value.chars().any(char::is_whitespace),
    }
}

/// A1 coordinates, named ranges and sheet names. Colons join coordinates and
/// are encoded as data on forwarding, including column names such as `get`.
/// Quoted titles may contain spaces, Unicode, exclamation marks and doubled
/// apostrophes.
fn sheets_a1_range(value: &str) -> bool {
    fn identifier(value: &str) -> bool {
        let mut chars = value.chars();
        chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
            && chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '.'))
    }
    fn sheet(value: &str) -> bool {
        if let Some(quoted) = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
            !quoted.is_empty()
                && !quoted.contains([':', '/', '\\', '?', '*', '[', ']'])
                && !quoted.replace("''", "").contains('\'')
        } else {
            identifier(value)
        }
    }
    fn coordinate(value: &str) -> bool {
        let value = value.strip_prefix('$').unwrap_or(value);
        let letters = value.bytes().take_while(u8::is_ascii_alphabetic).count();
        // Sheets has at most 18,278 columns (ZZZ).
        if letters > 3 {
            return false;
        }
        let rest = &value[letters..];
        let row = rest.strip_prefix('$').unwrap_or(rest);
        if row.is_empty() {
            return letters > 0 && rest.is_empty();
        }
        row.bytes().all(|c| c.is_ascii_digit()) && !row.starts_with('0')
    }
    if value.starts_with('\'') && value.ends_with('\'') {
        return sheet(value);
    }
    let range = if let Some((title, range)) = value.rsplit_once('!') {
        if !sheet(title) {
            return false;
        }
        range
    } else {
        value
    };
    if let Some((start, end)) = range.split_once(':') {
        coordinate(start) && coordinate(end)
    } else {
        coordinate(range) || identifier(range)
    }
}

pub fn authorize_proxy_operation(
    service: &DownstreamService,
    method: &str,
    path: &CanonicalPath,
) -> AppResult<String> {
    authorize_proxy_operation_fields(
        &service.id,
        &service.slug,
        service.proxy_operation_policy.as_ref(),
        method,
        path,
    )
}

pub fn authorize_proxy_operation_fields(
    service_id: &str,
    service_slug: &str,
    policy: Option<&ProxyOperationPolicy>,
    method: &str,
    path: &CanonicalPath,
) -> AppResult<String> {
    let method = method.trim().to_ascii_uppercase();
    let forwarding_path = match policy {
        Some(policy) => policy
            .rules
            .iter()
            .find_map(|rule| rule_forwarding_path(rule, &method, path)),
        None => Some(
            path.segments
                .iter()
                .map(|s| urlencoding::encode(s))
                .collect::<Vec<_>>()
                .join("/"),
        ),
    };
    if let Some(path) = forwarding_path {
        return Ok(path);
    }

    tracing::warn!(
        service_id = %service_id,
        service_slug = %service_slug,
        method = %method,
        reason = "operation_not_allowlisted",
        "Proxy operation authorization denied"
    );
    Err(AppError::NotFound(
        "Service operation not found".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_colons_are_parameter_data_and_only_a_declared_suffix_is_literal() {
        let bare = rule_from_endpoint("GET", "/items/{id}", None).unwrap();
        let custom = rule_from_endpoint("GET", "/items/{id}:read", None).unwrap();
        for value in ["event:42", "item:read", "urn:a:b"] {
            let encoded = format!("items/{}", urlencoding::encode(value));
            let path = CanonicalPath::from_typed_endpoint(&encoded).unwrap();
            assert_eq!(match_path_arguments(&bare, &path).unwrap()["id"], value);
            assert_eq!(
                rule_forwarding_path(&bare, "GET", &path),
                Some(encoded.clone())
            );
            assert!(!rule_matches(&custom, "GET", &path));
            let with_method = format!("{encoded}:read");
            let path = CanonicalPath::from_typed_endpoint(&with_method).unwrap();
            assert!(!rule_matches(&bare, "GET", &path));
            assert_eq!(match_path_arguments(&custom, &path).unwrap()["id"], value);
            assert_eq!(
                rule_forwarding_path(&custom, "GET", &path),
                Some(with_method)
            );
        }
        for path in [
            "items/",
            "items/.",
            "items/..",
            "items/a%2Fb",
            "items/%2e%2e",
            "items/a%252Fb",
            "items/%5C",
            "items/%00",
        ] {
            assert!(CanonicalPath::from_typed_endpoint(path).is_err(), "{path}");
        }
        for path in ["items/a/b", "items/event%3A42%20x", "items/id:read"] {
            assert!(
                !rule_matches(
                    &bare,
                    "GET",
                    &CanonicalPath::from_typed_endpoint(path).unwrap()
                ),
                "{path}"
            );
        }
    }

    #[test]
    fn legacy_policy_serialization_preserves_approval_digest_input() {
        let original = serde_json::json!({"method": "GET", "path_template": "/files/{id}"});
        let rule: ProxyOperationRule = serde_json::from_value(original.clone()).unwrap();
        assert_eq!(serde_json::to_value(rule).unwrap(), original);
    }

    #[test]
    fn multi_segment_endpoint_rules_match_and_forward_each_segment() {
        let parameters = serde_json::json!([{
            "name":"path", "in":"path", "allowReserved":true,
            "schema":{"type":"string"}
        }]);
        let rule =
            rule_from_endpoint("GET", "/repos/{owner}/contents/{path}", Some(&parameters)).unwrap();
        assert_eq!(
            rule.path_parameter_constraints.get("path"),
            Some(&ProxyPathConstraint::MultiSegment)
        );
        let path =
            CanonicalPath::from_mcp_built("/repos/org/contents/backend/src%20file.rs").unwrap();
        assert!(rule_matches(&rule, "GET", &path));
        assert_eq!(
            rule_forwarding_path(&rule, "GET", &path).as_deref(),
            Some("repos/org/contents/backend/src%20file.rs")
        );
        for value in [
            "/repos/org/contents/a/../b",
            "/repos/org/contents/a//b",
            "/repos/org/contents/a%2Fb",
        ] {
            assert!(CanonicalPath::from_mcp_built(value).is_err(), "{value}");
        }
    }

    #[test]
    fn policy_paths_decode_once_and_never_accept_residual_percent_signs() {
        for path in [
            "/v1/documents/id%3AbatchUpdate",
            "/v1/documents/id%253AbatchUpdate",
            "/v1/documents/id%2Fother:batchUpdate",
            "/v1/documents/id%5Cother:batchUpdate",
            "/v1/documents/id%252Fother:batchUpdate",
            "/v1/documents/id%25:batchUpdate",
        ] {
            assert!(
                CanonicalPath::from_rest_decoded(path).is_err(),
                "REST {path}"
            );
            assert!(
                CanonicalPath::from_mcp_literal(path).is_err(),
                "generic {path}"
            );
        }
        // Typed paths contain exactly one encoding pass from build_proxy_args.
        let typed = CanonicalPath::from_mcp_built("/v1/documents/id%3AbatchUpdate").unwrap();
        assert_eq!(
            rule_forwarding_path(&docs_policy().rules[1], "POST", &typed).unwrap(),
            "v1/documents/id:batchUpdate"
        );
        for path in [
            "/v1/documents/id%253AbatchUpdate",
            "/v1/documents/id%25253AbatchUpdate",
            "/v1/documents/id%2Fother:batchUpdate",
            "/v1/documents/id%5Cother:batchUpdate",
            "/v1/documents/id%252Fother:batchUpdate",
            "/v1/documents/id%00:batchUpdate",
        ] {
            assert!(CanonicalPath::from_mcp_built(path).is_err(), "typed {path}");
        }
    }

    #[test]
    fn sheets_titles_with_literal_percent_are_deliberately_rejected() {
        let range = "'Q1 100%'!A1:B2";
        assert!(!parameter_matches(
            Some(&ProxyPathConstraint::SheetsA1Range),
            range,
            false
        ));
        for suffix in ["", ":append", ":clear"] {
            let decoded = format!("/v4/spreadsheets/id/values/{range}{suffix}");
            assert!(matches!(
                CanonicalPath::from_rest_decoded(&decoded),
                Err(AppError::BadRequest(_))
            ));
            assert!(matches!(
                CanonicalPath::from_mcp_literal(&decoded),
                Err(AppError::BadRequest(_))
            ));
            let encoded = format!(
                "/v4/spreadsheets/id/values/{}{suffix}",
                urlencoding::encode(range)
            );
            assert!(matches!(
                CanonicalPath::from_mcp_built(&encoded),
                Err(AppError::BadRequest(_))
            ));
        }
    }

    #[test]
    fn existing_google_policies_keep_spaces_and_percent_out_of_ordinary_ids() {
        use crate::services::google_workspace::GoogleProduct;
        for (product, prefix) in [
            (GoogleProduct::Workspace, "/drive/v3/files"),
            (GoogleProduct::Drive, "/drive/v3/files"),
            (GoogleProduct::Calendar, "/calendar/v3/calendars"),
            (GoogleProduct::Gmail, "/gmail/v1/users/me/messages"),
        ] {
            let policy = product.operation_policy().unwrap();
            let plain = CanonicalPath::from_rest_decoded(&format!("{prefix}/id")).unwrap();
            authorize_proxy_operation_fields("s", "s", Some(&policy), "GET", &plain).unwrap();
            let spaced = CanonicalPath::from_rest_decoded(&format!("{prefix}/id value")).unwrap();
            assert!(matches!(
                authorize_proxy_operation_fields("s", "s", Some(&policy), "GET", &spaced),
                Err(AppError::NotFound(_))
            ));
            assert!(matches!(
                CanonicalPath::from_rest_decoded(&format!("{prefix}/id%value")),
                Err(AppError::BadRequest(_))
            ));
        }
    }

    #[test]
    fn sheets_range_constraint_is_explicit_and_scoped_to_its_parameter() {
        let policy = crate::services::google_workspace::GoogleProduct::Sheets
            .operation_policy()
            .unwrap();
        for range in [
            "Sheet1!A1:B2",
            "'Quarter 1'!$A$1:$B$2",
            "'O''Brien!'!A:A",
            "A5:A",
            "1:10",
            "A1",
            "Revenue",
            "'Sheet 1'",
            "数据!A1:B2",
            "a1:b2",
            "'Sheet!Name'",
        ] {
            for (method, suffix) in [
                ("GET", ""),
                ("PUT", ""),
                ("POST", ":append"),
                ("POST", ":clear"),
            ] {
                let path = CanonicalPath::from_mcp_literal(&format!(
                    "/v4/spreadsheets/id/values/{range}{suffix}"
                ))
                .unwrap();
                let forwarded =
                    authorize_proxy_operation_fields("s", "s", Some(&policy), method, &path)
                        .unwrap_or_else(|e| panic!("{method} {range}{suffix}: {e}"));
                assert_eq!(
                    forwarded.matches(':').count(),
                    usize::from(!suffix.is_empty()),
                    "only the declared method delimiter can stay literal"
                );
                assert_eq!(
                    urlencoding::decode(&forwarded).unwrap(),
                    path.as_policy_path().trim_start_matches('/')
                );
                // An ordinary wildcard never inherits range punctuation permission.
                let plain = ProxyOperationRule {
                    method: method.into(),
                    path_template: format!(
                        "/v4/spreadsheets/{{spreadsheetId}}/values/{{range}}{suffix}"
                    ),
                    ..Default::default()
                };
                if range.contains(':') || range.contains(' ') {
                    assert!(!rule_matches(&plain, method, &path));
                }
            }
        }
        for range in [
            "A1:clear",
            "A1:append",
            "A1:B2:clear",
            "A1:B2:other",
            "A1:",
            ":B2",
            "A0:B2",
            "A1:B0",
            "A1:AAAA",
            "Sheet 1!A1:B2",
            "'Bad:Title'!A1:B2",
            "'unmatched!A1:B2",
        ] {
            let path =
                CanonicalPath::from_mcp_literal(&format!("/v4/spreadsheets/id/values/{range}"))
                    .unwrap();
            assert!(
                authorize_proxy_operation_fields("s", "s", Some(&policy), "GET", &path).is_err(),
                "{range}"
            );
        }
        let path = CanonicalPath::from_mcp_literal("/v4/spreadsheets/A1:B2/values/A1").unwrap();
        assert!(authorize_proxy_operation_fields("s", "s", Some(&policy), "GET", &path).is_err());
    }

    #[test]
    fn a1_column_names_cannot_become_custom_method_delimiters() {
        let parameters = serde_json::json!([{"name":"range", "in":"path", "x-nyxid-path-constraint":"sheets_a1_range"}]);
        let rule = rule_from_endpoint("GET", "/values/{range}", Some(&parameters)).unwrap();
        let path = CanonicalPath::from_mcp_literal("/values/A1:get").unwrap();
        assert_eq!(
            rule_forwarding_path(&rule, "GET", &path).unwrap(),
            "values/A1%3Aget"
        );
    }

    #[test]
    fn unknown_or_misplaced_path_constraints_fail_closed() {
        for parameters in [
            serde_json::json!([{"name":"range", "in":"path", "x-nyxid-path-constraint":"anything"}]),
            serde_json::json!([{"name":"range", "in":"query", "x-nyxid-path-constraint":"sheets_a1_range"}]),
            serde_json::json!([{"name":"missing", "in":"path", "x-nyxid-path-constraint":"sheets_a1_range"}]),
        ] {
            assert!(rule_from_endpoint("GET", "/values/{range}", Some(&parameters)).is_err());
        }
    }

    fn duffel_policy() -> ProxyOperationPolicy {
        normalize_policy(ProxyOperationPolicy {
            rules: vec![
                ProxyOperationRule {
                    method: "POST".into(),
                    path_template: "/air/offer_requests".into(),
                    ..Default::default()
                },
                ProxyOperationRule {
                    method: "GET".into(),
                    path_template: "/air/offers".into(),
                    ..Default::default()
                },
                ProxyOperationRule {
                    method: "GET".into(),
                    path_template: "/air/offers/{id}".into(),
                    ..Default::default()
                },
                ProxyOperationRule {
                    method: "POST".into(),
                    path_template: "/air/orders".into(),
                    ..Default::default()
                },
                ProxyOperationRule {
                    method: "POST".into(),
                    path_template: "/air/payments".into(),
                    ..Default::default()
                },
                ProxyOperationRule {
                    method: "POST".into(),
                    path_template: "/air/order_cancellations".into(),
                    ..Default::default()
                },
                ProxyOperationRule {
                    method: "POST".into(),
                    path_template: "/air/order_cancellations/{id}/actions/confirm".into(),
                    ..Default::default()
                },
            ],
        })
        .expect("valid policy")
    }

    #[test]
    fn duffel_policy_allows_only_declared_operations() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.proxy_operation_policy = Some(duffel_policy());
        let allowed = [
            ("POST", "/air/offer_requests"),
            ("GET", "/air/offers"),
            ("GET", "/air/offers/off_123"),
            ("POST", "/air/orders"),
            ("POST", "/air/payments"),
            ("POST", "/air/order_cancellations"),
            ("POST", "/air/order_cancellations/orc_123/actions/confirm"),
        ];
        for (method, path) in allowed {
            let path = CanonicalPath::from_mcp_literal(path).expect("canonical path");
            authorize_proxy_operation(&service, method, &path).unwrap_or_else(|error| {
                panic!("{method} {} was denied: {error}", path.as_policy_path())
            });
        }
        for (method, path) in [
            ("GET", "/air/orders"),
            ("GET", "/air/orders/ord_123"),
            ("POST", "/identity/component_client_keys"),
        ] {
            let path = CanonicalPath::from_mcp_literal(path).expect("canonical path");
            assert!(
                authorize_proxy_operation(&service, method, &path).is_err(),
                "{method} {} was allowed",
                path.as_policy_path()
            );
        }
    }

    #[test]
    fn missing_policy_preserves_passthrough_behavior() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.proxy_operation_policy = None;
        let path = CanonicalPath::from_mcp_literal("/any/current/operation").unwrap();
        authorize_proxy_operation(&service, "DELETE", &path)
            .expect("a row without a policy must preserve current passthrough behavior");
    }

    #[test]
    fn present_empty_policy_denies_every_operation() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.proxy_operation_policy = Some(ProxyOperationPolicy { rules: vec![] });
        let path = CanonicalPath::from_mcp_literal("/any/current/operation").unwrap();
        assert!(authorize_proxy_operation(&service, "GET", &path).is_err());
    }

    #[test]
    fn canonical_paths_reject_ambiguous_spellings() {
        for path in [
            "/air//offers",
            "/air/offers/",
            "/air/../orders",
            "/air/%2Forders",
            "/air\\orders",
        ] {
            assert!(
                CanonicalPath::from_mcp_literal(path).is_err(),
                "accepted {path}"
            );
        }
        assert_ne!(
            CanonicalPath::from_mcp_literal("/air/offers").unwrap(),
            CanonicalPath::from_mcp_literal("/Air/offers").unwrap()
        );
    }

    #[test]
    fn rest_and_mcp_canonicalizers_forward_equivalent_paths_identically() {
        let rest = CanonicalPath::from_rest_decoded("air/offers/off_123").unwrap();
        let mcp = CanonicalPath::from_mcp_literal("/air/offers/off_123").unwrap();
        assert_eq!(rest, mcp);
        assert_eq!(
            authorize_proxy_operation_fields("s", "s", Some(&duffel_policy()), "GET", &rest)
                .unwrap(),
            authorize_proxy_operation_fields("s", "s", Some(&duffel_policy()), "GET", &mcp)
                .unwrap()
        );
    }

    fn docs_policy() -> ProxyOperationPolicy {
        normalize_policy(ProxyOperationPolicy {
            rules: vec![
                ProxyOperationRule {
                    method: "GET".into(),
                    path_template: "/v1/documents/{documentId}".into(),
                    ..Default::default()
                },
                ProxyOperationRule {
                    method: "POST".into(),
                    path_template: "/v1/documents/{documentId}:batchUpdate".into(),
                    ..Default::default()
                },
            ],
        })
        .expect("valid policy")
    }

    /// Google's Docs/Sheets/Slides APIs address custom methods with a colon.
    /// Percent-encoding it makes Google answer 400, so the colon has to survive
    /// canonicalization and forwarding intact.
    #[test]
    fn aip_custom_methods_survive_canonicalization_and_forwarding() {
        let path = CanonicalPath::from_mcp_built("/v1/documents/abc:batchUpdate").unwrap();
        assert_eq!(
            rule_forwarding_path(&docs_policy().rules[1], "POST", &path).unwrap(),
            "v1/documents/abc:batchUpdate"
        );
        assert_eq!(path.as_policy_path(), "/v1/documents/abc:batchUpdate");

        let rest = CanonicalPath::from_rest_decoded("v1/documents/abc:batchUpdate").unwrap();
        assert_eq!(
            rule_forwarding_path(&docs_policy().rules[1], "POST", &rest).unwrap(),
            rule_forwarding_path(&docs_policy().rules[1], "POST", &path).unwrap()
        );
    }

    #[test]
    fn literal_colon_segments_match_the_entire_declared_segment() {
        for (template, refused) in [
            (
                "/v4/spreadsheets/sheet/values/Sheet1!A1:B2",
                [
                    "/v4/spreadsheets/sheet/values/Sheet1!A1",
                    "/v4/spreadsheets/sheet/values/Sheet1!A1:C2",
                ],
            ),
            (
                "/v4/spreadsheets:batchGet",
                ["/v4/spreadsheets", "/v4/spreadsheets:batchUpdate"],
            ),
        ] {
            let rule = ProxyOperationRule {
                method: "GET".into(),
                path_template: template.into(),
                ..Default::default()
            };
            let path = CanonicalPath::from_rest_decoded(template).unwrap();
            assert!(rule_matches(&rule, "GET", &path), "{template}");
            assert!(match_path_arguments(&rule, &path).unwrap().is_empty());
            assert!(!rule_matches(&rule, "POST", &path));
            for refused in refused {
                let path = CanonicalPath::from_rest_decoded(refused).unwrap();
                assert!(!rule_matches(&rule, "GET", &path), "{refused}");
            }
        }
    }

    #[test]
    fn everything_except_the_colon_is_still_encoded() {
        let path = CanonicalPath::from_rest_decoded("v1/documents/a@b:batchUpdate").unwrap();
        assert_eq!(
            rule_forwarding_path(&docs_policy().rules[1], "POST", &path).unwrap(),
            "v1/documents/a%40b:batchUpdate"
        );
    }

    #[test]
    fn custom_method_policy_matches_only_the_declared_verb() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.proxy_operation_policy = Some(docs_policy());

        let allowed = CanonicalPath::from_mcp_literal("/v1/documents/abc:batchUpdate").unwrap();
        authorize_proxy_operation(&service, "POST", &allowed).expect("declared verb is allowed");

        for (method, path) in [
            // A different custom verb on the same resource is a different operation.
            ("POST", "/v1/documents/abc:batchDelete"),
            // The bare resource is not the custom method.
            ("POST", "/v1/documents/abc"),
            // An empty resource part must never satisfy the parameter.
            ("POST", "/v1/documents/:batchUpdate"),
            // A second colon must not be absorbed into the resource.
            ("POST", "/v1/documents/abc:x:batchUpdate"),
        ] {
            let path = CanonicalPath::from_mcp_literal(path).unwrap();
            assert!(
                authorize_proxy_operation(&service, method, &path).is_err(),
                "{method} {} was allowed",
                path.as_policy_path()
            );
        }
    }

    /// Now that `:` is forwarded literally, a bare `{id}` must not be a hole
    /// through which an un-allowlisted custom method reaches the upstream.
    #[test]
    fn a_bare_parameter_does_not_smuggle_a_custom_method() {
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.proxy_operation_policy = Some(docs_policy());

        let smuggled = CanonicalPath::from_mcp_literal("/v1/documents/abc:delete").unwrap();
        assert!(
            authorize_proxy_operation(&service, "GET", &smuggled).is_err(),
            "GET /v1/documents/{{documentId}} must not match a colon custom method"
        );

        let plain = CanonicalPath::from_mcp_literal("/v1/documents/abc").unwrap();
        authorize_proxy_operation(&service, "GET", &plain).expect("the plain resource still works");
    }

    #[test]
    fn custom_method_templates_reject_malformed_verbs() {
        for template in [
            "/v1/documents/{documentId}:",
            "/v1/documents/:batchUpdate",
            "/v1/documents/{documentId}:batch:update",
            "/v1/documents/{documentId}:batch-update",
            "/v1/documents/{documentId}:{verb}",
        ] {
            assert!(
                normalize_policy(ProxyOperationPolicy {
                    rules: vec![ProxyOperationRule {
                        method: "POST".into(),
                        path_template: template.into(),
                        ..Default::default()
                    }]
                })
                .is_err(),
                "accepted {template}"
            );
        }
        normalize_policy(ProxyOperationPolicy {
            rules: vec![ProxyOperationRule {
                method: "POST".into(),
                path_template: "/v1/documents/{documentId}:batchUpdate".into(),
                ..Default::default()
            }],
        })
        .expect("a well-formed custom method is accepted");
    }

    #[test]
    fn template_grammar_is_deliberately_small() {
        for template in [
            "air/offers",
            "/air/**",
            "/air/[a-z]",
            "/air/{id}/",
            "/air/{bad-name}",
        ] {
            assert!(
                normalize_policy(ProxyOperationPolicy {
                    rules: vec![ProxyOperationRule {
                        method: "GET".into(),
                        path_template: template.into(),
                        ..Default::default()
                    }]
                })
                .is_err(),
                "accepted {template}"
            );
        }
    }
}

use serde_json::Value;

use crate::errors::{AppError, AppResult};
use crate::models::service_endpoint::{EndpointRisk, OperationResponseContract};
use crate::services::content_type::{
    is_binary_content_type, is_json_content_type, normalize_content_type,
    schema_contains_binary_field, schema_is_binary,
};

/// A single endpoint parsed from an OpenAPI/Swagger specification.
#[cfg_attr(test, derive(serde::Serialize))]
pub struct ParsedEndpoint {
    pub origin: Option<String>,
    pub source_operation_id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub method: String,
    pub path: String,
    pub parameters: Option<serde_json::Value>,
    pub request_body_schema: Option<serde_json::Value>,
    pub request_content_type: Option<String>,
    pub request_body_required: bool,
    pub response: OperationResponseContract,
    pub risk: Option<EndpointRisk>,
    /// `x-aevatar-tool.destructive`: the operation deletes or replaces data.
    pub destructive: bool,
    /// NyxID's `x-nyxid-changes-existing`: whether the operation changes or
    /// removes what exists where its method says otherwise; `None` leaves it
    /// to the method.
    pub changes_existing: Option<bool>,
    pub supports_idempotency_key: bool,
}

#[derive(Default)]
struct ParsedRequestBody {
    content_type: Option<String>,
    schema: Option<serde_json::Value>,
    required: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Swagger2FormBodyKind {
    FileUpload,
    FormFields,
}

/// Parse endpoints from a pre-fetched OpenAPI/Swagger spec JSON value.
///
/// Use this when the spec has already been fetched through a hardened path
/// (e.g., `api_docs_service::fetch_spec_json`).
pub fn parse_openapi_spec_value(spec: &serde_json::Value) -> AppResult<Vec<ParsedEndpoint>> {
    parse_spec_value(spec, false, &mut ExpansionBudget::default())
}

fn parse_spec_value(
    spec: &Value,
    hosted: bool,
    budget: &mut ExpansionBudget,
) -> AppResult<Vec<ParsedEndpoint>> {
    let is_openapi3 = spec.get("openapi").is_some();
    if !is_openapi3 && spec.get("swagger").is_none() {
        return Err(AppError::BadRequest(
            "Spec must contain an 'openapi' or 'swagger' key".to_string(),
        ));
    }
    let mut endpoints = parse_endpoints_from_spec(spec, is_openapi3, budget)?;
    if hosted {
        return Ok(endpoints);
    }
    // Resolve references/overrides first, then discard NyxID-only authority from
    // remote specifications, including markers hidden behind arbitrary refs.
    // Standard allowReserved remains available to remote producers.
    for endpoint in &mut endpoints {
        if let Some(parameters) = endpoint
            .parameters
            .as_mut()
            .and_then(serde_json::Value::as_array_mut)
        {
            for parameter in parameters {
                if let Some(object) = parameter.as_object_mut() {
                    object.remove(super::operation_path::PATH_SEGMENTS);
                }
            }
        }
    }
    Ok(endpoints)
}

/// Only compiled overlays may opt in with NyxID-owned parameter metadata.
/// Callers loading remote specs must use `parse_openapi_spec_value` instead.
pub(crate) fn parse_hosted_openapi_spec_value(
    spec: &serde_json::Value,
) -> AppResult<Vec<ParsedEndpoint>> {
    parse_spec_value(spec, true, &mut ExpansionBudget::default())
}

/// NyxID-owned extensions are honoured only when the supplied document is
/// exactly the compiled overlay registered for this hosted path. Any other
/// document at a lookalike URL (for example an instance-mounted spec) is parsed
/// as a remote document: its own operations govern and NyxID extensions are
/// stripped.
pub(crate) fn parse_openapi_spec_for_url(
    spec: &serde_json::Value,
    url: &str,
) -> AppResult<Vec<ParsedEndpoint>> {
    parse_openapi_spec_for_url_with_stats(spec, url).map(|(endpoints, _)| endpoints)
}

pub(crate) fn parse_openapi_spec_for_url_with_stats(
    spec: &Value,
    url: &str,
) -> AppResult<(Vec<ParsedEndpoint>, bool)> {
    let hosted = super::api_docs_service::hosted_catalog_spec_for_url(url)?
        .is_some_and(|hosted| hosted.as_ref() == spec);
    let mut budget = ExpansionBudget::default();
    let endpoints = parse_spec_value(spec, hosted, &mut budget)?;
    Ok((endpoints, budget.exhausted))
}

/// Fetch and parse an OpenAPI 3.x or Swagger 2.0 spec (JSON or YAML) from a URL.
///
/// For each path+operation, extracts the operationId (or generates one from
/// method+path), summary/description, parameters, and requestBody schema.
pub async fn parse_openapi_spec(
    approved: Option<&str>,
    base: &str,
    url: &str,
) -> AppResult<Vec<ParsedEndpoint>> {
    if let Some(spec) = super::api_docs_service::hosted_catalog_spec_for_url(url)? {
        return parse_hosted_openapi_spec_value(&spec);
    }
    let target =
        url::Url::parse(url).map_err(|_| AppError::BadRequest("Invalid spec URL".into()))?;
    let client = if approved == Some(base)
        && url::Url::parse(base).is_ok_and(|base| base.origin() == target.origin())
    {
        super::proxy_destination::http::for_url(approved, base, &target, false)?.ordinary()?
    } else {
        super::proxy_destination::http::public_delivery(url)?.1
    };
    let resp = client
        .get(target)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
        .map_err(|error| {
            AppError::BadRequest(if super::proxy_destination::http::denied_address(&error) {
                "Spec destination is not permitted".into()
            } else {
                "Failed to fetch OpenAPI spec".into()
            })
        })?;

    if !resp.status().is_success() {
        return Err(AppError::BadRequest(format!(
            "OpenAPI spec returned HTTP {}",
            resp.status()
        )));
    }

    let body = resp
        .bytes()
        .await
        .map_err(|_| AppError::BadRequest("Failed to read OpenAPI spec body".into()))?;

    let spec = crate::services::api_docs_service::parse_spec_body(body).await?;

    parse_openapi_spec_for_url(&spec, url)
}

fn parse_endpoints_from_spec(
    spec: &serde_json::Value,
    is_openapi3: bool,
    budget: &mut ExpansionBudget,
) -> AppResult<Vec<ParsedEndpoint>> {
    validate_mcp_marker_locations(spec, spec, ProjectionObject::Document, budget)?;
    let paths = spec
        .get("paths")
        .and_then(|p| p.as_object())
        .ok_or_else(|| AppError::BadRequest("Spec missing 'paths' object".to_string()))?;

    let http_methods = ["get", "post", "put", "delete", "patch"];
    let mut endpoints = Vec::new();

    for (path, path_item) in paths {
        let Some(path_obj) = path_item.as_object() else {
            continue;
        };

        for method in &http_methods {
            let Some(operation) = path_obj.get(*method) else {
                continue;
            };

            let source_operation_id = operation
                .get("operationId")
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            let name = extract_name(operation, method, path);
            let description = extract_description(operation);
            let parameters = extract_parameters_with_spec(operation, path_obj, spec, budget)?;
            let request_body = if is_openapi3 {
                extract_request_body_openapi3_with_spec(operation, spec, budget)?
            } else {
                extract_request_body_swagger2(operation, path_obj, spec, budget)
            };
            let response = extract_response_contract(operation, spec, is_openapi3, budget);
            let risk = operation
                .get("x-aevatar-tool")
                .and_then(|value| value.get("readOnly"))
                .and_then(|value| value.as_bool())
                .map(|read_only| {
                    if read_only {
                        EndpointRisk::Read
                    } else {
                        EndpointRisk::Write
                    }
                });
            let destructive = operation
                .get("x-aevatar-tool")
                .and_then(|value| value.get("destructive"))
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            let changes_existing = operation
                .get("x-nyxid-changes-existing")
                .and_then(|value| value.as_bool());
            let supports_idempotency_key = operation
                .get("x-nyxid-idempotency-key")
                .and_then(|value| value.as_bool())
                .unwrap_or(false)
                || parameters.as_ref().is_some_and(|parameters| {
                    parameters.as_array().is_some_and(|parameters| {
                        parameters.iter().any(|parameter| {
                            parameter.get("in").and_then(|value| value.as_str()) == Some("header")
                                && parameter
                                    .get("name")
                                    .and_then(|value| value.as_str())
                                    .is_some_and(|name| {
                                        name.eq_ignore_ascii_case("idempotency-key")
                                    })
                        })
                    })
                });

            let origin = operation
                .get("servers")
                .or_else(|| path_item.get("servers"))
                .or_else(|| spec.get("servers"))
                .and_then(|servers| servers.as_array())
                .and_then(|servers| servers.first())
                .and_then(|server| server["url"].as_str())
                .and_then(|server| url::Url::parse(server).ok())
                .filter(|server| matches!(server.scheme(), "http" | "https"))
                .map(|server| server.origin().ascii_serialization());
            endpoints.push(ParsedEndpoint {
                origin,
                source_operation_id,
                name,
                description,
                method: method.to_uppercase(),
                path: path.clone(),
                parameters,
                request_body_schema: request_body.schema,
                request_content_type: request_body.content_type,
                request_body_required: request_body.required,
                response,
                risk,
                destructive,
                changes_existing,
                supports_idempotency_key,
            });
        }
    }

    Ok(endpoints)
}

fn extract_response_contract(
    operation: &serde_json::Value,
    spec: &serde_json::Value,
    is_openapi3: bool,
    budget: &mut ExpansionBudget,
) -> OperationResponseContract {
    if is_openapi3 {
        extract_openapi3_response_contract(operation, spec, budget)
    } else {
        extract_swagger2_response_contract(operation, spec, budget)
    }
}

pub(super) fn success_responses(operation: &serde_json::Value) -> Vec<&serde_json::Value> {
    let Some(responses) = operation
        .get("responses")
        .and_then(|value| value.as_object())
    else {
        return Vec::new();
    };

    let mut success: Vec<&serde_json::Value> = responses
        .iter()
        .filter(|(status, _)| {
            status.len() == 3
                && status
                    .as_bytes()
                    .first()
                    .is_some_and(|first| *first == b'2')
        })
        .map(|(_, response)| response)
        .collect();
    if success.is_empty()
        && let Some(default) = responses.get("default")
    {
        success.push(default);
    }
    success
}

fn extract_openapi3_response_contract(
    operation: &serde_json::Value,
    spec: &serde_json::Value,
    budget: &mut ExpansionBudget,
) -> OperationResponseContract {
    let mut content_types = Vec::new();
    let mut binary_artifact = false;
    let mut classifiable = false;

    for response in success_responses(operation) {
        let Some(response) = budget.resolve(spec, response, RefKind::Response) else {
            continue;
        };
        let Some(content) = response.get("content").and_then(|value| value.as_object()) else {
            continue;
        };
        for (content_type, media) in content {
            content_types.push(normalize_content_type(content_type));
            let is_binary =
                is_binary_content_type(content_type) || schema_is_binary(media.get("schema"));
            binary_artifact |= is_binary;
            classifiable |= is_binary || is_concrete_content_type(content_type);
        }
    }

    content_types.sort_unstable();
    content_types.dedup();
    OperationResponseContract {
        content_types,
        binary_artifact: classifiable.then_some(binary_artifact),
    }
}

fn extract_swagger2_response_contract(
    operation: &serde_json::Value,
    spec: &serde_json::Value,
    budget: &mut ExpansionBudget,
) -> OperationResponseContract {
    let mut content_types: Vec<String> = operation
        .get("produces")
        .or_else(|| spec.get("produces"))
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .map(normalize_content_type)
        .collect();
    content_types.sort_unstable();
    content_types.dedup();

    let binary_schema = success_responses(operation).into_iter().any(|response| {
        let Some(response) = budget.resolve(spec, response, RefKind::Response) else {
            return false;
        };
        schema_is_binary(response.get("schema"))
    });
    let binary_media = content_types
        .iter()
        .any(|content_type| is_binary_content_type(content_type));
    let classifiable = binary_schema
        || content_types
            .iter()
            .any(|content_type| is_concrete_content_type(content_type));

    OperationResponseContract {
        content_types,
        binary_artifact: classifiable.then_some(binary_schema || binary_media),
    }
}

/// Extract or generate a tool-safe name from the operation.
fn extract_name(operation: &serde_json::Value, method: &str, path: &str) -> String {
    if let Some(id) = operation.get("operationId").and_then(|v| v.as_str()) {
        sanitize_name(id)
    } else {
        generate_name(method, path)
    }
}

/// Generate a name from method + path: e.g. GET /users/{id} -> get_users_by_id
fn generate_name(method: &str, path: &str) -> String {
    let path_part: String = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(|segment| {
            if segment.starts_with('{') && segment.ends_with('}') {
                format!("by_{}", &segment[1..segment.len() - 1])
            } else {
                segment.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("_");

    let raw = format!("{}_{}", method.to_lowercase(), path_part);
    sanitize_name(&raw)
}

/// Sanitize a string into a valid MCP tool name: ^[a-z][a-z0-9_]*$
pub(crate) fn sanitize_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();

    // Ensure starts with a letter
    let trimmed = cleaned.trim_start_matches('_');
    if trimmed.is_empty() {
        return "unnamed_endpoint".to_string();
    }

    let first = trimmed.chars().next().unwrap();
    if first.is_ascii_digit() {
        format!("op_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Extract description by combining summary and description fields.
///
/// When both `summary` and `description` are present, they are joined with
/// a newline so the MCP tool receives the full context. Falls back to
/// whichever field exists.
fn extract_description(operation: &serde_json::Value) -> Option<String> {
    let summary = operation.get("summary").and_then(|v| v.as_str());
    let description = operation.get("description").and_then(|v| v.as_str());

    match (summary, description) {
        (Some(s), Some(d)) => Some(format!("{s}\n\n{d}")),
        (Some(s), None) => Some(s.to_string()),
        (None, Some(d)) => Some(d.to_string()),
        (None, None) => None,
    }
}

/// Validate the declaration before narrowing it, and also validate persisted
/// parameters at execution time. Only path/query arguments have a runtime guard.
pub(crate) fn mcp_enum_projection(
    parameter: &serde_json::Value,
) -> AppResult<Option<&Vec<serde_json::Value>>> {
    checked_enum_projection(parameter, &mut ExpansionBudget::default(), false)
}

fn checked_enum_projection<'a>(
    parameter: &'a Value,
    budget: &mut ExpansionBudget,
    incomplete: bool,
) -> AppResult<Option<&'a Vec<Value>>> {
    if let Some(schema) = parameter.get("schema") {
        validate_mcp_marker_locations(parameter, schema, ProjectionObject::Schema, budget)?;
    }
    if parameter.get("x-nyxid-mcp-media").is_some() {
        return Err(AppError::BadRequest("MCP projection markers must be outside schemas and on their supported parameter/requestBody objects".into()));
    }
    let Some(marker) = parameter.get("x-nyxid-mcp-enum") else {
        return Ok(None);
    };
    // Keep the declaration and marker together when its source enum is still a
    // reference. The execution-time check always requires a verified subset.
    if incomplete && (parameter.get("$ref").is_some() || parameter["schema"].get("$ref").is_some())
    {
        return Ok(None);
    }
    let invalid = || {
        AppError::BadRequest(
        "x-nyxid-mcp-enum requires a named path/query parameter and a nonempty subset of its schema.enum".into()
    )
    };
    if !matches!(parameter["in"].as_str(), Some("path" | "query"))
        || parameter["name"].as_str().is_none_or(str::is_empty)
    {
        return Err(invalid());
    }
    let projected = marker
        .as_array()
        .filter(|values| !values.is_empty())
        .ok_or_else(invalid)?;
    let declared = parameter["schema"]["enum"].as_array().ok_or_else(invalid)?;
    if projected.iter().any(|value| !declared.contains(value)) {
        return Err(invalid());
    }
    if let Some(default) = parameter["schema"].get("default")
        && !projected.contains(default)
    {
        return Err(AppError::BadRequest(
            "x-nyxid-mcp-enum excludes the declared schema.default".into(),
        ));
    }
    Ok(Some(projected))
}

fn contains_mcp_marker(value: &serde_json::Value) -> bool {
    value.get("x-nyxid-mcp-enum").is_some() || value.get("x-nyxid-mcp-media").is_some()
}

#[derive(Clone, Copy)]
enum ProjectionObject {
    Document,
    Paths,
    PathItem,
    Operation,
    Components,
    ParameterMap,
    ParameterList,
    Parameter,
    BodyMap,
    Body,
    ContentMap,
    Media,
    ResponseMap,
    Response,
    HeaderMap,
    Header,
    SchemaMap,
    Schema,
    Other,
}

impl ProjectionObject {
    fn child(self, key: &str) -> Self {
        use ProjectionObject::*;
        match (self, key) {
            (Document, "paths") => Paths,
            (Document, "components") => Components,
            (Document, "parameters") | (Components, "parameters") => ParameterMap,
            (Document, "definitions") | (Components, "schemas") => SchemaMap,
            (Components, "requestBodies") => BodyMap,
            (Components, "responses") => ResponseMap,
            (Components | Response, "headers") => HeaderMap,
            (HeaderMap, _) => Header,
            (Paths, _) => PathItem,
            (
                PathItem,
                "get" | "post" | "put" | "patch" | "delete" | "head" | "options" | "trace",
            ) => Operation,
            (PathItem | Operation, "parameters") => ParameterList,
            (Operation, "requestBody") => Body,
            (Operation, "responses") => ResponseMap,
            (ParameterMap | ParameterList, _) => Parameter,
            (BodyMap, _) => Body,
            (ResponseMap, _) => Response,
            (Parameter | Body | Response, "content") => ContentMap,
            (ContentMap, _) => Media,
            (Parameter | Media | Response | Header, "schema") => Schema,
            (
                Schema,
                "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas",
            ) => SchemaMap,
            (SchemaMap, _) => Schema,
            (
                Schema,
                "items"
                | "additionalProperties"
                | "contains"
                | "not"
                | "if"
                | "then"
                | "else"
                | "propertyNames",
            ) => Schema,
            (Schema, "allOf" | "anyOf" | "oneOf" | "prefixItems") => Schema,
            // Elements of a schema-combinator array are schemas too.
            (Schema, key) if key.parse::<usize>().is_ok() => Schema,
            _ => Other,
        }
    }

    fn is_name_map(self) -> bool {
        matches!(
            self,
            Self::Paths
                | Self::ParameterMap
                | Self::BodyMap
                | Self::ContentMap
                | Self::ResponseMap
                | Self::HeaderMap
                | Self::SchemaMap
        )
    }
}

/// Check raw locations as well as resolved declarations, including parameters
/// discarded by inclusion/override rules. Name maps contain user-chosen names;
/// only their values are declarations, even when a name resembles a keyword.
fn validate_mcp_marker_locations(
    root: &serde_json::Value,
    value: &serde_json::Value,
    context: ProjectionObject,
    budget: &mut ExpansionBudget,
) -> AppResult<()> {
    // Descriptions, security schemes and vendor extensions are opaque metadata.
    // Walk only structural OpenAPI objects and JSON Schema declarations.
    if matches!(context, ProjectionObject::Other) {
        return Ok(());
    }
    let parameter_location = matches!(context, ProjectionObject::Parameter);
    let body_location = matches!(context, ProjectionObject::Body);
    if !context.is_name_map() {
        if parameter_location || value.get("x-nyxid-mcp-enum").is_some() {
            if !parameter_location {
                return Err(AppError::BadRequest("x-nyxid-mcp-enum is supported only on a path/query parameter object, outside schema".into()));
            }
            if let Some((resolved, incomplete)) =
                budget.resolve_with_status(root, value, RefKind::Parameter)
            {
                checked_enum_projection(&resolved, budget, incomplete)?;
            } else if contains_mcp_marker(value) {
                return Err(AppError::BadRequest(
                    "Cannot resolve parameter carrying x-nyxid-mcp-enum".into(),
                ));
            }
        }
        if body_location || value.get("x-nyxid-mcp-media").is_some() {
            if !body_location {
                return Err(AppError::BadRequest(
                    "x-nyxid-mcp-media is supported only on a requestBody object, outside schema"
                        .into(),
                ));
            }
            if let Some((resolved, incomplete)) =
                budget.resolve_with_status(root, value, RefKind::RequestBody)
            {
                if let Some(marker) = resolved.get("x-nyxid-mcp-media")
                    && !(incomplete && resolved.get("$ref").is_some())
                {
                    let content = resolved["content"].as_object().ok_or_else(|| {
                        AppError::BadRequest(
                            "x-nyxid-mcp-media requires requestBody content".into(),
                        )
                    })?;
                    select_openapi3_media(content, Some(marker))?;
                }
            } else if contains_mcp_marker(value) {
                return Err(AppError::BadRequest(
                    "Cannot resolve requestBody carrying x-nyxid-mcp-media".into(),
                ));
            }
        }
    }
    match value {
        serde_json::Value::Object(object) => {
            for (key, child) in object {
                if !context.is_name_map()
                    && matches!(key.as_str(), "example" | "examples" | "default" | "enum")
                {
                    continue;
                }
                validate_mcp_marker_locations(root, child, context.child(key), budget)?;
            }
        }
        serde_json::Value::Array(array) => {
            for (index, child) in array.iter().enumerate() {
                validate_mcp_marker_locations(
                    root,
                    child,
                    context.child(&index.to_string()),
                    budget,
                )?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Extract parameters from both operation-level and path-level.
#[cfg(test)]
fn extract_parameters(
    operation: &serde_json::Value,
    path_obj: &serde_json::Map<String, serde_json::Value>,
) -> Option<serde_json::Value> {
    extract_parameters_with_spec(
        operation,
        path_obj,
        operation,
        &mut ExpansionBudget::default(),
    )
    .expect("valid test parameters")
}

fn extract_parameters_with_spec(
    operation: &serde_json::Value,
    path_obj: &serde_json::Map<String, serde_json::Value>,
    spec: &serde_json::Value,
    budget: &mut ExpansionBudget,
) -> AppResult<Option<serde_json::Value>> {
    let mut all_params = Vec::new();

    // Later operation parameters override earlier path parameters by name and location.
    for source in [path_obj.get("parameters"), operation.get("parameters")]
        .into_iter()
        .flatten()
    {
        for p in source.as_array().into_iter().flatten() {
            if let Some((mut param, incomplete)) =
                budget.resolve_with_status(spec, p, RefKind::Parameter)
            {
                if let Some(projected) = checked_enum_projection(&param, budget, incomplete)? {
                    param["schema"]["enum"] = Value::Array(projected.to_vec());
                }
                if should_include_parameter(&param) {
                    merge_parameter(&mut all_params, param);
                }
            }
        }
    }

    if all_params.is_empty() {
        Ok(None)
    } else {
        Ok(Some(serde_json::Value::Array(all_params)))
    }
}

fn should_include_parameter(param: &serde_json::Value) -> bool {
    matches!(
        param.get("in").and_then(|v| v.as_str()),
        Some("path" | "query" | "header" | "cookie")
    ) && param
        .get("name")
        .and_then(|v| v.as_str())
        .is_some_and(|name| !name.is_empty())
}

fn merge_parameter(params: &mut Vec<serde_json::Value>, param: serde_json::Value) {
    if let Some((name, location)) = parameter_identity(&param) {
        params.retain(|existing| {
            parameter_identity(existing) != Some((name.clone(), location.clone()))
        });
    }
    params.push(param);
}

/// Extract requestBody schema for OpenAPI 3.x.
#[cfg(test)]
fn extract_request_body_openapi3(operation: &serde_json::Value) -> ParsedRequestBody {
    extract_request_body_openapi3_with_spec(operation, operation, &mut ExpansionBudget::default())
        .expect("valid test body")
}

fn extract_request_body_openapi3_with_spec(
    operation: &serde_json::Value,
    spec: &serde_json::Value,
    budget: &mut ExpansionBudget,
) -> AppResult<ParsedRequestBody> {
    let Some(request_body) = operation.get("requestBody") else {
        return Ok(ParsedRequestBody::default());
    };

    let Some((request_body, incomplete)) =
        budget.resolve_with_status(spec, request_body, RefKind::RequestBody)
    else {
        return Ok(ParsedRequestBody::default());
    };

    if incomplete && request_body.get("$ref").is_some() {
        return Ok(ParsedRequestBody::default());
    }
    let Some(content) = request_body
        .get("content")
        .and_then(|content| content.as_object())
    else {
        return Ok(ParsedRequestBody::default());
    };

    let Some((content_type, media)) =
        select_openapi3_media(content, request_body.get("x-nyxid-mcp-media"))?
    else {
        return Ok(ParsedRequestBody::default());
    };

    Ok(ParsedRequestBody {
        content_type: Some(content_type.to_string()),
        schema: media.get("schema").cloned(),
        required: request_body
            .get("required")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    })
}

/// Extract body parameter schema for Swagger 2.0.
fn extract_request_body_swagger2(
    operation: &serde_json::Value,
    path_obj: &serde_json::Map<String, serde_json::Value>,
    spec: &serde_json::Value,
    budget: &mut ExpansionBudget,
) -> ParsedRequestBody {
    let find_body_param = |budget: &mut ExpansionBudget,
                           params: &serde_json::Value|
     -> Option<(serde_json::Value, bool)> {
        params.as_array()?.iter().find_map(|p| {
            let resolved = budget.resolve(spec, p, RefKind::Parameter)?;
            if resolved.get("in").and_then(|v| v.as_str()) == Some("body") {
                Some((
                    resolved
                        .get("schema")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                    resolved
                        .get("required")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                ))
            } else {
                None
            }
        })
    };

    let find_form_data_kind = |budget: &mut ExpansionBudget,
                               params: &serde_json::Value|
     -> Option<(Swagger2FormBodyKind, bool)> {
        let mut saw_form_fields = false;
        let mut saw_file_upload = false;
        let mut required = false;

        for param in params.as_array()? {
            let Some(param) = budget.resolve(spec, param, RefKind::Parameter) else {
                continue;
            };

            if param.get("in").and_then(|v| v.as_str()) != Some("formData") {
                continue;
            }

            required |= param
                .get("required")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

            if param.get("type").and_then(|v| v.as_str()) == Some("file") {
                saw_file_upload = true;
            } else {
                saw_form_fields = true;
            }
        }

        if saw_file_upload {
            Some((Swagger2FormBodyKind::FileUpload, required))
        } else if saw_form_fields {
            Some((Swagger2FormBodyKind::FormFields, required))
        } else {
            None
        }
    };

    // Check operation-level first, then path-level
    let (schema, required) = if let Some(params) = operation.get("parameters")
        && let Some((schema, required)) = find_body_param(budget, params)
    {
        (Some(schema), required)
    } else if let Some(params) = path_obj.get("parameters")
        && let Some((schema, required)) = find_body_param(budget, params)
    {
        (Some(schema), required)
    } else {
        (None, false)
    };

    let form_data = if let Some(params) = operation.get("parameters")
        && let Some(form_data) = find_form_data_kind(budget, params)
    {
        Some(form_data)
    } else if let Some(params) = path_obj.get("parameters")
        && let Some(form_data) = find_form_data_kind(budget, params)
    {
        Some(form_data)
    } else {
        None
    };

    let form_data_kind = form_data.as_ref().map(|(kind, _)| *kind);
    let content_type = extract_swagger2_consumes(operation, spec, schema.as_ref(), form_data_kind);
    let body_required = if schema.is_some() {
        required
    } else {
        form_data.map(|(_, required)| required).unwrap_or(false)
    };

    ParsedRequestBody {
        content_type,
        schema,
        required: body_required,
    }
}

fn select_openapi3_media<'a>(
    content: &'a serde_json::Map<String, serde_json::Value>,
    marker: Option<&serde_json::Value>,
) -> AppResult<Option<(&'a str, &'a serde_json::Value)>> {
    if let Some(marker) = marker {
        let selected = marker
            .as_str()
            .and_then(|key| content.get_key_value(key))
            .ok_or_else(|| {
                AppError::BadRequest(
                    "x-nyxid-mcp-media must name an existing requestBody content entry".into(),
                )
            })?;
        let content_type = selected.0.as_str();
        let normalized = normalize_content_type(content_type);
        if content_type.parse::<mime::Mime>().is_err()
            || reqwest::header::HeaderValue::from_str(content_type).is_err()
            || !is_concrete_content_type(content_type)
            || normalized.starts_with("multipart/")
            || !selected.1.is_object()
            || !selected
                .1
                .get("schema")
                .is_some_and(serde_json::Value::is_object)
        {
            return Err(AppError::BadRequest("x-nyxid-mcp-media must select a concrete supported media object with a schema; multipart MCP bodies are unsupported".into()));
        }
        return Ok(Some((content_type, selected.1)));
    }
    if let Some((content_type, media)) = content.iter().find(|(content_type, media)| {
        is_concrete_content_type(content_type) && is_upload_media(content_type, media)
    }) {
        return Ok(Some((content_type.as_str(), media)));
    }

    if let Some((content_type, media)) = content
        .iter()
        .find(|(content_type, media)| is_upload_media(content_type, media))
    {
        return Ok(Some((content_type.as_str(), media)));
    }

    if let Some((content_type, media)) = content.get_key_value("application/json") {
        return Ok(Some((content_type.as_str(), media)));
    }

    if let Some((content_type, media)) = content
        .iter()
        .find(|(content_type, _)| is_json_content_type(content_type))
    {
        return Ok(Some((content_type.as_str(), media)));
    }

    if let Some((content_type, media)) = content
        .iter()
        .find(|(content_type, _)| is_concrete_content_type(content_type))
    {
        return Ok(Some((content_type.as_str(), media)));
    }

    Ok(content
        .get_key_value("*/*")
        .map(|(content_type, media)| (content_type.as_str(), media)))
}

fn extract_swagger2_consumes(
    operation: &serde_json::Value,
    spec: &serde_json::Value,
    body_schema: Option<&serde_json::Value>,
    form_data_kind: Option<Swagger2FormBodyKind>,
) -> Option<String> {
    let prefers_binary = schema_is_binary(body_schema);

    operation
        .get("consumes")
        .and_then(|value| select_swagger2_content_type(value, prefers_binary, form_data_kind))
        .or_else(|| {
            spec.get("consumes").and_then(|value| {
                select_swagger2_content_type(value, prefers_binary, form_data_kind)
            })
        })
        .or_else(|| form_data_kind.map(default_swagger2_form_content_type))
        .or_else(|| prefers_binary.then(|| "application/octet-stream".to_string()))
}

fn select_swagger2_content_type(
    value: &serde_json::Value,
    prefers_binary: bool,
    form_data_kind: Option<Swagger2FormBodyKind>,
) -> Option<String> {
    let content_types = value.as_array()?;

    if let Some(kind) = form_data_kind
        && let Some(content_type) = select_swagger2_form_content_type(content_types, kind)
    {
        return Some(content_type);
    }

    if prefers_binary
        && let Some(content_type) = content_types.iter().find_map(|entry| {
            let content_type = entry.as_str()?;
            is_binary_content_type(content_type).then(|| content_type.to_string())
        })
    {
        return Some(content_type);
    }

    content_types
        .iter()
        .find_map(|entry| entry.as_str().map(ToString::to_string))
}

fn select_swagger2_form_content_type(
    content_types: &[serde_json::Value],
    kind: Swagger2FormBodyKind,
) -> Option<String> {
    let preferred = match kind {
        Swagger2FormBodyKind::FileUpload => ["multipart/form-data"].as_slice(),
        Swagger2FormBodyKind::FormFields => {
            ["application/x-www-form-urlencoded", "multipart/form-data"].as_slice()
        }
    };

    for preferred_type in preferred {
        if let Some(content_type) = content_types.iter().find_map(|entry| {
            let content_type = entry.as_str()?;
            (normalize_content_type(content_type) == *preferred_type)
                .then(|| content_type.to_string())
        }) {
            return Some(content_type);
        }
    }

    None
}

fn default_swagger2_form_content_type(kind: Swagger2FormBodyKind) -> String {
    match kind {
        Swagger2FormBodyKind::FileUpload => "multipart/form-data",
        Swagger2FormBodyKind::FormFields => "application/x-www-form-urlencoded",
    }
    .to_string()
}

fn is_concrete_content_type(content_type: &str) -> bool {
    let normalized = normalize_content_type(content_type);
    normalized != "*/*" && !normalized.is_empty()
}

fn is_binary_media(content_type: &str, media: &Value) -> bool {
    is_binary_content_type(content_type) || schema_is_binary(media.get("schema"))
}

fn is_upload_media(content_type: &str, media: &Value) -> bool {
    is_binary_media(content_type, media)
        || (normalize_content_type(content_type).starts_with("multipart/")
            && schema_contains_binary_field(media.get("schema")))
}

fn normalize_parameter_name(location: &str, name: &str) -> String {
    if location == "header" {
        name.trim().to_ascii_lowercase()
    } else {
        name.to_string()
    }
}

fn parameter_identity(param: &serde_json::Value) -> Option<(String, String)> {
    let name = param.get("name").and_then(|v| v.as_str())?;
    let location = param.get("in").and_then(|v| v.as_str())?;

    Some((
        normalize_parameter_name(location, name),
        location.to_string(),
    ))
}

fn resolve_local_ref<'a>(
    root: &'a serde_json::Value,
    value: &'a serde_json::Value,
) -> Option<&'a serde_json::Value> {
    let ref_str = value.get("$ref").and_then(|v| v.as_str())?;
    let pointer = ref_str.strip_prefix('#')?;
    root.pointer(pointer)
}

const ROOT_NODE_LIMIT: usize = 4096;
const PARSE_NODE_LIMIT: usize = 65_536;
const REF_DEPTH_LIMIT: usize = 16;

struct ExpansionBudget {
    remaining: usize,
    exhausted: bool,
}

impl Default for ExpansionBudget {
    fn default() -> Self {
        Self {
            remaining: PARSE_NODE_LIMIT,
            exhausted: false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefKind {
    Schema,
    Parameter,
    RequestBody,
    Response,
}

impl ExpansionBudget {
    fn resolve(&mut self, spec: &Value, source: &Value, kind: RefKind) -> Option<Value> {
        self.resolve_with_status(spec, source, kind)
            .map(|(value, _)| value)
    }

    fn resolve_with_status(
        &mut self,
        spec: &Value,
        source: &Value,
        kind: RefKind,
    ) -> Option<(Value, bool)> {
        let allowance = self.remaining.min(ROOT_NODE_LIMIT);
        let mut expansion = RootExpansion {
            spec,
            remaining: allowance,
            visited: Vec::new(),
            exhausted: false,
        };
        // Inline values and retained references are part of the document. Reserve
        // their space before spending any of the allowance on reference targets.
        reserve_nodes(source, &mut expansion.remaining);
        let mut result = source.clone();
        let resolved = expansion.expand(&mut result, kind, 0);
        let used = allowance - expansion.remaining;
        self.remaining -= used;
        self.exhausted |= expansion.exhausted;
        resolved.then_some((result, expansion.exhausted))
    }
}

// Charge containers, scalars and opaque metadata alike. Stop counting as
// soon as the allowance runs out, before allocating a referenced subtree.
fn reserve_nodes(value: &Value, remaining: &mut usize) -> bool {
    if *remaining == 0 {
        return false;
    }
    *remaining -= 1;
    match value {
        Value::Object(map) => map.values().all(|v| reserve_nodes(v, remaining)),
        Value::Array(list) => list.iter().all(|v| reserve_nodes(v, remaining)),
        _ => true,
    }
}

struct RootExpansion<'a> {
    spec: &'a Value,
    remaining: usize,
    visited: Vec<String>,
    exhausted: bool,
}

impl RootExpansion<'_> {
    fn expand(&mut self, value: &mut Value, kind: RefKind, depth: usize) -> bool {
        if let Some(reference) = value.get("$ref").and_then(Value::as_str) {
            if self.visited.iter().any(|seen| seen == reference) {
                return true;
            }
            if self.remaining == 0 || depth >= REF_DEPTH_LIMIT {
                self.exhausted = true;
                return true;
            }
            let Some(target) = resolve_local_ref(self.spec, value) else {
                if kind != RefKind::Schema {
                    return false;
                }
                for (key, sibling) in value.as_object_mut().expect("reference object") {
                    if key != "$ref" {
                        self.expand(sibling, kind, depth + 1);
                    }
                }
                return true;
            };
            if !reserve_nodes(target, &mut self.remaining) {
                self.exhausted = true;
                return true;
            }

            self.visited.push(reference.to_owned());
            let mut expanded = target.clone();
            let resolved = self.expand(&mut expanded, kind, depth + 1);
            self.visited.pop();
            if !resolved {
                return false;
            }
            if kind != RefKind::Response
                && let Some(object) = expanded.as_object_mut()
                && let Value::Object(siblings) = value.take()
            {
                for (key, mut sibling) in siblings {
                    if key != "$ref" {
                        if kind == RefKind::Schema {
                            self.expand(&mut sibling, kind, depth + 1);
                        } else {
                            self.expand_field(&key, &mut sibling, kind, depth + 1);
                        }
                        object.insert(key, sibling);
                    }
                }
            }
            *value = expanded;
        } else if let Some(object) = value.as_object_mut() {
            for (key, child) in object {
                self.expand_field(key, child, kind, depth);
            }
        }
        true
    }

    fn expand_field(&mut self, key: &str, value: &mut Value, kind: RefKind, depth: usize) {
        use RefKind::*;
        match (kind, key) {
            (Parameter | Response, "schema") | (Schema, "items" | "additionalProperties") => {
                self.expand(value, Schema, depth);
            }
            (RequestBody | Response, "content") => {
                if let Some(media) = value.as_object_mut() {
                    for entry in media.values_mut() {
                        if let Some(schema) = entry.get_mut("schema") {
                            self.expand(schema, Schema, depth);
                        }
                    }
                }
            }
            (Schema, "properties") => {
                if let Some(properties) = value.as_object_mut() {
                    for schema in properties.values_mut() {
                        self.expand(schema, Schema, depth);
                    }
                }
            }
            (Schema, "allOf" | "anyOf" | "oneOf") => {
                if let Some(variants) = value.as_array_mut() {
                    for schema in variants {
                        self.expand(schema, Schema, depth);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosted_overlays_fit_the_expansion_limits() {
        fn check(name: &str, spec: &Value) {
            let mut budget = ExpansionBudget::default();
            let endpoints = parse_spec_value(spec, true, &mut budget).unwrap();
            assert!(!endpoints.is_empty(), "{name}");
            assert!(!budget.exhausted, "{name}");
        }
        for entry in
            std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/specs/catalog")).unwrap()
        {
            let path = entry.unwrap().path();
            let spec = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            check(path.file_name().unwrap().to_str().unwrap(), &spec);
        }
        for key in ["google-drive", "google-workspace"] {
            check(
                key,
                &super::super::catalog_spec_registry::spec_for_key(key).unwrap(),
            );
        }
    }

    #[test]
    fn shared_schemas_fit_the_root_budget_and_keep_remaining_references() {
        use serde_json::json;
        let reference = json!({"$ref": "#/components/schemas/Choices"});
        let choices: Vec<usize> = (0..ROOT_NODE_LIMIT / 8).collect();
        let schema = json!({"allOf": vec![reference.clone(); 12]});
        let spec = json!({
            "openapi": "3.1.0",
            "components": {"schemas": {"Choices": {"type": "integer", "enum": choices}}},
            "paths": {"/choices": {"post": {
                "requestBody": {"content": {"application/json": {"schema": schema}}},
                "responses": {"200": {"content": {"application/json": {"schema": schema}}}}
            }}}
        });
        let mut budget = ExpansionBudget::default();
        let started = std::time::Instant::now();
        let endpoints = parse_spec_value(&spec, false, &mut budget).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(budget.exhausted);
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].method, "POST");
        assert_eq!(endpoints[0].path, "/choices");
        // Each enum integer uses at most three digits and a comma. The twelve
        // schema wrappers, retained references, and endpoint metadata fit in 2 KiB.
        let max_bytes = 4 * ROOT_NODE_LIMIT + 2048;
        let bytes = serde_json::to_vec(&endpoints).unwrap().len();
        assert!(
            bytes <= max_bytes,
            "{bytes} serialized bytes exceed {max_bytes}"
        );
        let body = endpoints[0].request_body_schema.as_ref().unwrap();
        assert_eq!(body["allOf"][0]["type"], "integer");
        assert_eq!(body["allOf"][11], reference);
        fn nodes(value: &Value) -> usize {
            1 + match value {
                Value::Array(values) => values.iter().map(nodes).sum::<usize>(),
                Value::Object(fields) => fields.values().map(nodes).sum(),
                _ => 0,
            }
        }
        assert!(nodes(&serde_json::to_value(endpoints).unwrap()) <= ROOT_NODE_LIMIT);
    }

    #[test]
    fn cross_referenced_schemas_stop_at_the_root_budget() {
        use serde_json::{Map, json};
        // Every schema references every other schema. Expanding along each
        // simple reference path grows factorially, so twelve schemas never
        // finish without an allowance.
        const SCHEMAS: usize = 12;
        let schemas: Map<String, Value> = (0..SCHEMAS)
            .map(|i| {
                let properties: Map<String, Value> = (0..SCHEMAS)
                    .filter(|&k| k != i)
                    .map(|k| {
                        let target = format!("#/components/schemas/S{k}");
                        (format!("p{k}"), json!({ "$ref": target }))
                    })
                    .collect();
                (
                    format!("S{i}"),
                    json!({"type": "object", "properties": properties}),
                )
            })
            .collect();
        let schema = |i: usize| json!({ "$ref": format!("#/components/schemas/S{i}") });
        let spec = json!({
            "openapi": "3.1.0",
            "components": {"schemas": schemas},
            "paths": {"/graph": {"post": {
                "requestBody": {"content": {"application/json": {"schema": schema(0)}}},
                "responses": {"200": {"content": {"application/json": {"schema": schema(1)}}}}
            }}}
        });
        let mut budget = ExpansionBudget::default();
        let started = std::time::Instant::now();
        let endpoints = parse_spec_value(&spec, false, &mut budget).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        assert!(budget.exhausted);
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].path, "/graph");
        fn nodes(value: &Value) -> usize {
            1 + match value {
                Value::Array(values) => values.iter().map(nodes).sum::<usize>(),
                Value::Object(fields) => fields.values().map(nodes).sum(),
                _ => 0,
            }
        }
        let body = endpoints[0].request_body_schema.as_ref().unwrap();
        assert_eq!(body["type"], "object");
        assert!(nodes(body) <= ROOT_NODE_LIMIT);
        // Each resolved root stays within its allowance; the endpoint keeps at
        // most the request and response roots plus a little metadata.
        let total = nodes(&serde_json::to_value(&endpoints).unwrap());
        assert!(total <= 2 * ROOT_NODE_LIMIT + 256, "{total} nodes");
    }

    #[test]
    fn binary_response_checks_share_one_allowance_across_operations() {
        use serde_json::json;
        let success =
            json!({"200": {"content": {"application/json": {"schema": {"$ref": "#/binary"}}}}});
        let spec = json!({"openapi": "3.1.0", "binary": {"type": "string", "format": "binary"},
            "paths": {"/a": {"get": {"responses": success}}, "/b": {"get": {"responses": success}}}});
        let mut budget = ExpansionBudget {
            remaining: 8,
            ..Default::default()
        };
        let endpoints = parse_spec_value(&spec, false, &mut budget).unwrap();
        assert_eq!(endpoints.len(), 2);
        assert_eq!(endpoints[0].response.binary_artifact, Some(true));
        assert_eq!(endpoints[1].response.binary_artifact, Some(false));
        assert!(budget.exhausted);
    }

    #[test]
    fn successive_roots_share_the_parse_allowance() {
        use serde_json::json;
        let reference = json!({"$ref": "#/leaf", "description": "local"});
        let spec = json!({"leaf": {"type": "string"}});
        let mut budget = ExpansionBudget {
            remaining: 5,
            ..Default::default()
        };
        assert_eq!(
            budget.resolve(&spec, &reference, RefKind::Schema).unwrap(),
            json!({"type": "string", "description": "local"})
        );
        assert!(!budget.exhausted);
        for kind in [
            RefKind::Parameter,
            RefKind::RequestBody,
            RefKind::Response,
            RefKind::Schema,
        ] {
            assert_eq!(
                budget.resolve(&spec, &reference, kind),
                Some(reference.clone())
            );
            assert!(budget.exhausted);
        }
    }

    #[test]
    fn incomplete_parameter_enum_preserves_the_reference_and_execution_check() {
        use serde_json::json;
        let param = json!({"in": "query", "name": "color", "x-nyxid-mcp-enum": ["red"],
            "schema": {"$ref": "#/colors"}});
        let spec = json!({"openapi": "3.1.0", "colors": {"enum": ["red", "blue"]},
            "paths": {"/colors": {"get": {"parameters": [param]}}}});
        let mut budget = ExpansionBudget {
            remaining: 0,
            ..Default::default()
        };
        let endpoints = parse_spec_value(&spec, false, &mut budget).unwrap();
        let parsed = &endpoints[0].parameters.as_ref().unwrap()[0];
        assert_eq!(parsed, &param);
        assert!(mcp_enum_projection(parsed).is_err());
    }

    #[test]
    fn reference_depth_spans_the_response_and_its_schema() {
        use serde_json::json;
        let mut spec = json!({"response": {"schema": {"$ref": "#/schema0"}}});
        for i in 0..REF_DEPTH_LIMIT {
            spec[format!("schema{i}")] = json!({"$ref": format!("#/schema{}", i + 1)});
        }
        spec[format!("schema{REF_DEPTH_LIMIT}")] = json!({"format": "binary"});
        let mut budget = ExpansionBudget::default();
        let response = budget
            .resolve(&spec, &json!({"$ref": "#/response"}), RefKind::Response)
            .unwrap();
        assert!(budget.exhausted);
        assert_eq!(
            response["schema"]["$ref"],
            format!("#/schema{}", REF_DEPTH_LIMIT - 1)
        );
    }

    #[test]
    fn two_schema_cycle_keeps_the_repeated_reference() {
        use serde_json::json;
        let reference = json!({"$ref":"#/list"});
        let spec = json!({
            "list": {"items": {"$ref": "#/entry"}},
            "entry": {"properties": {"list": reference}}
        });
        let mut budget = ExpansionBudget::default();
        let list = budget.resolve(&spec, &reference, RefKind::Schema).unwrap();
        assert_eq!(list["items"]["properties"]["list"], reference);
        assert!(!budget.exhausted);
    }

    #[test]
    fn parses_openapi_success_response_media_and_binary_capability() {
        let spec = serde_json::json!({
            "openapi": "3.0.3",
            "paths": {
                "/files/{id}": {
                    "get": {
                        "operationId": "downloadFile",
                        "responses": {
                            "200": {
                                "description": "File",
                                "content": {
                                    "application/octet-stream": {
                                        "schema": {"type": "string", "format": "binary"}
                                    },
                                    "application/json": {
                                        "schema": {"type": "object"}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });

        let parsed = parse_openapi_spec_value(&spec).expect("valid spec");
        assert_eq!(
            parsed[0].response.content_types,
            vec!["application/json", "application/octet-stream"]
        );
        assert_eq!(parsed[0].response.binary_artifact, Some(true));
    }

    #[test]
    fn response_binary_capability_is_unknown_without_declared_media() {
        let spec = serde_json::json!({
            "openapi": "3.0.3",
            "paths": {
                "/health": {
                    "get": {
                        "responses": {"204": {"description": "No content"}}
                    }
                }
            }
        });

        let parsed = parse_openapi_spec_value(&spec).expect("valid spec");
        assert!(parsed[0].response.content_types.is_empty());
        assert_eq!(parsed[0].response.binary_artifact, None);
    }

    #[test]
    fn parses_swagger_produces_as_non_binary_response_contract() {
        let spec = serde_json::json!({
            "swagger": "2.0",
            "produces": ["application/json"],
            "paths": {
                "/items": {
                    "get": {
                        "responses": {
                            "200": {"description": "Items", "schema": {"type": "array"}}
                        }
                    }
                }
            }
        });

        let parsed = parse_openapi_spec_value(&spec).expect("valid spec");
        assert_eq!(parsed[0].response.content_types, vec!["application/json"]);
        assert_eq!(parsed[0].response.binary_artifact, Some(false));
    }

    #[test]
    fn sanitize_name_simple() {
        assert_eq!(sanitize_name("getUser"), "getuser");
    }

    #[test]
    fn sanitize_name_replaces_special_chars() {
        assert_eq!(sanitize_name("get-user-by-id"), "get_user_by_id");
    }

    #[test]
    fn sanitize_name_strips_leading_underscores() {
        assert_eq!(sanitize_name("__hidden"), "hidden");
    }

    #[test]
    fn sanitize_name_digit_prefix() {
        assert_eq!(sanitize_name("123action"), "op_123action");
    }

    #[test]
    fn sanitize_name_empty_after_clean() {
        assert_eq!(sanitize_name("___"), "unnamed_endpoint");
    }

    #[test]
    fn generate_name_basic() {
        assert_eq!(generate_name("get", "/users"), "get_users");
    }

    #[test]
    fn generate_name_with_path_params() {
        assert_eq!(generate_name("get", "/users/{id}"), "get_users_by_id");
    }

    #[test]
    fn generate_name_nested_path() {
        assert_eq!(
            generate_name("post", "/users/{userId}/posts"),
            "post_users_by_userid_posts"
        );
    }

    #[test]
    fn extract_name_with_operation_id() {
        let op = serde_json::json!({"operationId": "listUsers"});
        assert_eq!(extract_name(&op, "get", "/users"), "listusers");
    }

    #[test]
    fn extract_name_without_operation_id() {
        let op = serde_json::json!({"summary": "Get users"});
        assert_eq!(extract_name(&op, "get", "/users"), "get_users");
    }

    #[test]
    fn extract_description_from_summary() {
        let op = serde_json::json!({"summary": "List all users"});
        assert_eq!(extract_description(&op), Some("List all users".to_string()));
    }

    #[test]
    fn extract_description_from_description_field() {
        let op = serde_json::json!({"description": "Detailed description"});
        assert_eq!(
            extract_description(&op),
            Some("Detailed description".to_string())
        );
    }

    #[test]
    fn extract_description_combines_summary_and_description() {
        let op = serde_json::json!({"summary": "Short", "description": "Long"});
        assert_eq!(extract_description(&op), Some("Short\n\nLong".to_string()));
    }

    #[test]
    fn extract_description_none() {
        let op = serde_json::json!({});
        assert_eq!(extract_description(&op), None);
    }

    #[test]
    fn extract_parameters_merges_path_and_op_level() {
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "parameters": [{"name": "id", "in": "path"}],
                "get": {
                    "parameters": [{"name": "limit", "in": "query"}]
                }
            }))
            .unwrap();
        let operation = &path_obj["get"];
        let params = extract_parameters(operation, &path_obj);
        let arr = params.unwrap();
        let arr = arr.as_array().unwrap();
        assert_eq!(arr.len(), 2);
    }

    #[test]
    fn extract_parameters_none_when_empty() {
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({"get": {}})).unwrap();
        let operation = &path_obj["get"];
        let params = extract_parameters(operation, &path_obj);
        assert!(params.is_none());
    }

    #[test]
    fn extract_parameters_excludes_body_and_form_data_params() {
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "post": {
                    "parameters": [
                        {"in": "query", "name": "limit"},
                        {"in": "body", "name": "payload", "schema": {"type": "object"}},
                        {"in": "formData", "name": "file", "type": "file"},
                        {"in": "path", "name": "id", "required": true}
                    ]
                }
            }))
            .unwrap();
        let operation = &path_obj["post"];
        let params = extract_parameters(operation, &path_obj).unwrap();
        let arr = params.as_array().unwrap();

        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["name"], "limit");
        assert_eq!(arr[1]["name"], "id");
    }

    #[test]
    fn extract_parameters_resolves_refs_and_operation_overrides_path_level() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "components": {
                "parameters": {
                    "LimitPath": {
                        "name": "limit",
                        "in": "query",
                        "required": false,
                        "schema": { "type": "integer" }
                    },
                    "LimitOp": {
                        "name": "limit",
                        "in": "query",
                        "required": true,
                        "schema": { "$ref": "#/components/schemas/LimitType" }
                    }
                },
                "schemas": {
                    "LimitType": {
                        "type": "integer",
                        "format": "int32"
                    }
                }
            }
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "parameters": [
                    { "$ref": "#/components/parameters/LimitPath" }
                ],
                "get": {
                    "parameters": [
                        { "$ref": "#/components/parameters/LimitOp" }
                    ]
                }
            }))
            .unwrap();
        let operation = &path_obj["get"];
        let params = extract_parameters_with_spec(
            operation,
            &path_obj,
            &spec,
            &mut ExpansionBudget::default(),
        )
        .unwrap()
        .unwrap();
        let arr = params.as_array().unwrap();

        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["name"], "limit");
        assert_eq!(arr[0]["required"], true);
        assert_eq!(arr[0]["schema"]["type"], "integer");
        assert_eq!(arr[0]["schema"]["format"], "int32");
    }

    #[test]
    fn extract_parameters_treats_header_overrides_case_insensitively() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "components": {
                "parameters": {
                    "HeaderPath": {
                        "name": "X-Api-Version",
                        "in": "header",
                        "required": false,
                        "schema": { "type": "string" }
                    },
                    "HeaderOp": {
                        "name": "x-api-version",
                        "in": "header",
                        "required": true,
                        "schema": { "type": "string", "enum": ["2025-01-01"] }
                    }
                }
            }
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "parameters": [
                    { "$ref": "#/components/parameters/HeaderPath" }
                ],
                "get": {
                    "parameters": [
                        { "$ref": "#/components/parameters/HeaderOp" }
                    ]
                }
            }))
            .unwrap();
        let operation = &path_obj["get"];
        let params = extract_parameters_with_spec(
            operation,
            &path_obj,
            &spec,
            &mut ExpansionBudget::default(),
        )
        .unwrap()
        .unwrap();
        let arr = params.as_array().unwrap();

        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["name"], "x-api-version");
        assert_eq!(arr[0]["in"], "header");
        assert_eq!(arr[0]["required"], true);
        assert_eq!(arr[0]["schema"]["enum"], serde_json::json!(["2025-01-01"]));
    }

    #[test]
    fn extract_parameters_excludes_referenced_body_and_form_data_params() {
        let spec = serde_json::json!({
            "swagger": "2.0",
            "parameters": {
                "Limit": {
                    "name": "limit",
                    "in": "query",
                    "type": "integer"
                },
                "Payload": {
                    "name": "payload",
                    "in": "body",
                    "schema": { "type": "object" }
                },
                "Upload": {
                    "name": "file",
                    "in": "formData",
                    "type": "file"
                }
            }
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({
                "post": {
                    "parameters": [
                        { "$ref": "#/parameters/Limit" },
                        { "$ref": "#/parameters/Payload" },
                        { "$ref": "#/parameters/Upload" }
                    ]
                }
            }))
            .unwrap();
        let operation = &path_obj["post"];
        let params = extract_parameters_with_spec(
            operation,
            &path_obj,
            &spec,
            &mut ExpansionBudget::default(),
        )
        .unwrap()
        .unwrap();
        let arr = params.as_array().unwrap();

        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["name"], "limit");
    }

    #[test]
    fn extract_request_body_openapi3_found() {
        let op = serde_json::json!({
            "requestBody": {
                "content": {
                    "application/json": {
                        "schema": {"type": "object"}
                    }
                }
            }
        });
        let body = extract_request_body_openapi3(&op);
        assert_eq!(body.content_type.as_deref(), Some("application/json"));
        assert!(body.schema.is_some());
        assert!(!body.required);
        assert_eq!(body.schema.as_ref().unwrap()["type"], "object");
    }

    #[test]
    fn extract_request_body_openapi3_preserves_required_flag() {
        let op = serde_json::json!({
            "requestBody": {
                "required": true,
                "content": {
                    "application/json": {
                        "schema": {"type": "object"}
                    }
                }
            }
        });
        let body = extract_request_body_openapi3(&op);
        assert_eq!(body.content_type.as_deref(), Some("application/json"));
        assert!(body.required);
    }

    #[test]
    fn extract_request_body_openapi3_resolves_request_body_and_schema_refs() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "components": {
                "requestBodies": {
                    "SkillUpload": {
                        "required": true,
                        "content": {
                            "application/zip": {
                                "schema": {
                                    "$ref": "#/components/schemas/SkillArchive"
                                }
                            }
                        }
                    }
                },
                "schemas": {
                    "SkillArchive": {
                        "type": "string",
                        "format": "binary"
                    }
                }
            }
        });
        let op = serde_json::json!({
            "requestBody": {
                "$ref": "#/components/requestBodies/SkillUpload"
            }
        });

        let body =
            extract_request_body_openapi3_with_spec(&op, &spec, &mut ExpansionBudget::default())
                .unwrap();
        assert_eq!(body.content_type.as_deref(), Some("application/zip"));
        assert!(body.required);
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_openapi3_resolves_chained_request_body_refs() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "components": {
                "requestBodies": {
                    "SkillUploadAlias": {
                        "$ref": "#/components/requestBodies/SkillUpload"
                    },
                    "SkillUpload": {
                        "required": true,
                        "content": {
                            "application/zip": {
                                "schema": {
                                    "$ref": "#/components/schemas/SkillArchive"
                                }
                            }
                        }
                    }
                },
                "schemas": {
                    "SkillArchive": {
                        "type": "string",
                        "format": "binary"
                    }
                }
            }
        });
        let op = serde_json::json!({
            "requestBody": {
                "$ref": "#/components/requestBodies/SkillUploadAlias"
            }
        });

        let body =
            extract_request_body_openapi3_with_spec(&op, &spec, &mut ExpansionBudget::default())
                .unwrap();
        assert_eq!(body.content_type.as_deref(), Some("application/zip"));
        assert!(body.required);
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_openapi3_prefers_binary_schema_refs_over_json() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "components": {
                "schemas": {
                    "SkillArchive": {
                        "type": "string",
                        "format": "binary"
                    }
                }
            }
        });
        let op = serde_json::json!({
            "requestBody": {
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object"
                        }
                    },
                    "application/zip": {
                        "schema": {
                            "$ref": "#/components/schemas/SkillArchive"
                        }
                    }
                }
            }
        });

        let body =
            extract_request_body_openapi3_with_spec(&op, &spec, &mut ExpansionBudget::default())
                .unwrap();
        assert_eq!(body.content_type.as_deref(), Some("application/zip"));
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_openapi3_uses_non_json_content_when_json_absent() {
        let op = serde_json::json!({
            "requestBody": {
                "content": {
                    "application/zip": {
                        "schema": {
                            "type": "string",
                            "format": "binary"
                        }
                    }
                }
            }
        });
        let body = extract_request_body_openapi3(&op);
        assert_eq!(body.content_type.as_deref(), Some("application/zip"));
        assert!(body.schema.is_some());
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_openapi3_keeps_content_type_without_schema() {
        let op = serde_json::json!({
            "requestBody": {
                "content": {
                    "application/zip": {}
                }
            }
        });
        let body = extract_request_body_openapi3(&op);
        assert_eq!(body.content_type.as_deref(), Some("application/zip"));
        assert!(body.schema.is_none());
    }

    #[test]
    fn extract_request_body_openapi3_prefers_binary_media_over_json() {
        let op = serde_json::json!({
            "requestBody": {
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object"
                        }
                    },
                    "application/zip": {
                        "schema": {
                            "type": "string",
                            "format": "binary"
                        }
                    }
                }
            }
        });
        let body = extract_request_body_openapi3(&op);
        assert_eq!(body.content_type.as_deref(), Some("application/zip"));
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_openapi3_prefers_unknown_application_binary_media_over_json() {
        let op = serde_json::json!({
            "requestBody": {
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object"
                        }
                    },
                    "application/x-tar": {}
                }
            }
        });
        let body = extract_request_body_openapi3(&op);
        assert_eq!(body.content_type.as_deref(), Some("application/x-tar"));
        assert!(body.schema.is_none());
    }

    #[test]
    fn extract_request_body_openapi3_prefers_concrete_binary_media_over_wildcard() {
        let op = serde_json::json!({
            "requestBody": {
                "content": {
                    "*/*": {
                        "schema": {
                            "type": "string",
                            "format": "binary"
                        }
                    },
                    "application/zip": {
                        "schema": {
                            "type": "string",
                            "format": "binary"
                        }
                    }
                }
            }
        });
        let body = extract_request_body_openapi3(&op);
        assert_eq!(body.content_type.as_deref(), Some("application/zip"));
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_openapi3_prefers_multipart_binary_file_uploads_over_json() {
        let op = serde_json::json!({
            "requestBody": {
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object"
                        }
                    },
                    "multipart/form-data": {
                        "schema": {
                            "type": "object",
                            "properties": {
                                "file": {
                                    "type": "string",
                                    "format": "binary"
                                }
                            }
                        }
                    }
                }
            }
        });
        let body = extract_request_body_openapi3(&op);
        assert_eq!(body.content_type.as_deref(), Some("multipart/form-data"));
        assert_eq!(
            body.schema.unwrap()["properties"]["file"]["format"],
            "binary"
        );
    }

    #[test]
    fn extract_request_body_openapi3_prefers_multipart_binary_additional_properties_over_json() {
        let op = serde_json::json!({
            "requestBody": {
                "content": {
                    "application/json": {
                        "schema": {
                            "type": "object"
                        }
                    },
                    "multipart/form-data": {
                        "schema": {
                            "type": "object",
                            "additionalProperties": {
                                "type": "string",
                                "format": "binary"
                            }
                        }
                    }
                }
            }
        });
        let body = extract_request_body_openapi3(&op);
        assert_eq!(body.content_type.as_deref(), Some("multipart/form-data"));
        assert_eq!(
            body.schema.unwrap()["additionalProperties"]["format"],
            "binary"
        );
    }

    #[test]
    fn extract_request_body_openapi3_missing() {
        let op = serde_json::json!({});
        let body = extract_request_body_openapi3(&op);
        assert!(body.content_type.is_none());
        assert!(body.schema.is_none());
    }

    #[test]
    fn extract_request_body_swagger2_from_body_param() {
        let op = serde_json::json!({
            "parameters": [
                {"in": "body", "schema": {"type": "object"}},
                {"in": "query", "name": "limit"}
            ]
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let spec = serde_json::json!({
            "consumes": ["application/json"]
        });
        let body =
            extract_request_body_swagger2(&op, &path_obj, &spec, &mut ExpansionBudget::default());
        assert_eq!(body.content_type.as_deref(), Some("application/json"));
        assert!(body.schema.is_some());
        assert!(!body.required);
        assert_eq!(body.schema.as_ref().unwrap()["type"], "object");
    }

    #[test]
    fn extract_request_body_swagger2_prefers_operation_consumes() {
        let op = serde_json::json!({
            "consumes": ["application/zip"],
            "parameters": [
                {"in": "body", "schema": {"type": "string", "format": "binary"}}
            ]
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let spec = serde_json::json!({
            "consumes": ["application/json"]
        });
        let body =
            extract_request_body_swagger2(&op, &path_obj, &spec, &mut ExpansionBudget::default());
        assert_eq!(body.content_type.as_deref(), Some("application/zip"));
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_swagger2_prefers_binary_consumes_for_binary_schema() {
        let op = serde_json::json!({
            "consumes": ["application/json", "application/octet-stream"],
            "parameters": [
                {"in": "body", "schema": {"type": "string", "format": "binary"}}
            ]
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let spec = serde_json::json!({});
        let body =
            extract_request_body_swagger2(&op, &path_obj, &spec, &mut ExpansionBudget::default());
        assert_eq!(
            body.content_type.as_deref(),
            Some("application/octet-stream")
        );
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_swagger2_resolves_binary_schema_refs_before_selecting_consumes() {
        let op = serde_json::json!({
            "parameters": [
                {"in": "body", "schema": {"$ref": "#/definitions/SkillArchive"}}
            ]
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let spec = serde_json::json!({
            "consumes": ["application/json", "application/octet-stream"],
            "definitions": {
                "SkillArchive": {
                    "type": "string",
                    "format": "binary"
                }
            }
        });
        let body =
            extract_request_body_swagger2(&op, &path_obj, &spec, &mut ExpansionBudget::default());
        assert_eq!(
            body.content_type.as_deref(),
            Some("application/octet-stream")
        );
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_swagger2_resolves_referenced_body_parameters() {
        let op = serde_json::json!({
            "parameters": [
                { "$ref": "#/parameters/UploadBody" }
            ]
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let spec = serde_json::json!({
            "consumes": ["application/json", "application/octet-stream"],
            "parameters": {
                "UploadBody": {
                    "name": "archive",
                    "in": "body",
                    "required": true,
                    "schema": { "$ref": "#/definitions/SkillArchive" }
                }
            },
            "definitions": {
                "SkillArchive": {
                    "type": "string",
                    "format": "binary"
                }
            }
        });
        let body =
            extract_request_body_swagger2(&op, &path_obj, &spec, &mut ExpansionBudget::default());
        assert_eq!(
            body.content_type.as_deref(),
            Some("application/octet-stream")
        );
        assert!(body.required);
        assert_eq!(body.schema.unwrap()["format"], "binary");
    }

    #[test]
    fn extract_request_body_swagger2_detects_referenced_file_form_data_uploads() {
        let op = serde_json::json!({
            "consumes": ["application/json", "multipart/form-data"],
            "parameters": [
                { "$ref": "#/parameters/UploadFile" }
            ]
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let spec = serde_json::json!({
            "parameters": {
                "UploadFile": {
                    "name": "file",
                    "in": "formData",
                    "type": "file",
                    "required": true
                }
            }
        });
        let body =
            extract_request_body_swagger2(&op, &path_obj, &spec, &mut ExpansionBudget::default());
        assert_eq!(body.content_type.as_deref(), Some("multipart/form-data"));
        assert!(body.schema.is_none());
        assert!(body.required);
    }

    #[test]
    fn extract_request_body_swagger2_detects_file_form_data_uploads() {
        let op = serde_json::json!({
            "consumes": ["application/json", "multipart/form-data"],
            "parameters": [
                {"in": "formData", "name": "file", "type": "file", "required": true}
            ]
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let spec = serde_json::json!({});
        let body =
            extract_request_body_swagger2(&op, &path_obj, &spec, &mut ExpansionBudget::default());
        assert_eq!(body.content_type.as_deref(), Some("multipart/form-data"));
        assert!(body.schema.is_none());
        assert!(body.required);
    }

    #[test]
    fn extract_request_body_swagger2_detects_urlencoded_form_data() {
        let op = serde_json::json!({
            "consumes": ["application/json", "application/x-www-form-urlencoded"],
            "parameters": [
                {"in": "formData", "name": "message", "type": "string", "required": true}
            ]
        });
        let path_obj: serde_json::Map<String, serde_json::Value> =
            serde_json::from_value(serde_json::json!({})).unwrap();
        let spec = serde_json::json!({});
        let body =
            extract_request_body_swagger2(&op, &path_obj, &spec, &mut ExpansionBudget::default());
        assert_eq!(
            body.content_type.as_deref(),
            Some("application/x-www-form-urlencoded")
        );
        assert!(body.schema.is_none());
        assert!(body.required);
    }

    // ---- is_concrete_content_type ----

    #[test]
    fn is_concrete_content_type_rejects_wildcard() {
        assert!(!is_concrete_content_type("*/*"));
    }

    #[test]
    fn is_concrete_content_type_rejects_empty() {
        assert!(!is_concrete_content_type(""));
    }

    #[test]
    fn is_concrete_content_type_accepts_json() {
        assert!(is_concrete_content_type("application/json"));
    }

    #[test]
    fn is_concrete_content_type_accepts_with_params() {
        assert!(is_concrete_content_type("application/json; charset=utf-8"));
    }

    #[test]
    fn is_concrete_content_type_accepts_octet_stream() {
        assert!(is_concrete_content_type("application/octet-stream"));
    }

    #[test]
    fn is_concrete_content_type_accepts_multipart() {
        assert!(is_concrete_content_type("multipart/form-data"));
    }

    // ---- is_binary_media ----

    #[test]
    fn is_binary_media_by_content_type() {
        let media = serde_json::json!({});
        assert!(is_binary_media("application/octet-stream", &media));
        assert!(is_binary_media("image/png", &media));
    }

    #[test]
    fn is_binary_media_by_schema_format() {
        let media = serde_json::json!({
            "schema": { "type": "string", "format": "binary" }
        });
        assert!(is_binary_media("application/json", &media));
    }

    #[test]
    fn is_binary_media_false_for_json_object() {
        let media = serde_json::json!({
            "schema": { "type": "object" }
        });
        assert!(!is_binary_media("application/json", &media));
    }

    #[test]
    fn binary_response_media_uses_referenced_schema_format() {
        use serde_json::json;
        let schema = json!({"$ref": "#/binary"});
        for (version, response) in [
            (
                "openapi",
                json!({"content": {"application/json": {"schema": schema}}}),
            ),
            ("swagger", json!({"schema": schema})),
        ] {
            let spec = json!({(version): if version == "openapi" { "3.1.0" } else { "2.0" },
                "binary": {"type": "string", "format": "binary"},
                "file": response, "produces": ["application/json"],
                "paths": {"/file": {"get": {"responses": {"200": {"$ref": "#/file"}}}}}});
            let endpoints = parse_openapi_spec_value(&spec).unwrap();
            assert_eq!(
                endpoints[0].response.binary_artifact,
                Some(true),
                "{version}"
            );
        }
    }

    // ---- is_upload_media ----

    #[test]
    fn is_upload_media_detects_binary_content_type() {
        let media = serde_json::json!({});
        assert!(is_upload_media("application/octet-stream", &media));
    }

    #[test]
    fn is_upload_media_detects_multipart_with_binary_field() {
        let media = serde_json::json!({
            "schema": {
                "type": "object",
                "properties": {
                    "file": { "type": "string", "format": "binary" }
                }
            }
        });
        assert!(is_upload_media("multipart/form-data", &media));
    }

    #[test]
    fn is_upload_media_false_for_multipart_without_binary() {
        let media = serde_json::json!({
            "schema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string" }
                }
            }
        });
        assert!(!is_upload_media("multipart/form-data", &media));
    }

    // ---- normalize_parameter_name ----

    #[test]
    fn normalize_parameter_name_lowercases_headers() {
        assert_eq!(normalize_parameter_name("header", "X-Api-Key"), "x-api-key");
    }

    #[test]
    fn normalize_parameter_name_trims_header_whitespace() {
        assert_eq!(
            normalize_parameter_name("header", "  X-Api-Key  "),
            "x-api-key"
        );
    }

    #[test]
    fn normalize_parameter_name_preserves_query_case() {
        assert_eq!(normalize_parameter_name("query", "pageSize"), "pageSize");
    }

    #[test]
    fn normalize_parameter_name_preserves_path_case() {
        assert_eq!(normalize_parameter_name("path", "userId"), "userId");
    }

    // ---- parameter_identity ----

    #[test]
    fn parameter_identity_extracts_name_and_location() {
        let param = serde_json::json!({"name": "limit", "in": "query"});
        let identity = parameter_identity(&param);
        assert_eq!(identity, Some(("limit".to_string(), "query".to_string())));
    }

    #[test]
    fn parameter_identity_normalizes_header_name() {
        let param = serde_json::json!({"name": "X-Request-Id", "in": "header"});
        let identity = parameter_identity(&param);
        assert_eq!(
            identity,
            Some(("x-request-id".to_string(), "header".to_string()))
        );
    }

    #[test]
    fn parameter_identity_returns_none_without_name() {
        let param = serde_json::json!({"in": "query"});
        assert!(parameter_identity(&param).is_none());
    }

    #[test]
    fn parameter_identity_returns_none_without_in() {
        let param = serde_json::json!({"name": "limit"});
        assert!(parameter_identity(&param).is_none());
    }

    // ---- should_include_parameter ----

    #[test]
    fn should_include_parameter_accepts_valid_locations() {
        for location in ["path", "query", "header", "cookie"] {
            let param = serde_json::json!({"name": "test", "in": location});
            assert!(
                should_include_parameter(&param),
                "should include parameter in '{location}'"
            );
        }
    }

    #[test]
    fn should_include_parameter_rejects_body_and_form_data() {
        for location in ["body", "formData"] {
            let param = serde_json::json!({"name": "test", "in": location});
            assert!(
                !should_include_parameter(&param),
                "should not include parameter in '{location}'"
            );
        }
    }

    #[test]
    fn should_include_parameter_rejects_empty_name() {
        let param = serde_json::json!({"name": "", "in": "query"});
        assert!(!should_include_parameter(&param));
    }

    #[test]
    fn should_include_parameter_rejects_missing_name() {
        let param = serde_json::json!({"in": "query"});
        assert!(!should_include_parameter(&param));
    }

    #[test]
    fn should_include_parameter_rejects_missing_in() {
        let param = serde_json::json!({"name": "limit"});
        assert!(!should_include_parameter(&param));
    }

    // ---- resolve_local_ref ----

    #[test]
    fn resolve_local_ref_follows_json_pointer() {
        let root = serde_json::json!({
            "components": {
                "schemas": {
                    "User": { "type": "object" }
                }
            }
        });
        let ref_value = serde_json::json!({"$ref": "#/components/schemas/User"});
        let resolved = resolve_local_ref(&root, &ref_value);
        assert_eq!(resolved.unwrap()["type"], "object");
    }

    #[test]
    fn resolve_local_ref_returns_none_for_missing_target() {
        let root = serde_json::json!({});
        let ref_value = serde_json::json!({"$ref": "#/components/schemas/Missing"});
        assert!(resolve_local_ref(&root, &ref_value).is_none());
    }

    #[test]
    fn resolve_local_ref_returns_none_for_non_local_ref() {
        let root = serde_json::json!({});
        let ref_value = serde_json::json!({"$ref": "https://example.com/schema.json"});
        assert!(resolve_local_ref(&root, &ref_value).is_none());
    }

    #[test]
    fn resolve_local_ref_returns_none_without_ref_key() {
        let root = serde_json::json!({});
        let value = serde_json::json!({"type": "object"});
        assert!(resolve_local_ref(&root, &value).is_none());
    }

    // ---- resolve_schema_refs ----

    #[test]
    fn resolve_schema_refs_expands_nested_properties() {
        let root = serde_json::json!({
            "components": {
                "schemas": {
                    "Address": {
                        "type": "object",
                        "properties": {
                            "street": { "type": "string" }
                        }
                    }
                }
            }
        });
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "address": { "$ref": "#/components/schemas/Address" }
            }
        });
        let resolved = ExpansionBudget::default()
            .resolve(&root, &schema, RefKind::Schema)
            .unwrap();
        assert_eq!(
            resolved["properties"]["address"]["properties"]["street"]["type"],
            "string"
        );
    }

    #[test]
    fn resolve_schema_refs_handles_array_items() {
        let root = serde_json::json!({
            "components": {
                "schemas": {
                    "Item": { "type": "string" }
                }
            }
        });
        let schema = serde_json::json!({
            "type": "array",
            "items": { "$ref": "#/components/schemas/Item" }
        });
        let resolved = ExpansionBudget::default()
            .resolve(&root, &schema, RefKind::Schema)
            .unwrap();
        assert_eq!(resolved["items"]["type"], "string");
    }

    #[test]
    fn resolve_schema_refs_handles_all_of() {
        let root = serde_json::json!({
            "components": {
                "schemas": {
                    "Base": { "type": "object", "properties": { "id": { "type": "string" } } }
                }
            }
        });
        let schema = serde_json::json!({
            "allOf": [
                { "$ref": "#/components/schemas/Base" },
                { "properties": { "name": { "type": "string" } } }
            ]
        });
        let resolved = ExpansionBudget::default()
            .resolve(&root, &schema, RefKind::Schema)
            .unwrap();
        let all_of = resolved["allOf"].as_array().unwrap();
        assert_eq!(all_of[0]["properties"]["id"]["type"], "string");
    }

    #[test]
    fn resolve_schema_refs_handles_circular_refs() {
        let root = serde_json::json!({
            "components": {
                "schemas": {
                    "Node": {
                        "type": "object",
                        "properties": {
                            "children": {
                                "type": "array",
                                "items": { "$ref": "#/components/schemas/Node" }
                            }
                        }
                    }
                }
            }
        });
        let schema = serde_json::json!({"$ref": "#/components/schemas/Node"});
        let resolved = ExpansionBudget::default()
            .resolve(&root, &schema, RefKind::Schema)
            .unwrap();
        assert_eq!(resolved["properties"]["children"]["items"], schema);
    }

    #[test]
    fn resolve_schema_refs_expands_additional_properties() {
        let root = serde_json::json!({
            "components": {
                "schemas": {
                    "Value": { "type": "string" }
                }
            }
        });
        let schema = serde_json::json!({
            "type": "object",
            "additionalProperties": { "$ref": "#/components/schemas/Value" }
        });
        let resolved = ExpansionBudget::default()
            .resolve(&root, &schema, RefKind::Schema)
            .unwrap();
        assert_eq!(resolved["additionalProperties"]["type"], "string");
    }

    // ---- default_swagger2_form_content_type ----

    #[test]
    fn default_swagger2_form_content_type_file_upload() {
        assert_eq!(
            default_swagger2_form_content_type(Swagger2FormBodyKind::FileUpload),
            "multipart/form-data"
        );
    }

    #[test]
    fn default_swagger2_form_content_type_form_fields() {
        assert_eq!(
            default_swagger2_form_content_type(Swagger2FormBodyKind::FormFields),
            "application/x-www-form-urlencoded"
        );
    }

    // ---- select_swagger2_form_content_type ----

    #[test]
    fn select_swagger2_form_content_type_file_upload_finds_multipart() {
        let types = vec![
            serde_json::json!("application/json"),
            serde_json::json!("multipart/form-data"),
        ];
        let result = select_swagger2_form_content_type(&types, Swagger2FormBodyKind::FileUpload);
        assert_eq!(result.as_deref(), Some("multipart/form-data"));
    }

    #[test]
    fn select_swagger2_form_content_type_form_fields_prefers_urlencoded() {
        let types = vec![
            serde_json::json!("multipart/form-data"),
            serde_json::json!("application/x-www-form-urlencoded"),
        ];
        let result = select_swagger2_form_content_type(&types, Swagger2FormBodyKind::FormFields);
        assert_eq!(result.as_deref(), Some("application/x-www-form-urlencoded"));
    }

    #[test]
    fn select_swagger2_form_content_type_form_fields_falls_back_to_multipart() {
        let types = vec![
            serde_json::json!("application/json"),
            serde_json::json!("multipart/form-data"),
        ];
        let result = select_swagger2_form_content_type(&types, Swagger2FormBodyKind::FormFields);
        assert_eq!(result.as_deref(), Some("multipart/form-data"));
    }

    #[test]
    fn select_swagger2_form_content_type_returns_none_when_no_match() {
        let types = vec![serde_json::json!("application/json")];
        let result = select_swagger2_form_content_type(&types, Swagger2FormBodyKind::FileUpload);
        assert!(result.is_none());
    }

    // ---- select_swagger2_content_type ----

    #[test]
    fn select_swagger2_content_type_prefers_binary_for_binary_schema() {
        let value = serde_json::json!(["application/json", "application/octet-stream"]);
        let result = select_swagger2_content_type(&value, true, None);
        assert_eq!(result.as_deref(), Some("application/octet-stream"));
    }

    #[test]
    fn select_swagger2_content_type_returns_first_when_not_binary() {
        let value = serde_json::json!(["application/json", "text/plain"]);
        let result = select_swagger2_content_type(&value, false, None);
        assert_eq!(result.as_deref(), Some("application/json"));
    }

    #[test]
    fn select_swagger2_content_type_returns_none_for_non_array() {
        let value = serde_json::json!("application/json");
        let result = select_swagger2_content_type(&value, false, None);
        assert!(result.is_none());
    }

    #[test]
    fn select_swagger2_content_type_form_data_takes_priority() {
        let value = serde_json::json!([
            "application/json",
            "multipart/form-data",
            "application/octet-stream"
        ]);
        let result =
            select_swagger2_content_type(&value, true, Some(Swagger2FormBodyKind::FileUpload));
        assert_eq!(result.as_deref(), Some("multipart/form-data"));
    }

    // ---- parse_openapi_spec_value ----

    #[test]
    fn catalog_spec_path_segments_trust_boundary_and_allow_reserved() {
        let spec = serde_json::json!({
            "openapi":"3.1.0",
            "x-parameters":{"file":{"name":"location", "in":"path", "required":true,
                "x-nyxid-path-segments":true, "schema":{"type":"string"}}},
            "paths":{"/files/{location}":{"parameters":[{"$ref":"#/x-parameters/file"}],
                "get":{"operationId":"read"}}}
        });
        let parameter =
            |endpoints: Vec<ParsedEndpoint>| endpoints[0].parameters.as_ref().unwrap()[0].clone();
        let remote = parameter(parse_openapi_spec_value(&spec).unwrap());
        assert!(remote.get("x-nyxid-path-segments").is_none());
        assert_eq!(
            super::super::operation_path::encode_parameter(&remote, "a/b").unwrap(),
            "a%2Fb"
        );
        let hosted = parameter(parse_hosted_openapi_spec_value(&spec).unwrap());
        assert_eq!(
            super::super::operation_path::encode_parameter(&hosted, "a/b").unwrap(),
            "a/b"
        );
        let mut standard = spec.clone();
        standard["x-parameters"]["file"]["allowReserved"] = serde_json::json!(true);
        let remote = parameter(parse_openapi_spec_value(&standard).unwrap());
        assert!(remote.get("x-nyxid-path-segments").is_none());
        assert_eq!(
            super::super::operation_path::encode_parameter(&remote, "a/b").unwrap(),
            "a/b"
        );
        // A different document at a hosted-looking URL (for example an
        // instance-mounted spec) keeps its own operations, and its NyxID
        // extensions are never honoured.
        let lookalike = parse_openapi_spec_for_url(
            &spec,
            "https://untrusted.example/api/v1/catalog-specs/github/openapi.json",
        )
        .unwrap();
        assert!(lookalike.iter().any(|op| op.name == "read"));
        assert!(!lookalike.iter().any(|op| op.name == "get_file_contents"));
        assert_eq!(
            super::super::operation_path::encode_parameter(&parameter(lookalike), "a/b").unwrap(),
            "a%2Fb"
        );
        // Only the exact compiled overlay at its hosted path carries them.
        let compiled = super::super::catalog_spec_registry::spec_for_key("github").unwrap();
        let exact = parse_openapi_spec_for_url(
            &compiled,
            "https://untrusted.example/api/v1/catalog-specs/github/openapi.json",
        )
        .unwrap();
        let contents = exact
            .into_iter()
            .find(|op| op.name == "get_file_contents")
            .unwrap();
        let path = contents
            .parameters
            .as_ref()
            .and_then(|parameters| parameters.as_array())
            .unwrap()
            .iter()
            .find(|p| p["name"] == "path")
            .unwrap()
            .clone();
        assert_eq!(
            super::super::operation_path::encode_parameter(&path, "backend/src").unwrap(),
            "backend/src"
        );
    }

    #[test]
    fn parse_openapi_spec_value_rejects_non_spec_document() {
        let spec = serde_json::json!({"foo": "bar"});
        let result = parse_openapi_spec_value(&spec);
        assert!(result.is_err());
    }

    #[test]
    fn parse_openapi_spec_value_rejects_missing_paths() {
        let spec = serde_json::json!({"openapi": "3.0.0"});
        let result = parse_openapi_spec_value(&spec);
        assert!(result.is_err());
    }

    #[test]
    fn parse_openapi_spec_value_parses_minimal_openapi3() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "paths": {
                "/users": {
                    "get": {
                        "operationId": "listUsers",
                        "responses": { "200": {} }
                    }
                }
            }
        });
        let endpoints = parse_openapi_spec_value(&spec).unwrap();
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].name, "listusers");
        assert_eq!(endpoints[0].method, "GET");
        assert_eq!(endpoints[0].path, "/users");
    }

    #[test]
    fn parse_openapi_spec_value_parses_swagger2() {
        let spec = serde_json::json!({
            "swagger": "2.0",
            "paths": {
                "/items": {
                    "post": {
                        "summary": "Create item",
                        "parameters": [
                            {"in": "body", "name": "item", "schema": {"type": "object"}}
                        ]
                    }
                }
            }
        });
        let endpoints = parse_openapi_spec_value(&spec).unwrap();
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].method, "POST");
    }

    #[test]
    fn durable_risk_remains_unclassified_without_explicit_tool_metadata() {
        let spec = serde_json::json!({
            "openapi": "3.1.0",
            "paths": {
                "/items": {
                    "post": {
                        "operationId": "createItem",
                        "responses": { "200": {} }
                    }
                }
            }
        });
        let endpoints = parse_openapi_spec_value(&spec).unwrap();
        assert_eq!(endpoints[0].risk, None);
        assert!(!endpoints[0].supports_idempotency_key);
    }

    #[test]
    fn durable_metadata_uses_explicit_write_and_idempotency_contracts() {
        let spec = serde_json::json!({
            "openapi": "3.1.0",
            "paths": {
                "/items": {
                    "post": {
                        "operationId": "createItem",
                        "x-aevatar-tool": { "readOnly": false },
                        "parameters": [
                            {"name": "Idempotency-Key", "in": "header", "schema": {"type": "string"}}
                        ],
                        "responses": { "200": {} }
                    }
                }
            }
        });
        let endpoints = parse_openapi_spec_value(&spec).unwrap();
        assert_eq!(endpoints[0].risk, Some(EndpointRisk::Write));
        assert!(endpoints[0].supports_idempotency_key);
    }

    #[test]
    fn operations_carry_their_destructive_marker() {
        let spec = serde_json::json!({
            "openapi": "3.1.0",
            "paths": {
                "/items/{id}": {
                    "patch": {
                        "operationId": "updateItem",
                        "x-aevatar-tool": { "readOnly": false, "destructive": true },
                        "responses": { "200": {} }
                    },
                    "get": { "operationId": "getItem", "responses": { "200": {} } }
                },
                "/items/{id}/edit": {
                    "post": {
                        "operationId": "editItem",
                        "x-nyxid-changes-existing": true,
                        "responses": { "200": {} }
                    }
                }
            }
        });
        let endpoints = parse_openapi_spec_value(&spec).unwrap();
        let destructive = |name: &str| {
            endpoints
                .iter()
                .find(|endpoint| endpoint.name == name)
                .unwrap()
                .destructive
        };
        let changes = |name: &str| {
            endpoints
                .iter()
                .find(|endpoint| endpoint.name == name)
                .unwrap()
                .changes_existing
        };
        assert!(destructive("updateitem"));
        assert!(!destructive("getitem"));
        assert_eq!(changes("edititem"), Some(true));
        assert_eq!(changes("getitem"), None);
    }

    // ---- extract_swagger2_consumes ----

    #[test]
    fn extract_swagger2_consumes_falls_back_to_octet_stream_for_binary_schema() {
        let op = serde_json::json!({});
        let spec = serde_json::json!({});
        let schema = serde_json::json!({"type": "string", "format": "binary"});
        let result = extract_swagger2_consumes(&op, &spec, Some(&schema), None);
        assert_eq!(result.as_deref(), Some("application/octet-stream"));
    }

    #[test]
    fn extract_swagger2_consumes_falls_back_to_form_default_without_consumes() {
        let op = serde_json::json!({});
        let spec = serde_json::json!({});
        let result =
            extract_swagger2_consumes(&op, &spec, None, Some(Swagger2FormBodyKind::FileUpload));
        assert_eq!(result.as_deref(), Some("multipart/form-data"));
    }

    #[test]
    fn extract_swagger2_consumes_returns_none_without_schema_or_form() {
        let op = serde_json::json!({});
        let spec = serde_json::json!({});
        let result = extract_swagger2_consumes(&op, &spec, None, None);
        assert!(result.is_none());
    }

    // ---- merge_parameter ----

    #[test]
    fn merge_parameter_replaces_by_identity() {
        let mut params =
            vec![serde_json::json!({"name": "limit", "in": "query", "required": false})];
        let new_param = serde_json::json!({"name": "limit", "in": "query", "required": true});
        merge_parameter(&mut params, new_param);
        assert_eq!(params.len(), 1);
        assert_eq!(params[0]["required"], true);
    }

    #[test]
    fn merge_parameter_appends_different_params() {
        let mut params = vec![serde_json::json!({"name": "limit", "in": "query"})];
        let new_param = serde_json::json!({"name": "offset", "in": "query"});
        merge_parameter(&mut params, new_param);
        assert_eq!(params.len(), 2);
    }
}

#[cfg(test)]
mod mcp_projection_tests {
    use super::*;
    use serde_json::{Value, json};

    fn spec() -> Value {
        json!({"openapi":"3.1.0", "paths":{"/files/{id}":{"post":{
            "parameters":[{"name":"uploadType", "in":"query", "schema":{"type":"string", "enum":["media","multipart"]}, "x-nyxid-mcp-enum":["media"]}],
            "requestBody":{"x-nyxid-mcp-media":"application/octet-stream", "required":true,
                "content":{"application/json":{"schema":{"type":"object"}}, "application/octet-stream":{"schema":{"type":"string"}}, "multipart/related":{"schema":{"type":"string"}}}}
        }}}})
    }

    #[test]
    fn mcp_projection_preserves_full_http_spec_and_marker_free_behavior() {
        let full = spec();
        let copy = full.clone();
        let projected = parse_openapi_spec_value(&full).unwrap().remove(0);
        assert_eq!(full, copy);
        assert_eq!(
            projected.parameters.as_ref().unwrap()[0]["schema"]["enum"],
            json!(["media"])
        );
        assert_eq!(
            projected.parameters.unwrap()[0]["x-nyxid-mcp-enum"],
            json!(["media"])
        );
        assert_eq!(
            projected.request_content_type.as_deref(),
            Some("application/octet-stream")
        );
        let mut unmarked = full;
        let op = &mut unmarked["paths"]["/files/{id}"]["post"];
        op["parameters"][0]
            .as_object_mut()
            .unwrap()
            .remove("x-nyxid-mcp-enum");
        op["requestBody"]
            .as_object_mut()
            .unwrap()
            .remove("x-nyxid-mcp-media");
        let parsed = parse_openapi_spec_value(&unmarked).unwrap().remove(0);
        assert_eq!(
            parsed.parameters.unwrap()[0]["schema"]["enum"],
            json!(["media", "multipart"])
        );
        assert_eq!(
            parsed.request_content_type.as_deref(),
            Some("application/octet-stream")
        );
    }

    #[test]
    fn mcp_projection_rejects_invalid_markers_locations_and_defaults() {
        for marker in [
            json!([]),
            json!("media"),
            Value::Null,
            json!(["resumable"]),
            json!([{}]),
        ] {
            let mut doc = spec();
            doc["paths"]["/files/{id}"]["post"]["parameters"][0]["x-nyxid-mcp-enum"] = marker;
            assert!(parse_openapi_spec_value(&doc).is_err());
        }
        for location in ["header", "cookie", "body", "formData", "invalid", ""] {
            let mut doc = spec();
            doc["paths"]["/files/{id}"]["post"]["parameters"][0]["in"] = json!(location);
            assert!(parse_openapi_spec_value(&doc).is_err(), "{location}");
        }
        for pointer in [
            "/paths/~1files~1{id}/post/parameters/0/schema/enum",
            "/paths/~1files~1{id}/post/parameters/0/name",
        ] {
            let mut doc = spec();
            *doc.pointer_mut(pointer).unwrap() = Value::Null;
            assert!(parse_openapi_spec_value(&doc).is_err());
        }
        for marker in [json!("absent"), Value::Null, json!([])] {
            let mut doc = spec();
            doc["paths"]["/files/{id}"]["post"]["requestBody"]["x-nyxid-mcp-media"] = marker;
            assert!(parse_openapi_spec_value(&doc).is_err());
        }
        for (pointer, key, marker) in [
            (
                "/paths/~1files~1{id}/post/parameters/0/schema",
                "x-nyxid-mcp-enum",
                json!(["media"]),
            ),
            (
                "/paths/~1files~1{id}/post/requestBody/content/application~1octet-stream/schema",
                "x-nyxid-mcp-media",
                json!("application/octet-stream"),
            ),
            (
                "/paths/~1files~1{id}/post",
                "x-nyxid-mcp-enum",
                json!(["media"]),
            ),
        ] {
            let mut doc = spec();
            doc.pointer_mut(pointer).unwrap()[key] = marker;
            assert!(parse_openapi_spec_value(&doc).is_err());
        }
        let mut doc = spec();
        doc["paths"]["/files/{id}"]["post"]["parameters"][0]["schema"]["default"] =
            json!("multipart");
        assert!(parse_openapi_spec_value(&doc).is_err());
        doc["paths"]["/files/{id}"]["post"]["parameters"][0]["schema"]["default"] = json!("media");
        assert!(parse_openapi_spec_value(&doc).is_ok());
    }

    #[test]
    fn mcp_projection_preserves_marker_named_data_fields_but_rejects_schema_markers() {
        let mut doc = json!({"openapi":"3.1.0","paths":{"/data":{"post":{
            "requestBody":{"content":{"application/json":{"schema":{"type":"object","properties":{
                "x-nyxid-mcp-enum":{"type":"string"},"x-nyxid-mcp-media":{"type":"string"}
            }}}}},
            "responses":{"200":{"description":"ok","content":{"application/json":{"schema":{"type":"object","properties":{
                "x-nyxid-mcp-enum":{"type":"array","items":{"type":"string"}}
            }}}}}}
        }}}});
        doc["paths"]["/data"]["post"]["responses"]["200"]["headers"] =
            json!({"x-nyxid-mcp-enum":{"schema":{"type":"string"}}});
        doc["components"]["securitySchemes"] =
            json!({"x-nyxid-mcp-media":{"type":"http","scheme":"bearer"}});
        doc["paths"]["/data"]["post"]["x-vendor-data"] = json!({"x-nyxid-mcp-enum":["opaque"]});
        doc["paths"]["/data"]["post"]["requestBody"]["content"]["application/json"]["schema"]["x-vendor-data"] =
            json!({"x-nyxid-mcp-enum":["opaque"]});
        assert!(parse_openapi_spec_value(&doc).is_ok());
        for name in ["properties", "schemas", "responses", "default", "enum"] {
            let mut bad = doc.clone();
            bad["paths"]["/data"]["post"]["requestBody"]["content"]["application/json"]["schema"]
                ["properties"][name] = json!({"type":"string", "x-nyxid-mcp-enum":["bad"]});
            assert!(parse_openapi_spec_value(&bad).is_err(), "nested {name}");
            let mut bad = doc.clone();
            bad["components"]["parameters"][name] = json!({"name":"arg", "in":"header", "schema":{"enum":["bad"]}, "x-nyxid-mcp-enum":["bad"]});
            assert!(parse_openapi_spec_value(&bad).is_err(), "component {name}");
        }
        doc["paths"]["/data"]["post"]["requestBody"]["content"]["application/json"]["schema"]["x-nyxid-mcp-enum"] =
            json!(["bad"]);
        assert!(parse_openapi_spec_value(&doc).is_err());
    }

    #[test]
    fn mcp_projection_rejects_unsupported_selected_media_without_changing_unmarked_specs() {
        for (content_type, media) in [
            ("multipart/related", json!({"schema":{"type":"string"}})),
            ("*/*", json!({"schema":{"type":"string"}})),
            ("not-a-mime", json!({"schema":{"type":"string"}})),
            ("text/plain; malformed", json!({"schema":{"type":"string"}})),
            ("text/plain", json!(null)),
            ("text/plain", json!({})),
            ("text/plain", json!({"schema":false})),
        ] {
            let mut doc = spec();
            let body = &mut doc["paths"]["/files/{id}"]["post"]["requestBody"];
            body["content"][content_type] = media;
            body["x-nyxid-mcp-media"] = json!(content_type);
            assert!(parse_openapi_spec_value(&doc).is_err(), "{content_type}");
            doc["paths"]["/files/{id}"]["post"]["requestBody"]
                .as_object_mut()
                .unwrap()
                .remove("x-nyxid-mcp-media");
            assert!(parse_openapi_spec_value(&doc).is_ok());
        }
    }

    #[test]
    fn mcp_projection_accepts_declared_media_parameters_and_casing() {
        for content_type in [
            "text/plain; charset=utf-8",
            "Text/Plain; Charset=UTF-8",
            "Application/Octet-Stream",
        ] {
            let mut doc = spec();
            let body = &mut doc["paths"]["/files/{id}"]["post"]["requestBody"];
            body["content"][content_type] = json!({"schema":{"type":"string"}});
            body["x-nyxid-mcp-media"] = json!(content_type);
            assert_eq!(
                parse_openapi_spec_value(&doc).unwrap()[0]
                    .request_content_type
                    .as_deref(),
                Some(content_type)
            );
        }
    }

    #[test]
    fn mcp_projection_resolves_refs_overrides_and_validates_discarded_parameters() {
        let mut doc = spec();
        let op = doc["paths"]["/files/{id}"]["post"].clone();
        doc["components"] = json!({"parameters":{"Upload":op["parameters"][0]}, "requestBodies":{"Upload":op["requestBody"]}});
        doc["paths"]["/files/{id}"]["parameters"] =
            json!([{"$ref":"#/components/parameters/Upload"}]);
        doc["paths"]["/files/{id}"]["post"]["parameters"] =
            json!([{"$ref":"#/components/parameters/Upload", "description":"override"}]);
        doc["paths"]["/files/{id}"]["post"]["requestBody"] =
            json!({"$ref":"#/components/requestBodies/Upload"});
        let projected = parse_openapi_spec_value(&doc).unwrap().remove(0);
        let parameters = projected.parameters.unwrap();
        assert_eq!(parameters.as_array().unwrap().len(), 1);
        assert_eq!(parameters[0]["description"], "override");
        assert_eq!(parameters[0]["schema"]["enum"], json!(["media"]));
        assert_eq!(
            projected.request_content_type.as_deref(),
            Some("application/octet-stream")
        );
        for invalid in [
            json!({"$ref":"#/components/parameters/Upload", "x-nyxid-mcp-enum":null}),
            json!({"$ref":"#/components/parameters/Upload", "in":"body"}),
            json!({"$ref":"#/components/parameters/Upload", "schema":{"enum":["multipart"]}}),
        ] {
            let mut bad = doc.clone();
            bad["paths"]["/files/{id}"]["post"]["parameters"] = json!([invalid]);
            assert!(parse_openapi_spec_value(&bad).is_err());
        }
        let mut bad = doc.clone();
        bad["paths"]["/files/{id}"]["parameters"][0]["x-nyxid-mcp-enum"] = Value::Null;
        assert!(
            parse_openapi_spec_value(&bad).is_err(),
            "invalid overridden parameter"
        );
        for sibling in [
            json!({"$ref":"#/components/requestBodies/Upload", "x-nyxid-mcp-media":null}),
            json!({"$ref":"#/components/requestBodies/Upload", "content":{}}),
        ] {
            let mut bad = doc.clone();
            bad["paths"]["/files/{id}"]["post"]["requestBody"] = sibling;
            assert!(parse_openapi_spec_value(&bad).is_err());
        }
    }
}

#[cfg(test)]
mod spec_format_tests {
    use super::*;

    #[tokio::test]
    async fn discovery_fetches_yaml_and_json_specs() {
        let server = wiremock::MockServer::start().await;
        let yaml = "openapi: 3.0.0\ninfo: {title: n8n, version: 1.1.1}\npaths:\n  /workflows:\n    get:\n      operationId: getWorkflows\n      responses:\n        200: {description: ok}\n";
        let json = r#"{"openapi":"3.0.0","info":{"title":"n8n","version":"1.1.1"},"paths":{"/workflows":{"get":{"operationId":"getWorkflows","responses":{"200":{"description":"ok"}}}}}}"#;
        for (path, body) in [
            ("/api/v1/openapi.yml", yaml),
            ("/api/v1/openapi.json", json),
            ("/api/v1/not-a-spec", "<html><body>Not found</body></html>"),
        ] {
            wiremock::Mock::given(wiremock::matchers::path(path))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(body))
                .mount(&server)
                .await;
        }
        let _origin = crate::services::resource_adapter::register_test_origin(&server.uri());

        for path in ["/api/v1/openapi.yml", "/api/v1/openapi.json"] {
            let endpoints = parse_openapi_spec(None, "", &format!("{}{path}", server.uri()))
                .await
                .unwrap_or_else(|err| panic!("{path}: {err:?}"));
            assert_eq!(endpoints.len(), 1, "{path}");
            assert_eq!(endpoints[0].method, "GET");
            assert_eq!(endpoints[0].path, "/workflows");
        }

        let Err(AppError::BadRequest(message)) =
            parse_openapi_spec(None, "", &format!("{}/api/v1/not-a-spec", server.uri())).await
        else {
            panic!("an HTML page is not a spec");
        };
        assert!(
            message.starts_with("Spec was not valid JSON or YAML"),
            "{message}"
        );
    }
}

use serde_json::{Value, json};

pub(crate) fn exit_code(error: &anyhow::Error) -> i32 {
    if error.is::<crate::auth::ReauthRequired>()
        || error.is::<crate::commands::whoami::SavedAgentKeyRejected>()
    {
        3
    } else if error.is::<crate::auth::RefreshUnavailable>() {
        4
    } else {
        1
    }
}

/// Retry identity, context message and guidance supplied by the caller.
#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(crate) struct RetryContext {
    pub(crate) request_id: String,
    pub(crate) message: String,
    pub(crate) guidance: String,
}

/// Render an `anyhow::Error` for stderr.
///
/// When `json` is true, return a single-line JSON object with one of:
///   { "error": "http_error", "status": <int>, "path": "<string>", "body": <json|string> }
///   { "error": "cli_error", "message": "<string>" }
/// Errors with retry context also include their request ID and retry guidance.
/// Managed-install refusals use pretty JSON, which main prints to stdout.
///
/// When `json` is false, fall back to the legacy `Error: {e:#}` shape so
/// network errors add safe stage/hint details while other errors are unchanged. The caller prints the returned
/// string with `eprintln!`, which supplies the trailing newline on stderr.
pub fn render_error(err: &anyhow::Error, json: bool) -> String {
    if json
        && let Some(refusal) = err.downcast_ref::<crate::commands::update::ManagedInstallRefusal>()
    {
        return serde_json::to_string_pretty(&refusal.json_value()).expect("refusal serializes");
    }
    let retry_context = err.downcast_ref::<RetryContext>();
    let guidance = err
        .downcast_ref::<crate::api::ApiError>()
        .and_then(crate::credential_guidance::for_error);
    let diagnostic = crate::net_diagnostics::Diagnostic::from_anyhow(err);
    let message = if retry_context.is_some()
        && let Some(error) = err.downcast_ref::<crate::api::ApiError>()
    {
        error.to_string()
    } else if diagnostic.is_some() {
        err.chain()
            .map(crate::net_diagnostics::error_text)
            .collect::<Vec<_>>()
            .join(": ")
    } else {
        format!("{err:#}")
    };

    if !json {
        let mut rendered = match diagnostic {
            Some(diagnostic) => format!("Error: {message}\n{}", diagnostic.text()),
            None => format!("Error: {message}"),
        };
        if let Some(text) = guidance.as_ref().and_then(crate::credential_guidance::text) {
            rendered.push('\n');
            rendered.push_str(&text);
        }
        if let Some(retry) = retry_context {
            rendered.push('\n');
            rendered.push_str(&retry.guidance);
        }
        return rendered;
    }

    if let Some(rejected) = err.downcast_ref::<crate::commands::whoami::SavedAgentKeyRejected>() {
        return json!({
            "error": "agent_key_rejected",
            "message": rejected.to_string(),
            "exit_code": 3,
            "action": "contact_key_owner",
        })
        .to_string();
    }
    if let Some(reauth) = err.downcast_ref::<crate::auth::ReauthRequired>() {
        return json!({
            "error": reauth.code,
            "message": reauth.message,
            "exit_code": 3,
            "action": "login",
        })
        .to_string();
    }
    if let Some(unavailable) = err.downcast_ref::<crate::auth::RefreshUnavailable>() {
        return json!({
            "error": "refresh_unavailable",
            "message": unavailable.0,
            "exit_code": 4,
            "action": "retry",
        })
        .to_string();
    }

    if let Some(api_error) = err.downcast_ref::<crate::api::ApiError>()
        && api_error.response().map(|response| response.error_code) == Some(11500)
        && let Some(body) = api_error.body_json()
    {
        return serde_json::to_string(body).unwrap_or_else(|_| {
            "{\"error\":\"cli_error\",\"message\":\"failed to render error\"}".to_owned()
        });
    }

    let mut payload = if let Some(http_error) = parse_http_error(&message) {
        let body = serde_json::from_str::<Value>(http_error.body)
            .unwrap_or_else(|_| Value::String(http_error.body.to_owned()));

        json!({
            "error": "http_error",
            "status": http_error.status,
            "path": http_error.path,
            "body": body,
        })
    } else {
        json!({
            "error": "cli_error",
            "message": message,
        })
    };

    if let Some(diagnostic) = diagnostic {
        payload["diagnostic"] = serde_json::to_value(diagnostic).expect("diagnostic serializes");
    }
    if let Some(guidance) = guidance {
        payload["guidance"] = guidance;
    }
    if let Some(retry) = retry_context {
        payload["request_id"] = json!(retry.request_id);
        payload["retry_guidance"] = json!(retry.guidance);
    }
    serde_json::to_string(&payload).unwrap_or_else(|_| {
        "{\"error\":\"cli_error\",\"message\":\"failed to render error\"}".to_owned()
    })
}

pub(crate) fn detect_json_output_from_argv() -> bool {
    // This is intentionally approximate: before Clap parses the command tree,
    // a positional sequence that literally contains `--output json` is
    // indistinguishable from the flag form. The success path still uses Clap's
    // parsed `OutputFormat`; this only chooses the final error sink format.
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    detect_json_output_from_args(&args)
}

fn detect_json_output_from_args(args: &[String]) -> bool {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--output" {
            return matches!(args.next().map(String::as_str), Some("json"));
        }

        if let Some(value) = arg.strip_prefix("--output=") {
            return value == "json";
        }
    }

    false
}

struct HttpError<'a> {
    status: u16,
    path: &'a str,
    body: &'a str,
}

fn parse_http_error(message: &str) -> Option<HttpError<'_>> {
    let (request, rest) = message.split_once(" failed (HTTP ")?;
    let path = parse_request_path(request)?;
    let (status_and_reason, body) = rest.split_once("):")?;
    let status = status_and_reason
        .split_whitespace()
        .next()?
        .parse::<u16>()
        .ok()?;

    Some(HttpError {
        status,
        path,
        body: body.trim_start(),
    })
}

fn parse_request_path(request: &str) -> Option<&str> {
    let request = request.strip_prefix("Proxy request ").unwrap_or(request);
    let mut parts = request.split_whitespace();
    let first = parts.next()?;
    let second = parts.next();

    let path = if let Some(path) = second {
        if parts.next().is_some() {
            return None;
        }
        if !matches!(first, "GET" | "POST" | "PUT" | "DELETE" | "PATCH") {
            return None;
        }
        path
    } else {
        first
    };

    if path.is_empty() || path.chars().any(char::is_whitespace) {
        return None;
    }

    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string_args(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| (*arg).to_owned()).collect()
    }

    #[test]
    fn renders_plain_bail_as_json_cli_error() {
        let err = anyhow::anyhow!("Provide a catalog slug or use --custom for a custom endpoint");

        let value: Value = serde_json::from_str(&render_error(&err, true)).unwrap();

        assert_eq!(value["error"].as_str(), Some("cli_error"));
        assert_eq!(
            value["message"].as_str(),
            Some("Provide a catalog slug or use --custom for a custom endpoint")
        );
    }

    #[test]
    fn renders_shared_retry_context_with_caller_supplied_message_and_guidance() {
        for http in [false, true] {
            let error = if http {
                crate::api::ApiError::new(
                    "/jobs",
                    reqwest::StatusCode::CONFLICT,
                    "different settings".into(),
                )
                .into()
            } else {
                anyhow::anyhow!("response lost")
            };
            let error = error.context(RetryContext {
                request_id: "job-request".into(),
                message: "Job submission".into(),
                guidance: "Retry this job with its original request ID.".into(),
            });
            let expected = if http {
                json!({
                    "error": "http_error",
                    "status": 409,
                    "path": "/jobs",
                    "body": "different settings",
                    "request_id": "job-request",
                    "retry_guidance": "Retry this job with its original request ID."
                })
            } else {
                json!({
                    "error": "cli_error",
                    "message": "Job submission: response lost",
                    "request_id": "job-request",
                    "retry_guidance": "Retry this job with its original request ID."
                })
            };
            let rendered: Value = serde_json::from_str(&render_error(&error, true)).unwrap();
            assert_eq!(rendered, expected);
            let message = if http {
                "/jobs failed (HTTP 409 Conflict): different settings"
            } else {
                "Job submission: response lost"
            };
            assert_eq!(
                render_error(&error, false),
                format!("Error: {message}\nRetry this job with its original request ID.")
            );
        }
    }

    #[test]
    fn renders_http_error_with_json_body() {
        let err = anyhow::anyhow!(
            "/keys failed (HTTP 400 Bad Request): {{\"error\":\"validation_error\",\"message\":\"bad URL\"}}"
        );

        let value: Value = serde_json::from_str(&render_error(&err, true)).unwrap();

        assert_eq!(value["error"].as_str(), Some("http_error"));
        assert_eq!(value["status"].as_u64(), Some(400));
        assert_eq!(value["path"].as_str(), Some("/keys"));
        assert!(value["body"].is_object());
        assert_eq!(value["body"]["error"].as_str(), Some("validation_error"));
    }

    #[test]
    fn preserves_grant_cascade_payload_in_json_mode() {
        let body = json!({
            "error": "grant_cascade_confirmation_required",
            "error_code": 11500,
            "message": "Grant cascade confirmation required",
            "details": {
                "provider_name": "GitHub",
                "siblings": [{ "name": "GitHub Issues" }]
            }
        });
        let err: anyhow::Error = crate::api::ApiError::new(
            "/keys/service-1",
            reqwest::StatusCode::CONFLICT,
            serde_json::to_string(&body).unwrap(),
        )
        .into();

        let rendered: Value = serde_json::from_str(&render_error(&err, true)).unwrap();
        assert_eq!(rendered, body);
    }

    #[test]
    fn keeps_existing_json_wrapper_for_other_typed_api_errors() {
        let err: anyhow::Error = crate::api::ApiError::new(
            "/keys/service-1",
            reqwest::StatusCode::NOT_FOUND,
            r#"{"error":"not_found","error_code":1004,"message":"missing"}"#.to_string(),
        )
        .into();

        let rendered: Value = serde_json::from_str(&render_error(&err, true)).unwrap();
        assert_eq!(rendered["error"], "http_error");
        assert_eq!(rendered["status"], 404);
        assert_eq!(rendered["body"]["error_code"], 1004);
    }

    #[test]
    fn renders_http_error_with_verb_prefix() {
        let err = anyhow::anyhow!(
            "POST /keys failed (HTTP 401 Unauthorized): {{\"error\":\"unauthorized\"}}"
        );

        let value: Value = serde_json::from_str(&render_error(&err, true)).unwrap();

        assert_eq!(value["error"].as_str(), Some("http_error"));
        assert_eq!(value["status"].as_u64(), Some(401));
        assert_eq!(value["path"].as_str(), Some("/keys"));
        assert!(value["body"].is_object());
        assert_eq!(value["body"]["error"].as_str(), Some("unauthorized"));
    }

    #[test]
    fn renders_http_error_with_text_body() {
        let err = anyhow::anyhow!("/proxy failed (HTTP 502 Bad Gateway): upstream timeout");

        let value: Value = serde_json::from_str(&render_error(&err, true)).unwrap();

        assert_eq!(value["error"].as_str(), Some("http_error"));
        assert_eq!(value["status"].as_u64(), Some(502));
        assert_eq!(value["path"].as_str(), Some("/proxy"));
        assert_eq!(value["body"].as_str(), Some("upstream timeout"));
    }

    #[test]
    fn renders_legacy_error_when_json_is_disabled() {
        let err = anyhow::anyhow!("Provide a catalog slug or use --custom for a custom endpoint");

        let rendered = render_error(&err, false);

        assert!(rendered.starts_with("Error: "));
        assert_eq!(
            rendered,
            "Error: Provide a catalog slug or use --custom for a custom endpoint"
        );
    }

    #[test]
    fn detects_json_output_from_argv() {
        assert!(detect_json_output_from_args(&string_args(&[
            "service",
            "add",
            "--base-url",
            "https://example.com",
            "--output",
            "json",
        ])));
        assert!(detect_json_output_from_args(&string_args(&[
            "service",
            "add",
            "--output=json",
        ])));
        assert!(!detect_json_output_from_args(&string_args(&[
            "service", "add", "--output", "table",
        ])));
    }
}

use serde::Deserialize;

/// Google can echo entire ranges, cells and credentials in a 400. Only the fixed
/// portion of a recognized diagnostic may enter MCP content or activity history.
pub(in crate::services) fn sheets_bad_request(body: &str) -> (String, Option<String>) {
    #[derive(Deserialize)]
    struct Envelope {
        error: GoogleError,
    }
    #[derive(Deserialize)]
    struct GoogleError {
        status: Option<String>,
        message: Option<String>,
    }

    let error = (body.len() <= 64 * 1024)
        .then(|| serde_json::from_str::<Envelope>(body).ok())
        .flatten()
        .map(|reply| reply.error);
    let status = error
        .as_ref()
        .and_then(|e| e.status.as_deref())
        .filter(|s| {
            matches!(
                *s,
                "CANCELLED"
                    | "UNKNOWN"
                    | "INVALID_ARGUMENT"
                    | "DEADLINE_EXCEEDED"
                    | "NOT_FOUND"
                    | "ALREADY_EXISTS"
                    | "PERMISSION_DENIED"
                    | "RESOURCE_EXHAUSTED"
                    | "FAILED_PRECONDITION"
                    | "ABORTED"
                    | "OUT_OF_RANGE"
                    | "UNIMPLEMENTED"
                    | "INTERNAL"
                    | "UNAVAILABLE"
                    | "DATA_LOSS"
                    | "UNAUTHENTICATED"
            )
        });
    let message = error
        .as_ref()
        .and_then(|e| e.message.as_deref())
        .and_then(|s| {
            if s.starts_with("Unable to parse range:") {
                Some("Unable to parse range.")
            } else if s.starts_with("Invalid field selection ") {
                Some("Invalid field selection.")
            } else if s.starts_with("Invalid value at 'include_grid_data'")
                || s.starts_with("Invalid value at 'includeGridData'")
            {
                Some("Invalid value for includeGridData.")
            } else if s.starts_with("Invalid value at 'fields'") {
                Some("Invalid value for fields.")
            } else if s.starts_with("Invalid value at 'ranges'") {
                Some("Invalid value for ranges.")
            } else if s == "Request contains an invalid argument." {
                Some("Request contains an invalid argument.")
            } else {
                None
            }
        });
    let detail = match (status, message) {
        (Some(code), Some(message)) => Some(format!("{code} · {message}")),
        (Some(code), None) => Some(code.to_owned()),
        (None, Some(message)) => Some(message.to_owned()),
        (None, None) => None,
    };
    let mut safe = serde_json::json!({"code":400});
    if let Some(status) = status {
        safe["status"] = status.into();
    }
    if let Some(message) = message {
        safe["message"] = message.into();
    }
    (serde_json::json!({"error":safe}).to_string(), detail)
}

#[cfg(test)]
mod tests {
    use super::sheets_bad_request;
    use serde_json::json;

    #[test]
    fn sheets_error_projects_only_known_status_and_safe_message_text() {
        for (message, expected) in [
            (
                "Invalid field selection private-data",
                Some("Invalid field selection."),
            ),
            (
                "Invalid value at 'include_grid_data' (TYPE_BOOL), private-data",
                Some("Invalid value for includeGridData."),
            ),
            (
                "Invalid value at 'fields' private-data",
                Some("Invalid value for fields."),
            ),
            (
                "Invalid value at 'ranges' private-data",
                Some("Invalid value for ranges."),
            ),
            (
                "Request contains an invalid argument.",
                Some("Request contains an invalid argument."),
            ),
            ("private-data", None),
        ] {
            let raw = json!({"error":{"status":"INVALID_ARGUMENT","message":message,"details":["private-data"]}});
            let (safe, detail) = sheets_bad_request(&raw.to_string());
            let safe: serde_json::Value = serde_json::from_str(&safe).unwrap();
            assert_eq!(safe["error"]["status"], "INVALID_ARGUMENT");
            assert_eq!(safe["error"]["message"].as_str(), expected);
            assert!(safe["error"].get("details").is_none());
            assert!(!detail.unwrap().contains("private-data"));
        }
        for raw in [
            "private-data".to_owned(),
            json!({"error":{"status":"PRIVATE_TOKEN","message":"private-data"}}).to_string(),
            json!({"error":{"status":"INVALID_ARGUMENT","message":"界".repeat(30000)}}).to_string(),
        ] {
            assert_eq!(
                sheets_bad_request(&raw),
                (r#"{"error":{"code":400}}"#.into(), None)
            );
        }
    }
}

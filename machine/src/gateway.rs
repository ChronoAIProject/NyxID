//! Server-authored per-job environment and gateway HTTP header policy.
//! Nodes know gateway paths, not catalog slugs.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// End-to-end HTTP response headers forwarded across both machine gateway hops
/// (server -> node and node -> workspace). Names are canonical lowercase ASCII.
///
/// Hop-by-hop headers (`connection`, `keep-alive`, `transfer-encoding`, `te`,
/// `trailer`, `upgrade`, `proxy-connection`), credential/auth headers
/// (`set-cookie`, `www-authenticate`, `proxy-authenticate`), CORS headers, and
/// unrewritten URL-bearing headers (`link`) stay excluded.
///
/// `content-encoding` and `content-length` are forwarded together so compressed
/// SDK and git responses preserve their original bytes through both streaming hops.
pub const ALLOWED_RESPONSE_HEADERS: &[&str] = &[
    "accept-ranges",
    "cache-control",
    "content-disposition",
    "content-encoding",
    "content-language",
    "content-length",
    "content-location",
    "content-range",
    "content-type",
    "etag",
    "expires",
    "last-modified",
    "location",
    "operation-location",
    "retry-after",
    "vary",
];

pub fn is_allowed_response_header(name: &str) -> bool {
    ALLOWED_RESPONSE_HEADERS
        .iter()
        .any(|allowed| name.eq_ignore_ascii_case(allowed))
}

/// RFC 9110 §6.4.1 responses that never carry a message body.
pub fn is_bodyless_response(method: &str, status: u16) -> bool {
    method.eq_ignore_ascii_case("HEAD") || matches!(status, 100..=199 | 204 | 304)
}

/// RFC 9110 §8.6 statuses where `Content-Length` must not be sent.
/// (`304` and `HEAD` responses may still carry representation `Content-Length`.)
pub fn forbids_content_length(status: u16) -> bool {
    matches!(status, 100..=199 | 204)
}

pub fn should_forward_response_header(name: &str, status: u16) -> bool {
    is_allowed_response_header(name)
        && !(forbids_content_length(status) && name.eq_ignore_ascii_case("content-length"))
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Environment {
    #[serde(default)]
    pub variables: BTreeMap<String, Variable>,
    #[serde(default)]
    pub git: Vec<GitRewrite>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", content = "path", rename_all = "snake_case")]
pub enum Variable {
    GatewayPath(String),
    GatewayToken,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct GitRewrite {
    pub origin: String,
    pub path: String,
}

/// Optional, negotiated controls carried inside the signed ServiceCall metadata.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionApproval {
    pub version: u32,
    pub mode: ApprovalMode,
    pub waiter_until_ms: i64,
}
#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalMode {
    Connected,
    Async,
}

#[cfg(test)]
mod execution_approval_tests {
    use super::*;
    #[test]
    fn machine_approval_controls_are_closed_and_do_not_change_legacy_envelopes() {
        let mut request = serde_json::json!({"version":1,"mode":"connected","waiter_until_ms":100});
        assert!(serde_json::from_value::<ExecutionApproval>(request.clone()).is_ok());
        request["actor_id"] = serde_json::json!("untrusted");
        assert!(serde_json::from_value::<ExecutionApproval>(request).is_err());
        assert!(
            serde_json::from_value::<ExecutionApproval>(
                serde_json::json!({"version":1,"mode":"automatic","waiter_until_ms":100})
            )
            .is_err()
        );
    }

    #[test]
    fn response_header_allowlist_and_framing_helpers() {
        for allowed in [
            "content-type",
            "Content-Encoding",
            "content-length",
            "content-language",
            "content-disposition",
            "cache-control",
            "retry-after",
            "ETag",
            "Last-Modified",
            "Content-Range",
            "Accept-Ranges",
            "Location",
            "Operation-Location",
            "Content-Location",
            "Vary",
            "Expires",
        ] {
            assert!(is_allowed_response_header(allowed), "expected {allowed}");
            assert!(
                should_forward_response_header(allowed, 200),
                "expected {allowed} on 200"
            );
        }
        for denied in [
            "set-cookie",
            "Set-Cookie",
            "www-authenticate",
            "proxy-authenticate",
            "authorization",
            "cookie",
            "connection",
            "keep-alive",
            "transfer-encoding",
            "te",
            "trailer",
            "upgrade",
            "proxy-connection",
            "link",
            "access-control-allow-origin",
            "x-accel-buffering",
            "x-nyxid-agent-id",
        ] {
            assert!(!is_allowed_response_header(denied), "must reject {denied}");
            assert!(
                !should_forward_response_header(denied, 200),
                "must reject {denied} on 200"
            );
        }
        assert!(forbids_content_length(204));
        assert!(forbids_content_length(100));
        assert!(!forbids_content_length(304));
        assert!(!forbids_content_length(206));
        assert!(!should_forward_response_header("content-length", 204));
        assert!(!should_forward_response_header("Content-Length", 102));
        assert!(should_forward_response_header("content-length", 304));
        assert!(should_forward_response_header("content-length", 206));
        assert!(should_forward_response_header("etag", 204));

        assert!(is_bodyless_response("GET", 304));
        assert!(is_bodyless_response("DELETE", 204));
        assert!(is_bodyless_response("HEAD", 200));
        assert!(is_bodyless_response("head", 404));
        assert!(!is_bodyless_response("GET", 200));
        assert!(!is_bodyless_response("GET", 206));
        assert!(!is_bodyless_response("POST", 201));
    }
}

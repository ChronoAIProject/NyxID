//! Private provider refusal diagnostics and bounded reads.
use super::*;

const BILLING_MESSAGE: &str = "Access requires an eligible paid billing account in a supported region, subject to our terms and policies.";

pub(super) struct Refusal<'a> {
    pub route_id: &'a str,
    pub codes: Document,
    pub zero_consumption: bool,
}

fn vertex_claude_status(body: &Value, status: u16, allow_list: bool) -> Option<&'static str> {
    let expected = match status {
        404 => "NOT_FOUND",
        _ => adapters::google_refusal_status(status)?,
    };
    let envelope = match body.as_array().map(Vec::as_slice) {
        Some([only]) if allow_list => only,
        None if status == 404 => body,
        _ => return None,
    };
    let error = envelope.get("error")?.as_object()?;
    (envelope.as_object()?.len() == 1
        && error
            .keys()
            .all(|k| matches!(k.as_str(), "code" | "status" | "message" | "details"))
        && error.get("code")?.as_u64() == Some(u64::from(status))
        && error.get("message").is_none_or(Value::is_string)
        && error.get("details").is_none_or(Value::is_array)
        && error.get("status")? == expected)
        .then_some(expected)
}

pub(super) async fn read<'a>(
    response: reqwest::Response,
    route: &'a ModelRoute,
    native: adapters::Native,
    family_contract: bool,
    streaming: bool,
) -> Refusal<'a> {
    let status = response.status().as_u16();
    let vertex_claude = matches!(
        route.target,
        RouteTarget::VertexPublisher {
            publisher: VertexPublisher::Anthropic,
            ..
        }
    );
    let partner_not_found = status == 404 && vertex_claude;
    let allow_list = vertex_claude
        && streaming
        && response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next())
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    let eligible = matches!(status, 401 | 403 | 429);
    let read = bounded_body(response, 16_384);
    let body = if eligible || partner_not_found {
        read.await.ok()
    } else {
        // A diagnostic-only read must not stall the pending transition.
        tokio::time::timeout(Duration::from_secs(1), read)
            .await
            .ok()
            .and_then(Result::ok)
    };
    let parsed = body.as_ref().and_then(|b| contract_usage::parse(b).ok());
    if partner_not_found || allow_list && parsed.as_ref().is_some_and(Value::is_array) {
        let certified = parsed
            .as_ref()
            .and_then(|v| vertex_claude_status(v, status, allow_list));
        // This envelope's details are opaque, including typed ErrorInfo entries.
        return Refusal {
            route_id: &route.id,
            codes: certified.map(|s| doc! {"status":s}).unwrap_or_default(),
            zero_consumption: certified.is_some(),
        };
    }
    let zero_consumption = eligible
        && body.as_ref().is_some_and(|body| {
            (!family_contract || parsed.is_some())
                && adapters::zero_consumption(native, status, body)
        });
    // Vertex also sends this specific pre-inference denial without a numeric code.
    // Require the exact, duplicate-free envelope. Extra fields could carry usage.
    let billing_denial = native == adapters::Native::Gemini
        && status == 403
        && parsed.as_ref().is_some_and(|v| {
            v["error"]["status"] == "PERMISSION_DENIED" && v["error"]["message"] == BILLING_MESSAGE
        });
    let exact_denial = billing_denial
        && parsed.as_ref().is_some_and(|v| {
            v.as_object().is_some_and(|o| o.len() == 1)
                && v["error"].as_object().is_some_and(|e| e.len() == 2)
        });
    let mut codes = parsed
        .as_ref()
        .map(|v| codes(&route.target, v))
        .unwrap_or_default();
    if billing_denial {
        codes.insert("reason", "billing_account_ineligible");
    }
    Refusal {
        route_id: &route.id,
        codes,
        zero_consumption: zero_consumption || exact_denial,
    }
}

fn code(value: &Value, uppercase: bool) -> Option<&str> {
    let s = value.as_str()?;
    let letter = |b: u8| {
        if uppercase {
            b.is_ascii_uppercase()
        } else {
            b.is_ascii_lowercase()
        }
    };
    (s.len() <= 64
        && letter(s.bytes().next()?)
        && s.bytes()
            .all(|b| letter(b) || b.is_ascii_digit() || b == b'_'))
    .then_some(s)
}

fn domain(value: &Value) -> Option<&str> {
    let s = value.as_str()?;
    (s.len() <= 64
        && (s == "googleapis.com" || s.ends_with(".googleapis.com"))
        && s.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        }))
    .then_some(s)
}

fn error_info(detail: &Value) -> Option<Document> {
    if detail["@type"] != "type.googleapis.com/google.rpc.ErrorInfo" {
        return None;
    }
    let mut fields = Document::new();
    if let Some(reason) = code(&detail["reason"], true) {
        fields.insert("reason", reason);
    }
    if let Some(domain) = domain(&detail["domain"]) {
        fields.insert("domain", domain);
    }
    (!fields.is_empty()).then_some(fields)
}

fn codes(target: &RouteTarget, body: &Value) -> Document {
    let mut fields = Document::new();
    let error = &body["error"];
    if !matches!(target, RouteTarget::DirectProvider { .. }) {
        if let Some(status) = code(&error["status"], true) {
            fields.insert("status", status);
        }
        if let Some(details) = error["details"].as_array() {
            let info: Vec<_> = details.iter().filter_map(error_info).take(4).collect();
            if !info.is_empty() {
                fields.insert("error_info", info);
            }
        }
    }
    // Vertex Claude and Open MaaS may return the publisher's native error envelope.
    if !matches!(
        target,
        RouteTarget::VertexPublisher {
            publisher: VertexPublisher::Google,
            ..
        }
    ) {
        for key in ["type", "code"] {
            if let Some(value) = code(&error[key], false) {
                fields.insert(key, value);
            }
        }
    }
    fields
}

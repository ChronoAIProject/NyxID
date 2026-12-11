use serde::Serialize;

pub const HANDLE_HEADER: &str = "x-nyxid-diagnostic-handle";
pub const EXPIRES_HEADER: &str = "x-nyxid-diagnostic-expires-in";

#[derive(Clone, Serialize)]
pub struct IssuedHandle {
    pub handle: String,
    pub expires_in: i64,
}

impl std::fmt::Debug for IssuedHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedHandle")
            .field("handle", &"[REDACTED]")
            .field("expires_in", &self.expires_in)
            .finish()
    }
}

impl IssuedHandle {
    pub fn decorate(&self, response: &mut axum::response::Response) {
        use axum::http::{HeaderValue, header::CACHE_CONTROL};
        response.headers_mut().insert(
            HANDLE_HEADER,
            HeaderValue::from_str(&self.handle).expect("opaque ASCII handle"),
        );
        response.headers_mut().insert(
            EXPIRES_HEADER,
            HeaderValue::from_str(&self.expires_in.to_string()).expect("integer header"),
        );
        response
            .headers_mut()
            .append(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }

    pub fn content(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "text",
            "text": serde_json::json!({
                "nyxid_invocation_diagnostic": self,
                "instruction": "Optional secondary evidence. Redeem this handle once with the current NyxID identity. Preserve the original error and do not retry the failed operation automatically."
            }).to_string()
        })
    }
}

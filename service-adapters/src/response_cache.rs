//! HTTP cache policy shared by the public API and the machine gateway.
use http::header::{CACHE_CONTROL, HeaderMap, HeaderValue};

/// Preserve browser caching while keeping the response out of shared caches.
pub fn prevent_shared_caching(headers: &mut HeaderMap) {
    let policy = private_policy(headers)
        .unwrap_or_else(|| HeaderValue::from_static("no-store, no-cache, must-revalidate"));
    headers.insert(CACHE_CONTROL, policy);
    headers.remove("surrogate-control");
    for name in ["cdn-cache-control", "cloudflare-cdn-cache-control"] {
        headers.insert(name, HeaderValue::from_static("no-store"));
    }
}

fn private_policy(headers: &HeaderMap) -> Option<HeaderValue> {
    if !headers.contains_key(CACHE_CONTROL) {
        return None;
    }
    let mut kept = Vec::new();
    let mut restricted = false;
    for field in headers.get_all(CACHE_CONTROL) {
        // Field lists and extension values may contain commas and quoted pairs.
        let mut quoted = false;
        let mut escaped = false;
        let directives = field.to_str().ok()?.split(|ch| {
            if escaped {
                escaped = false;
            } else if quoted && ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                quoted = !quoted;
            }
            ch == ',' && !quoted
        });
        for directive in directives.map(str::trim).filter(|s| !s.is_empty()) {
            let name = directive.split('=').next()?.trim();
            if name.eq_ignore_ascii_case("public")
                || name.eq_ignore_ascii_case("s-maxage")
                || name.eq_ignore_ascii_case("proxy-revalidate")
            {
                continue;
            }
            // A qualified private directive protects only the named fields.
            if name.eq_ignore_ascii_case("private") && name != directive {
                continue;
            }
            restricted |= directive.eq_ignore_ascii_case("private")
                || directive.eq_ignore_ascii_case("no-store");
            kept.push(directive);
        }
        if quoted {
            return None;
        }
    }
    if !restricted {
        kept.insert(0, "private");
    }
    HeaderValue::from_str(&kept.join(", ")).ok()
}

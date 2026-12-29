use http::{HeaderMap, header::AUTHORIZATION};

use crate::Refusal;

/// The header in which NyxID's proxy says who is calling. The proxy drops one that a caller sends.
pub const IDENTITY_HEADER: &str = "x-nyxid-identity-token";

/// Where the proxy puts a token for requests to NyxID on the subject's behalf.
pub const DELEGATION_HEADER: &str = "x-nyxid-delegation-token";

/// How NyxID's agent keys start.
const AGENT_KEYS: [&str; 2] = ["nyxid_ag_", "nyx_"];

/// The identity token that NyxID's proxy added, if there is one.
pub fn identity_token(headers: &HeaderMap) -> Result<Option<&str>, Refusal> {
    single(headers, IDENTITY_HEADER)
}

/// Read at most one delegation header. Check it with [`NyxId::delegation`](crate::NyxId::delegation).
pub fn delegation_token(headers: &HeaderMap) -> Result<Option<&str>, Refusal> {
    single(headers, DELEGATION_HEADER)
}

/// The bearer token, if there is one. Another kind of authorization is refused.
pub fn bearer(headers: &HeaderMap) -> Result<Option<&str>, Refusal> {
    let Some(value) = single(headers, AUTHORIZATION.as_str())? else {
        return Ok(None);
    };
    let (scheme, token) = value.split_once(' ').ok_or(Refusal::Malformed)?;
    if !scheme.eq_ignore_ascii_case("bearer") || token.is_empty() || token.contains(' ') {
        return Err(Refusal::Malformed);
    }
    Ok(Some(token))
}

/// Whether a bearer token is an agent key. If not, it can only be an access token.
pub fn is_agent_key(token: &str) -> bool {
    AGENT_KEYS.iter().any(|start| token.starts_with(start))
}

/// Of two values, a proxy and a server may each read another one. So two are refused.
fn single<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, Refusal> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (None, _) => Ok(None),
        (Some(value), None) => value.to_str().map(Some).map_err(|_| Refusal::Malformed),
        (Some(_), Some(_)) => Err(Refusal::Twice),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(*name, value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn a_header_counts_only_once() {
        assert_eq!(bearer(&headers(&[])), Ok(None));
        assert_eq!(
            bearer(&headers(&[("authorization", "Bearer abc")])),
            Ok(Some("abc"))
        );
        assert_eq!(
            bearer(&headers(&[("authorization", "bearer abc")])),
            Ok(Some("abc"))
        );
        let twice = headers(&[("authorization", "Bearer a"), ("authorization", "Bearer b")]);
        assert_eq!(bearer(&twice), Err(Refusal::Twice));
        let twice = headers(&[(IDENTITY_HEADER, "a"), (IDENTITY_HEADER, "a")]);
        assert_eq!(identity_token(&twice), Err(Refusal::Twice));
        let twice = headers(&[(DELEGATION_HEADER, "a"), (DELEGATION_HEADER, "b")]);
        assert_eq!(delegation_token(&twice), Err(Refusal::Twice));
    }

    #[test]
    fn only_a_bearer_token_is_one() {
        for value in ["Basic abc", "Bearer", "Bearer ", "Bearer a b", "abc"] {
            assert_eq!(
                bearer(&headers(&[("authorization", value)])),
                Err(Refusal::Malformed),
                "{value}"
            );
        }
    }

    #[test]
    fn an_agent_key_is_known_by_its_start() {
        assert!(is_agent_key("nyxid_ag_abc") && is_agent_key("nyx_abc"));
        assert!(!is_agent_key("eyJhbGciOi") && !is_agent_key("xnyxid_ag_abc"));
    }
}

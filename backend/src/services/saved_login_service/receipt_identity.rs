use bson::{DateTime, Document, doc};
use uuid::{Uuid, Variant, Version};
use zeroize::Zeroizing;

use super::{AppError, AppResult, Input};
use crate::services::audit_service;

pub(super) const FINGERPRINT_VERSION: u8 = 1;
const FUTURE_MS: i64 = 5 * 60 * 1000;
const RETRY_MS: i64 = 24 * 60 * 60 * 1000;
// The same database clock governs admission and TTL. A claim has a bounded
// write/commit lifetime and TTL must not remove its uniqueness record meanwhile.
const PURGE_GRACE_MS: i64 = 2 * 60 * 1000;

pub(super) struct RequestId {
    raw: String,
    issued_ms: i64,
    pub retry_until: DateTime,
    pub purge_after: DateTime,
}

impl RequestId {
    pub(super) fn parse(raw: String) -> AppResult<Self> {
        let malformed = || AppError::ValidationError("Invalid saved login request ID".into());
        if raw.len() > 64 {
            return Err(malformed());
        }
        let (issued, uuid) = raw
            .strip_prefix("v1.")
            .and_then(|tail| tail.split_once('.'))
            .ok_or_else(malformed)?;
        let issued_ms = issued.parse::<i64>().map_err(|_| malformed())?;
        let id = Uuid::parse_str(uuid).map_err(|_| malformed())?;
        if id.get_version() != Some(Version::Random)
            || id.get_variant() != Variant::RFC4122
            || id.to_string() != uuid
            || issued_ms < 0
            || issued_ms.to_string() != issued
        {
            return Err(malformed());
        }
        let retry = issued_ms.checked_add(RETRY_MS).ok_or_else(malformed)?;
        let purge = retry.checked_add(PURGE_GRACE_MS).ok_or_else(malformed)?;
        Ok(Self {
            raw,
            issued_ms,
            retry_until: DateTime::from_millis(retry),
            purge_after: DateTime::from_millis(purge),
        })
    }

    pub(super) fn eligible(&self, now: DateTime) -> AppResult<()> {
        if now >= self.retry_until {
            return Err(AppError::SavedLoginCreateUnavailable);
        }
        if self.issued_ms > now.timestamp_millis().saturating_add(FUTURE_MS) {
            return Err(AppError::ValidationError(
                "Saved login request ID is dated too far in the future".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn as_str(&self) -> &str {
        &self.raw
    }

    pub(super) fn scope(&self, actor: &str, owner: &str) -> Document {
        doc! {"user_id":owner,"actor_user_id":actor,"request_id":&self.raw}
    }
}

pub(super) fn fingerprint(
    actor: &str,
    owner: &str,
    request: &RequestId,
    input: &Input,
) -> AppResult<String> {
    fingerprint_with(
        audit_service::audit_chain_hmac_key(),
        actor,
        owner,
        request,
        input,
    )
}

fn fingerprint_with(
    key: Option<&[u8]>,
    actor: &str,
    owner: &str,
    request: &RequestId,
    input: &Input,
) -> AppResult<String> {
    let scope = [
        actor,
        owner,
        request.as_str(),
        input.label.trim(),
        input.username.as_str(),
    ];
    let fields = scope
        .iter()
        .copied()
        .chain(input.allowed_origins.iter().map(String::as_str))
        .chain(
            [input.password.as_deref(), input.totp_secret.as_deref()]
                .into_iter()
                .flatten()
                .map(String::as_str),
        );
    let capacity = fields.map(|field| field.len() + 8).sum::<usize>() + 11;
    let mut framed = Zeroizing::new(Vec::with_capacity(capacity));
    for field in scope {
        frame(&mut framed, field);
    }
    framed.extend_from_slice(&(input.allowed_origins.len() as u64).to_be_bytes());
    for origin in &input.allowed_origins {
        frame(&mut framed, origin);
    }
    for value in [&input.password, &input.totp_secret] {
        framed.push(u8::from(value.is_some()));
        if let Some(value) = value {
            frame(&mut framed, value);
        }
    }
    framed.push(u8::from(input.confirm_each_sign_in));
    audit_service::keyed_fingerprint(key, b"saved-login-create-v1", &framed)
        .ok_or(AppError::SavedLoginCreateRetry)
}

fn frame(buffer: &mut Vec<u8>, field: &str) {
    buffer.extend_from_slice(&(field.len() as u64).to_be_bytes());
    buffer.extend_from_slice(field.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(issued: i64) -> RequestId {
        RequestId::parse(format!("v1.{issued}.{}", Uuid::new_v4())).unwrap()
    }

    #[test]
    fn eligibility_uses_clock_boundaries_independently_of_ttl() {
        let issued = 18_000_000;
        let id = request(issued);
        let now = |ms| DateTime::from_millis(ms);
        assert!(id.eligible(now(issued - FUTURE_MS - 1)).is_err());
        id.eligible(now(issued - FUTURE_MS)).unwrap();
        id.eligible(now(issued + RETRY_MS - 1)).unwrap();
        for ms in [
            issued + RETRY_MS,
            issued + RETRY_MS + 1,
            id.purge_after.timestamp_millis(),
        ] {
            assert!(matches!(
                id.eligible(now(ms)),
                Err(AppError::SavedLoginCreateUnavailable)
            ));
        }
        assert_eq!(
            id.purge_after.timestamp_millis() - id.retry_until.timestamp_millis(),
            PURGE_GRACE_MS
        );
    }

    #[test]
    fn keys_require_a_canonical_timestamp_and_v4_uuid() {
        let uuid = Uuid::new_v4();
        for raw in [
            format!("v1.01.{uuid}"),
            format!("v1.-1.{uuid}"),
            format!("v2.1.{uuid}"),
            format!("v1.1.{}", uuid.simple()),
            format!("v1.1.{}", Uuid::nil()),
            format!("v1.{}.{}", i64::MAX, uuid),
        ] {
            assert!(matches!(
                RequestId::parse(raw),
                Err(AppError::ValidationError(_))
            ));
        }
    }

    #[test]
    fn canonical_fingerprint_requires_key_and_preserves_ordered_fields() {
        let key = [5; 32];
        let id = request(88_000);
        let mut input = Input {
            label: " Example ".into(),
            allowed_origins: vec!["https://one.example".into(), "https://two.example".into()],
            username: Zeroizing::new(Uuid::new_v4().to_string()),
            password: None,
            totp_secret: None,
            confirm_each_sign_in: false,
        };
        let scoped = |key, input: &Input| fingerprint_with(key, "actor", "owner", &id, input);
        let first = scoped(Some(&key), &input).unwrap();
        input.label = "Example".into();
        assert!(
            first == scoped(Some(&key), &input).unwrap(),
            "stored trimmed label"
        );
        input.allowed_origins.reverse();
        assert!(
            first != scoped(Some(&key), &input).unwrap(),
            "retained origin order"
        );
        assert!(matches!(
            scoped(None, &input),
            Err(AppError::SavedLoginCreateRetry)
        ));
    }
}

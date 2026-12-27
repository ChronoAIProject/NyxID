//! What NyxID sends when something that you remember is no longer true.
//!
//! A platform administrator of NyxID registers the address of your receiver and gives you its secret.
//! An event says only what to forget. Ask NyxID again for what is true now.
//!
//! The tokens of your client do not say from which of a person's sign-ins at NyxID they came. So an event
//! about a sign-in is about the person.

use hmac::{Hmac, KeyInit, Mac};
use http::HeaderMap;
use serde::Deserialize;
use sha2::Sha256;

use crate::{Secret, platform::now};

/// NyxID signs each attempt again, so an honest one is never older.
const OLDEST: u64 = 300;

/// One event.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Event {
    /// It stays the same when NyxID sends the event again. Do nothing for one that you already handled.
    pub id: String,
    /// When it happened, as RFC 3339 text.
    pub occurred_at: String,
    /// What happened.
    pub change: Change,
}

impl Event {
    /// For your own tests.
    pub fn new(id: impl Into<String>, occurred_at: impl Into<String>, change: Change) -> Self {
        Self {
            id: id.into(),
            occurred_at: occurred_at.into(),
            change,
        }
    }
}

/// What is no longer true.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Change {
    /// The person signed out of NyxID in one browser or app, or somebody ended one of their sign-ins
    /// there. Your tokens for them still count. Whether your own sign-in ends too is for you to decide.
    SessionRevoked {
        /// The person.
        user: String,
    },
    /// Every sign-in and every token of this person was ended, for example after a new password. End all
    /// their sessions at your server. An access token that you already have passes
    /// [`confirm`](crate::NyxId::confirm) until it expires, so do not rely on that.
    TokensRevoked {
        /// The person.
        user: String,
    },
    /// The person was disabled or deleted. End all their sessions at your server.
    UserDisabled {
        /// The person.
        user: String,
    },
    /// The person took back what they allowed a client.
    ConsentRevoked {
        /// The person.
        user: String,
        /// The client.
        client: String,
    },
    /// An agent key was withdrawn or replaced by a new one.
    AgentKeyEnded {
        /// Whose it was.
        user: String,
        /// The id of the old key.
        key: String,
    },
    /// Somebody left an organization or has another role there.
    MembershipChanged {
        /// The person.
        user: String,
        /// The organization.
        organization: String,
    },
    /// An organization was deleted.
    OrganizationDeleted {
        /// The organization.
        organization: String,
    },
    /// NyxID has another set of public keys. Call [`NyxId::forget_keys`](crate::NyxId::forget_keys).
    SigningKeysChanged,
    /// A kind that this version does not know. Forget everything that you remember from NyxID, and
    /// answer 204.
    Unknown {
        /// The kind.
        kind: String,
    },
}

/// Why a request to your receiver is not an event of NyxID. Answer 401, or 400 for
/// [`Self::Malformed`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    /// The signature or its time is wrong or missing.
    #[error("the signature does not count")]
    Signature,
    /// NyxID signed it, but it cannot be read.
    #[error("the event cannot be read")]
    Malformed,
}

/// Checks the signature of a request and reads its event. `body` is the body exactly as it came.
///
/// Answer 204 once the event is stored or handled. NyxID sends it again after any other answer.
pub fn read(secret: &Secret, headers: &HeaderMap, body: &[u8]) -> Result<Event, EventError> {
    read_at(secret, headers, body, now())
}

fn read_at(
    secret: &Secret,
    headers: &HeaderMap,
    body: &[u8],
    now: i64,
) -> Result<Event, EventError> {
    let header = |name: &str| {
        let mut values = headers.get_all(name).iter();
        let value = values.next().filter(|_| values.next().is_none());
        value
            .and_then(|value| value.to_str().ok())
            .ok_or(EventError::Signature)
    };
    let sent = header("x-nyxid-timestamp")?;
    let at: i64 = sent.parse().map_err(|_| EventError::Signature)?;
    if now.abs_diff(at) > OLDEST || secret.expose().is_empty() {
        return Err(EventError::Signature);
    }
    let signature = header("x-nyxid-signature")?
        .strip_prefix("sha256=")
        .and_then(unhex);
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.expose().as_bytes())
        .map_err(|_| EventError::Signature)?;
    mac.update(sent.as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.verify_slice(&signature.ok_or(EventError::Signature)?)
        .map_err(|_| EventError::Signature)?;

    #[derive(Deserialize)]
    struct Sent {
        event_id: String,
        occurred_at: String,
        event_type: String,
        #[serde(default)]
        data: Data,
    }
    #[derive(Default, Deserialize)]
    struct Data {
        user_id: Option<String>,
        client_id: Option<String>,
        key_id: Option<String>,
        organization_id: Option<String>,
    }
    let sent: Sent = serde_json::from_slice(body).map_err(|_| EventError::Malformed)?;
    // The header is not signed, so the body decides which event it is.
    if sent.event_id.is_empty() || header("x-nyxid-delivery-id") != Ok(&sent.event_id) {
        return Err(EventError::Malformed);
    }
    let named = |text: Option<String>| {
        text.filter(|text| !text.is_empty())
            .ok_or(EventError::Malformed)
    };
    let data = sent.data;
    let change = match sent.event_type.as_str() {
        "session.revoked" => Change::SessionRevoked {
            user: named(data.user_id)?,
        },
        "user.tokens_revoked" => Change::TokensRevoked {
            user: named(data.user_id)?,
        },
        "user.disabled" => Change::UserDisabled {
            user: named(data.user_id)?,
        },
        "oauth_consent.revoked" => Change::ConsentRevoked {
            user: named(data.user_id)?,
            client: named(data.client_id)?,
        },
        "agent_key.revoked" | "agent_key.rotated" => Change::AgentKeyEnded {
            user: named(data.user_id)?,
            key: named(data.key_id)?,
        },
        "organization_member.removed" | "organization_member.role_changed" => {
            Change::MembershipChanged {
                user: named(data.user_id)?,
                organization: named(data.organization_id)?,
            }
        }
        "organization.deleted" => Change::OrganizationDeleted {
            organization: named(data.organization_id)?,
        },
        "signing_keys.changed" => Change::SigningKeysChanged,
        kind => Change::Unknown {
            kind: kind.to_owned(),
        },
    };
    Ok(Event {
        id: sent.event_id,
        occurred_at: sent.occurred_at,
        change,
    })
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn signed(secret: &str, at: i64, id: &str, body: &str) -> HeaderMap {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(format!("{at}.{body}").as_bytes());
        let hex: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let mut headers = HeaderMap::new();
        headers.insert("x-nyxid-timestamp", at.to_string().parse().unwrap());
        headers.insert(
            "x-nyxid-signature",
            format!("sha256={hex}").parse().unwrap(),
        );
        headers.insert("x-nyxid-delivery-id", id.parse().unwrap());
        headers
    }

    fn body(kind: &str, data: &str) -> String {
        format!(
            r#"{{"event_id":"e1","occurred_at":"2026-12-24T00:00:00Z","event_type":"{kind}","data":{data}}}"#
        )
    }

    fn change(kind: &str, data: &str) -> Result<Change, EventError> {
        let body = body(kind, data);
        read_at(
            &"s".into(),
            &signed("s", NOW, "e1", &body),
            body.as_bytes(),
            NOW,
        )
        .map(|event| event.change)
    }

    #[test]
    fn it_reads_every_kind() {
        let user = || "u".to_owned();
        let cases = [
            (
                "session.revoked",
                r#"{"user_id":"u","session_id":"x"}"#,
                Change::SessionRevoked { user: user() },
            ),
            (
                "user.tokens_revoked",
                r#"{"user_id":"u"}"#,
                Change::TokensRevoked { user: user() },
            ),
            (
                "user.disabled",
                r#"{"user_id":"u"}"#,
                Change::UserDisabled { user: user() },
            ),
            (
                "oauth_consent.revoked",
                r#"{"user_id":"u","client_id":"x"}"#,
                Change::ConsentRevoked {
                    user: user(),
                    client: "x".into(),
                },
            ),
            (
                "agent_key.revoked",
                r#"{"user_id":"u","key_id":"x"}"#,
                Change::AgentKeyEnded {
                    user: user(),
                    key: "x".into(),
                },
            ),
            (
                "agent_key.rotated",
                r#"{"user_id":"u","key_id":"x"}"#,
                Change::AgentKeyEnded {
                    user: user(),
                    key: "x".into(),
                },
            ),
            (
                "organization_member.removed",
                r#"{"user_id":"u","organization_id":"x"}"#,
                Change::MembershipChanged {
                    user: user(),
                    organization: "x".into(),
                },
            ),
            (
                "organization_member.role_changed",
                r#"{"user_id":"u","organization_id":"x"}"#,
                Change::MembershipChanged {
                    user: user(),
                    organization: "x".into(),
                },
            ),
            (
                "organization.deleted",
                r#"{"organization_id":"x"}"#,
                Change::OrganizationDeleted {
                    organization: "x".into(),
                },
            ),
            ("signing_keys.changed", "{}", Change::SigningKeysChanged),
            (
                "something.new",
                r#"{"other":[1]}"#,
                Change::Unknown {
                    kind: "something.new".into(),
                },
            ),
        ];
        for (kind, data, expected) in cases {
            assert_eq!(change(kind, data), Ok(expected), "{kind}");
        }
        assert_eq!(
            change("oauth_consent.revoked", r#"{"user_id":"u"}"#),
            Err(EventError::Malformed)
        );
        assert_eq!(
            change("user.disabled", r#"{"user_id":""}"#),
            Err(EventError::Malformed)
        );
    }

    #[test]
    fn only_a_fresh_signature_of_these_bytes_counts() {
        let body = body("signing_keys.changed", "{}");
        let read = |headers: &HeaderMap, body: &str, now| {
            read_at(&"s".into(), headers, body.as_bytes(), now).map(|_| ())
        };
        let good = signed("s", NOW, "e1", &body);
        assert_eq!(read(&good, &body, NOW + 300), Ok(()));
        assert_eq!(read(&good, &body, NOW - 300), Ok(()));
        for (headers, body, now) in [
            (good.clone(), body.clone(), NOW + 301),
            (good.clone(), body.clone(), NOW - 301),
            (good.clone(), format!("{body} "), NOW),
            (signed("other", NOW, "e1", &body), body.clone(), NOW),
            (HeaderMap::new(), body.clone(), NOW),
        ] {
            assert_eq!(read(&headers, &body, now), Err(EventError::Signature));
        }
        let mut twice = good.clone();
        twice.append("x-nyxid-signature", good["x-nyxid-signature"].clone());
        assert_eq!(read(&twice, &body, NOW), Err(EventError::Signature));
        for odd in ["sha256=", "sha256=abc", "sha256=zz", "sha256=é", "md5=00"] {
            let mut headers = good.clone();
            headers.insert(
                "x-nyxid-signature",
                http::HeaderValue::from_bytes(odd.as_bytes()).unwrap(),
            );
            assert_eq!(
                read(&headers, &body, NOW),
                Err(EventError::Signature),
                "{odd}"
            );
        }
        // Without a secret, anyone could sign.
        assert_eq!(
            read_at(
                &"".into(),
                &signed("", NOW, "e1", &body),
                body.as_bytes(),
                NOW
            ),
            Err(EventError::Signature)
        );
    }

    #[test]
    fn the_header_must_name_the_same_event() {
        let body = body("signing_keys.changed", "{}");
        let headers = signed("s", NOW, "e2", &body);
        assert_eq!(
            read_at(&"s".into(), &headers, body.as_bytes(), NOW),
            Err(EventError::Malformed)
        );
    }
}

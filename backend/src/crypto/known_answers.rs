//! Fixed protocol outputs generated independently with Node's crypto module.
use super::{device_code, hmac_keys::derive_hmac_key};
use crate::services::{call_channels::protocol, internal_auth, node_ws_manager};

#[test]
fn master_and_jwt_domain_keys() {
    let key = derive_hmac_key("auth-device", Some(&[0x11; 32]), b"fixture");
    let fallback = derive_hmac_key("auth-device", None, b"fixture");
    assert_eq!(
        hex::encode(key.as_slice()),
        "14614cb13d3e770a6dfb0f0542af6211b5b8ebfbbe810c6fb8021c4f9ff1b1b5"
    );
    assert_eq!(
        hex::encode(fallback.as_slice()),
        "ab4f53d5e08d6ce44c96c6ba32516eefac80b792d8ee1e36222b5829f96f72aa"
    );
}

#[test]
fn device_display_and_ed25519_poll() {
    // RFC 8032 section 7.1, key pair 1, signing NyxID's poll message.
    let code = "KioqKioqKioqKioqKioqKioqKioqKioqKioqKioqKio";
    assert_eq!(
        device_code::derived_user_code(code, "nonce"),
        "QZS6-J3YN-F8F3"
    );
    let seed: [u8; 32] =
        hex::decode("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60")
            .unwrap()
            .try_into()
            .unwrap();
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    let public = key.verifying_key().to_bytes();
    assert_eq!(
        hex::encode(public),
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
    );
    let signature: [u8; 64] = hex::decode(concat!(
        "5955d88335e53de511a8349235a3abd878139e7760daf6c4b3104838881b46ea",
        "9240e6e4cc97bb31ae3365a3ec471221cc4cb27980c1f63f5afc9e4e40a7b00f",
    ))
    .unwrap()
    .try_into()
    .unwrap();
    device_code::verify_poll_signature(&public, code, 1_700_000_000, &signature).unwrap();
    assert!(device_code::verify_poll_signature(&public, code, 1_700_000_001, &signature).is_err());
}

#[test]
fn proxy_and_internal_request_signatures() {
    let secret = [0x11; 32];
    let signature = node_ws_manager::compute_hmac_signature(
        &secret,
        "2025-01-01T00:00:00Z",
        "nonce",
        "POST",
        "/path",
        Some("a=2"),
        Some(b"body"),
    );
    assert_eq!(
        signature,
        "fd58fea19238082a4a514d2aa6941eef96f80bfb7dada46e4afd5a946582e367"
    );
    let digest = internal_auth::sha256_hex(b"body");
    let signature = internal_auth::sign(&secret, "post", "/path", "1700000000", "nonce", &digest);
    assert_eq!(
        signature,
        "776a2f2ac9e4260abd1407be9cbba3359e3a3f57661d99c027c05625bd925c61"
    );
}

#[test]
fn twilio_form_signature() {
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        "x-twilio-signature",
        "wXJU5dUexm7XyCEJf7H81fajRLQ=".parse().unwrap(),
    );
    let fields = std::collections::BTreeMap::from([
        ("To".into(), "bob".into()),
        ("From".into(), "alice".into()),
    ]);
    protocol::verify_twilio(&headers, "https://example.test/call", &fields, "fixture").unwrap();
}

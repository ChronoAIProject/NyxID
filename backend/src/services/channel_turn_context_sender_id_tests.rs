use super::*;

fn sample_source() -> ChannelTurnContext {
    serde_json::from_value(json!({
        "source_event_id": "event-a",
        "channel_id": "chan-1",
        "channel_bot_id": "bot-1",
        "conversation_kind": "private",
        "sender_kind": "human",
        "guest": true,
        "original_message": true
    }))
    .unwrap()
}

fn legacy_unkeyed_sender_id(
    platform: &str,
    channel_bot_id: &str,
    sender_platform_id: &str,
) -> String {
    use sha2::{Digest, Sha256};
    let platform = super::super::channel_platform::canonical_platform(platform);
    let mut hasher = Sha256::new();
    for part in [
        "nyxid:channel-sender:v1",
        platform,
        channel_bot_id,
        sender_platform_id,
    ] {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hex::encode(hasher.finalize());
    format!("sender_{}", &digest[..24])
}

#[test]
fn sender_identity_returns_none_without_initialized_key() {
    assert!(
        super::super::assistant_action_receipts::channel_sender_id_key().is_none(),
        "isolated test process must start without an initialized assistant-action key"
    );
    assert_eq!(
        sender_identity("discord", "bot-1", "1567000000000002089"),
        None
    );
    assert_eq!(sender_identity("whatsapp", "bot-1", "15551234567"), None);
    assert_eq!(sender_identity("telegram", "bot-1", "1234567890"), None);

    let source = sample_source();
    let without_id = json!({"source_event_id": "event-a", "sender": {"classification": "guest"}});
    assert!(
        !note(&without_id, &source).contains("sender.id is a stable, bot-scoped opaque identifier")
    );
}

#[test]
fn sender_identity_is_keyed_bot_scoped_and_distinguishes_collisions() {
    let key_a = zeroize::Zeroizing::new([0x11u8; 32]);
    let key_b = zeroize::Zeroizing::new([0x22u8; 32]);
    super::super::assistant_action_receipts::init_action_fingerprint_hmac_key(key_a.clone());

    let subkey_a = super::super::assistant_action_receipts::channel_sender_id_key_from(&key_a);
    let subkey_b = super::super::assistant_action_receipts::channel_sender_id_key_from(&key_b);
    assert_ne!(subkey_a.as_slice(), key_a.as_slice());
    assert_ne!(subkey_a.as_slice(), subkey_b.as_slice());

    let a1 = sender_identity("discord", "bot-1", "1567000000000002089").unwrap();
    let a2 = sender_identity("discord", "bot-1", "1567000000000002089").unwrap();
    let a_from_subkey =
        sender_identity_with_subkey(&subkey_a, "discord", "bot-1", "1567000000000002089").unwrap();
    let b = sender_identity("discord", "bot-1", "9999000000000002089").unwrap();
    let other_bot = sender_identity("discord", "bot-2", "1567000000000002089").unwrap();
    let other_platform = sender_identity("telegram", "bot-1", "1567000000000002089").unwrap();
    let tg_alias = sender_identity("telegram-new", "bot-1", "1567000000000002089").unwrap();
    let different_key =
        sender_identity_with_subkey(&subkey_b, "discord", "bot-1", "1567000000000002089").unwrap();
    let without_subkey =
        sender_identity_with_subkey(&key_a, "discord", "bot-1", "1567000000000002089").unwrap();
    let old_unkeyed = legacy_unkeyed_sender_id("discord", "bot-1", "1567000000000002089");

    assert_eq!(a1, a2);
    assert_eq!(a1, a_from_subkey);
    assert!(a1.starts_with("sender_"));
    assert_eq!(a1.len(), "sender_".len() + 24);
    assert!(identifier(&a1));
    assert!(!a1.contains("2089"));
    assert!(!a1.contains("1567000000000002089"));
    assert_ne!(a1, b);
    assert_ne!(a1, other_bot);
    assert_ne!(a1, other_platform);
    assert_eq!(other_platform, tg_alias);
    assert_ne!(
        a1, different_key,
        "a different action key must derive a different sender.id"
    );
    assert_ne!(
        a1, without_subkey,
        "sender.id must use the domain-separated subkey rather than the raw action key"
    );
    assert_ne!(
        a1, old_unkeyed,
        "keyed sender.id must differ from the unkeyed SHA-256 formula"
    );
    assert!(sender_identity("", "bot-1", "123").is_none());
    assert!(sender_identity("discord", "", "123").is_none());
    assert!(sender_identity("discord", "bot-1", "").is_none());

    let source = sample_source();
    let with_id = json!({"source_event_id": "event-a", "sender": {"id": a1}});
    assert!(
        note(&with_id, &source).contains("sender.id is a stable, bot-scoped opaque identifier")
    );
    let without_id = json!({"source_event_id": "event-a", "sender": {"classification": "guest"}});
    assert!(
        !note(&without_id, &source).contains("sender.id is a stable, bot-scoped opaque identifier")
    );
}

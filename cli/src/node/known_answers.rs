use super::{encryption::LocalEncryption, signing::verify_request_signature};

#[test]
fn existing_local_keyfile_and_credential() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".keyfile"), [0x11; 32]).unwrap();
    let key = LocalEncryption::load_or_generate(dir.path()).unwrap();
    assert_eq!(
        key.decrypt("Dg4ODg4ODg4ODg4OSMugi/Bbj19Q4/uu/LGl6jFXtVx5fjDKAfbBGQ==")
            .unwrap(),
        "stored value"
    );
}

#[test]
fn server_proxy_signature() {
    let request = serde_json::json!({
        "timestamp":"2025-01-01T00:00:00Z", "nonce":"nonce", "method":"POST",
        "path":"/path", "query":"a=2", "body":"Ym9keQ==",
    });
    assert!(verify_request_signature(
        &request,
        &"11".repeat(32),
        "fd58fea19238082a4a514d2aa6941eef96f80bfb7dada46e4afd5a946582e367"
    ));
}

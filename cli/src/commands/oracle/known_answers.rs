use super::{Aead, Payload, SESSION_INFO, snapshot_cipher};

#[test]
fn snapshot_hkdf_and_authenticated_ciphertext() {
    let cipher = snapshot_cipher(&[1; 32], b"worker").unwrap();
    let encrypted = cipher
        .encrypt(
            (&[2; 12]).into(),
            Payload {
                msg: b"stored value",
                aad: SESSION_INFO,
            },
        )
        .unwrap();
    assert_eq!(
        hex::encode(encrypted),
        "8f8a24b4230b39b527f3a79aa6c3fb5a5fe3d8f6b05d3343fc92221a"
    );
}

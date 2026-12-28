use super::*;

// RFC 7748 section 6.1 in the unpadded base64url used by the v1 envelope.
#[test]
fn x25519_stored_keys_wire_keys_and_shared_secret() {
    let alice = "dwdtCnMYpX08FsFyUbJmRd9ML4frwJkqsXf7pR25LCo";
    let alice_public = "hSDwCYkwp1R0i33ctD73Wg2_Og0mOBr066SpjqqbTmo";
    let bob = "XasIfmJKikt54X-Lg4AO5m87sSkmGLb9HC-LJ_-I4Os";
    let bob_public = "3p7bfXt9wbTTW2HC7OQ1Nz-DQ8hbeGdNrfx-FG-IK08";
    let expected = "Sl2dW6TOLeFyjjv0gDUPJeB-IclH0Z4zdvCbPB4WF0I";

    for (stored, public, peer) in [
        (alice, alice_public, bob_public),
        (bob, bob_public, alice_public),
    ] {
        let secret = StaticSecret::from(decode_b64u_array::<32>("private_key", stored).unwrap());
        assert_eq!(encode_b64u(secret.as_bytes()), stored);
        assert_eq!(encode_b64u(PublicKey::from(&secret).as_bytes()), public);
        let peer = PublicKey::from(decode_b64u_array::<32>("public_key", peer).unwrap());
        let shared = secret.diffie_hellman(&peer);
        assert!(shared.was_contributory());
        assert_eq!(encode_b64u(shared.as_bytes()), expected);
    }
}

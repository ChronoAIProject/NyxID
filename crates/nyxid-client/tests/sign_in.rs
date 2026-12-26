//! Signing in with a browser.

mod support;

use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use nyxid_client::{
    Callback, Error, NyxId, Refusal, SignIn, SignInMemory, SignInRequest, SignedIn,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::*;

const BACK: &str = "https://app.test/callback?from=nyxid";

fn start(nyxid: &NyxId) -> (SignIn, BTreeMap<String, String>) {
    let request = SignInRequest {
        redirect_uri: BACK,
        scopes: &["profile", "openid", "email"],
    };
    let sign_in = nyxid.start_sign_in(&client(), &request).unwrap();
    let query = sign_in.address.query_pairs().into_owned().collect();
    (sign_in, query)
}

fn callback(fields: &[(&str, &str)]) -> Callback {
    serde_urlencoded::from_str(&serde_urlencoded::to_string(fields).unwrap()).unwrap()
}

/// NyxID answers with an ID token that has these other values.
fn grant(stand_in: &StandIn, nonce: &str, changes: &Value) {
    let hash = URL_SAFE_NO_PAD.encode(&Sha256::digest("access")[..16]);
    let mut claims = changed("/id_token", &json!({ "nonce": nonce, "at_hash": hash }));
    for (name, value) in changes.as_object().unwrap() {
        claims[name] = value.clone();
    }
    let tokens = json!({
        "access_token": "access", "refresh_token": "refresh", "id_token": Key::first().sign(&claims),
    });
    stand_in.answer("/oauth/token", 200, changed("/grant/sign_in", &tokens));
}

async fn finish(nyxid: &NyxId, memory: SignInMemory, state: &str) -> Result<SignedIn, Error> {
    nyxid
        .finish_sign_in(
            &client(),
            memory,
            callback(&[("code", "code"), ("state", state)]),
        )
        .await
}

#[tokio::test]
async fn somebody_signs_in() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let (sign_in, query) = start(&nyxid);
    assert!(
        sign_in
            .address
            .as_str()
            .starts_with(&format!("{}/oauth/authorize?", stand_in.url))
    );
    let field = |name: &str| query[name].as_str();
    assert_eq!(
        (field("response_type"), field("client_id")),
        ("code", "app")
    );
    assert_eq!(
        (field("scope"), field("redirect_uri")),
        ("openid profile email", BACK)
    );
    assert_eq!(field("code_challenge_method"), "S256");

    // The memory goes through a cookie or a store.
    let stored = serde_json::to_string(&sign_in.memory).unwrap();
    let memory: SignInMemory = serde_json::from_str(&stored).unwrap();
    grant(&stand_in, field("nonce"), &json!({}));
    let signed_in = finish(&nyxid, memory, field("state")).await.unwrap();
    assert_eq!(signed_in.person.subject, PERSON);
    assert_eq!(signed_in.person.name.as_deref(), Some("A Person"));
    assert_eq!(signed_in.tokens.scopes.unwrap(), ["openid", "profile"]);
    assert_eq!(
        (
            signed_in.tokens.access.expose(),
            signed_in.tokens.expires_in.as_secs()
        ),
        ("access", 900)
    );
    assert_eq!(signed_in.tokens.refresh.unwrap().expose(), "refresh");

    let asked = &stand_in.asked("/oauth/token")[0].form;
    assert_eq!(
        (asked["code"].as_str(), asked["redirect_uri"].as_str()),
        ("code", BACK)
    );
    assert_eq!(
        (
            asked["grant_type"].as_str(),
            asked["client_secret"].as_str()
        ),
        ("authorization_code", "app-secret")
    );
    assert_eq!(
        URL_SAFE_NO_PAD.encode(Sha256::digest(&asked["code_verifier"])),
        field("code_challenge")
    );
}

#[tokio::test]
async fn somebody_whose_name_is_no_text_signs_in_without_one() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    for name in [json!(7), json!({ "first": "A" }), Value::Null] {
        let (sign_in, query) = start(&nyxid);
        grant(&stand_in, &query["nonce"], &json!({ "name": name }));
        let signed_in = finish(&nyxid, sign_in.memory, &query["state"])
            .await
            .unwrap();
        assert_eq!(signed_in.person.subject, PERSON);
        assert_eq!(signed_in.person.name, None);
    }
}

#[tokio::test]
async fn a_sign_in_that_began_elsewhere_does_not_count() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let (sign_in, _) = start(&nyxid);
    let (_, another) = start(&nyxid);
    grant(&stand_in, &another["nonce"], &json!({}));
    let wrong = finish(&nyxid, sign_in.memory.clone(), &another["state"]).await;
    assert_eq!(wrong.unwrap_err(), Refusal::State.into());
    for fields in [
        vec![("code", "code")],
        vec![("code", "code"), ("state", "")],
        vec![("error", "access_denied")],
    ] {
        let result = nyxid
            .finish_sign_in(&client(), sign_in.memory.clone(), callback(&fields))
            .await;
        assert_eq!(result.unwrap_err(), Refusal::State.into());
    }
    // No code was spent on any of it.
    assert!(stand_in.asked("/oauth/token").is_empty());
}

#[tokio::test]
async fn the_id_token_must_belong_to_this_sign_in() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    for (changes, expected) in [
        (json!({ "nonce": "another" }), Refusal::State),
        (json!({ "nonce": null }), Refusal::State),
        (json!({ "aud": "another-app" }), Refusal::Audience),
        (json!({ "iss": "https://other.test" }), Refusal::Issuer),
        (json!({ "exp": now() - 1 }), Refusal::Expired),
        (json!({ "at_hash": "another" }), Refusal::Signature),
        (json!({ "sub": "" }), Refusal::Malformed),
    ] {
        let (sign_in, query) = start(&nyxid);
        grant(&stand_in, &query["nonce"], &changes);
        let result = finish(&nyxid, sign_in.memory, &query["state"]).await;
        assert_eq!(result.unwrap_err(), expected.into(), "{changes}");
    }
}

#[tokio::test]
async fn each_kind_of_no_means_something_else() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let (sign_in, query) = start(&nyxid);
    let state = ("state", query["state"].as_str());
    for (error, expected) in [
        ("access_denied", Refusal::Declined.into()),
        ("something_new", Refusal::Declined.into()),
        ("invalid_scope", Error::Misconfigured),
        ("server_error", Error::Unavailable),
        ("temporarily_unavailable", Error::Unavailable),
    ] {
        let back = callback(&[("error", error), state]);
        let result = nyxid
            .finish_sign_in(&client(), sign_in.memory.clone(), back)
            .await;
        assert_eq!(result.unwrap_err(), expected, "{error}");
    }

    for (status, body, expected) in [
        (
            400,
            r#"{"error":"invalid_grant"}"#,
            Refusal::Declined.into(),
        ),
        (
            401,
            r#"{"error":"invalid_grant"}"#,
            Refusal::Declined.into(),
        ),
        (401, r#"{"error":"invalid_client"}"#, Error::Misconfigured),
        (400, r#"{"error":"invalid_request"}"#, Error::Misconfigured),
        (
            400,
            r#"{"error":"temporarily_unavailable"}"#,
            Error::Unavailable,
        ),
        (400, r#"{"error":"server_error"}"#, Error::Unavailable),
        (429, "", Error::Unavailable),
        (503, "", Error::Unavailable),
        (200, "{}", Error::Unavailable),
    ] {
        stand_in.answer("/oauth/token", status, body);
        let result = finish(&nyxid, sign_in.memory.clone(), &query["state"]).await;
        assert_eq!(result.unwrap_err(), expected, "{status} {body}");
        // Somebody who is signed in must not be signed out by an outage.
        assert_eq!(
            nyxid
                .refresh(&client(), &"refresh".into())
                .await
                .unwrap_err(),
            expected,
            "{status} {body}"
        );
    }
}

#[tokio::test]
async fn tokens_are_renewed_and_given_back() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    stand_in.answer(
        "/oauth/token",
        200,
        json!({ "token_type": "bEaReR", "access_token": "a2", "refresh_token": "r2", "expires_in": 60 }),
    );
    let refreshed = nyxid.refresh(&client(), &"r1".into()).await.unwrap();
    assert_eq!(refreshed.id_token, Ok(None));
    let tokens = refreshed.tokens;
    assert_eq!(
        (tokens.access.expose(), tokens.refresh.unwrap().expose()),
        ("a2", "r2")
    );
    assert_eq!(
        stand_in.asked("/oauth/token")[0].form["refresh_token"],
        "r1"
    );
    stand_in.answer("/oauth/revoke", 200, "");
    assert_eq!(nyxid.revoke(&client(), &"r2".into()).await, Ok(()));
    assert_eq!(stand_in.asked("/oauth/revoke")[0].form["token"], "r2");
    stand_in.answer("/oauth/revoke", 503, "");
    assert_eq!(
        nyxid.revoke(&client(), &"r2".into()).await,
        Err(Error::Unavailable)
    );
}

#[tokio::test]
async fn an_outage_cannot_decline_a_refresh() {
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    for status in [503, 500, 599, 600, 408, 425, 429, 403, 404] {
        server.answer("/oauth/token", status, json!({"error": "invalid_grant"}));
        let error = nyxid
            .refresh(&client(), &"refresh".into())
            .await
            .unwrap_err();
        assert_eq!(error, Error::Unavailable, "{status}");
    }
}

#[tokio::test]
async fn only_bearer_grants_count() {
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    for kind in [json!("DPoP"), json!(""), json!(42), Value::Null] {
        let response = changed("/grant/refresh", &json!({"token_type": kind}));
        server.answer("/oauth/token", 200, response);
        let error = nyxid
            .refresh(&client(), &"refresh".into())
            .await
            .unwrap_err();
        assert_eq!(error, Refusal::Kind.into());
        let (sign_in, query) = start(&nyxid);
        let result = finish(&nyxid, sign_in.memory, &query["state"]).await;
        assert_eq!(result.unwrap_err(), Refusal::Kind.into());
    }
}

#[tokio::test]
async fn an_id_token_needs_a_valid_issue_time() {
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    for (iat, reason) in [
        (json!(now() + 30), Refusal::NotYet),
        (Value::Null, Refusal::Malformed),
    ] {
        let (sign_in, query) = start(&nyxid);
        grant(&server, &query["nonce"], &json!({"iat": iat}));
        let result = finish(&nyxid, sign_in.memory, &query["state"]).await;
        assert_eq!(result.unwrap_err(), reason.into());
    }
}

#[tokio::test]
async fn a_sign_in_from_0_1_still_finishes() {
    // Serialized by 0.1.0 after start_sign_in with a test client.
    const STORED: &str = r#"{"state":"jB_oLxEZ5KUMexbXfXZI9rLESWtSiObKcxy3T8QzMjc","nonce":"GSZKKb63tyOOduQBwVCMYnba6ggJGSzO2iotapu8Ako","verifier":"BFtNOztjYJJeVdu11Eaj_Iw0Y5vHa6hcEaVkiXPibwo","redirect_uri":"https://app.test/callback?from=nyxid"}"#;
    let memory: SignInMemory = serde_json::from_str(STORED).unwrap();
    let saved = serde_json::to_value(&memory).unwrap();
    let old: Value = serde_json::from_str(STORED).unwrap();
    for field in ["state", "nonce", "verifier", "redirect_uri"] {
        assert!(saved[field] == old[field]);
    }
    let server = StandIn::start().await;
    grant(&server, old["nonce"].as_str().unwrap(), &json!({}));
    let signed = finish(&server.nyxid(), memory, old["state"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(signed.person.subject, PERSON);
    let form = &server.asked("/oauth/token")[0].form;
    assert!(form["code_verifier"] == old["verifier"]);
    assert_eq!(form["redirect_uri"], BACK);
}

#[test]
fn an_id_token_can_be_checked_offline() {
    use jsonwebtoken::Algorithm;
    use nyxid_client::{Jwks, verify_id_token};
    let key = Key::first();
    let keys = Jwks::from_json(&key.jwks()).unwrap();
    let hash = URL_SAFE_NO_PAD.encode(&Sha256::digest("access")[..16]);
    let claims = changed("/id_token", &json!({"at_hash": hash, "iat": now() + 5}));
    let verify = |token: &str| {
        verify_id_token(
            token,
            &keys,
            "app",
            &["https://alias.test", ISSUER],
            Some("access"),
            Some("nonce"),
        )
    };
    let signed = key.sign(&claims);
    let id = verify(&signed).unwrap();
    assert_eq!(id.issuer, ISSUER);
    assert_eq!(id.person.subject, PERSON);
    assert_eq!(verify(&key.sign_as(None, &claims)), Ok(id.clone()));
    let bare = changed("/id_token", &json!({"nonce": null, "at_hash": null}));
    assert_eq!(
        verify_id_token(
            &key.sign(&bare),
            &keys,
            "app",
            &[ISSUER],
            Some("access"),
            None
        ),
        Ok(id.clone())
    );
    assert_eq!(
        verify_id_token(
            &key.sign(&example("/id_token")),
            &keys,
            "app",
            &[ISSUER],
            None,
            None
        ),
        Ok(id)
    );
    assert_eq!(
        verify_id_token(&signed, &keys, "different", &[ISSUER], None, None),
        Err(Refusal::Audience.into())
    );
    assert_eq!(
        verify_id_token(&signed, &keys, "app", &["https://other.test"], None, None),
        Err(Refusal::Issuer.into())
    );
    for (token, reason) in [
        (Key::second().sign(&claims), Refusal::UnknownKey),
        (
            Key::second().sign_with(Some("first"), Algorithm::RS256, &claims),
            Refusal::Signature,
        ),
        (
            key.sign_with(Some("first"), Algorithm::RS512, &claims),
            Refusal::Kind,
        ),
        (key.sign_as(Some("at+jwt"), &claims), Refusal::Kind),
        (key.sign(&bare), Refusal::State),
        (key.sign(&example("/id_token")), Refusal::Signature),
    ] {
        assert_eq!(verify(&token), Err(reason.into()));
    }
    for (field, value, reason) in [
        ("sub", json!(""), Refusal::Malformed),
        ("nonce", json!("other"), Refusal::State),
        ("iat", json!(now() + 60), Refusal::NotYet),
        ("nbf", json!(now() + 60), Refusal::NotYet),
        ("exp", json!(now()), Refusal::Expired),
    ] {
        let mut wrong = claims.clone();
        wrong[field] = value;
        assert_eq!(verify(&key.sign(&wrong)), Err(reason.into()), "{field}");
    }
}

#[tokio::test]
async fn a_refresh_reports_the_signed_issuer_and_person() {
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    let claims = changed("/id_token", &json!({"at_hash": null, "nonce": null}));
    let response = changed(
        "/grant/refresh",
        &json!({"id_token": Key::first().sign(&claims)}),
    );
    server.answer("/oauth/token", 200, response);
    let result = nyxid
        .refresh_for(&client(), &"old".into(), PERSON)
        .await
        .unwrap();
    let id = result.id_token.unwrap().unwrap();
    assert_eq!(id.issuer, ISSUER);
    assert_eq!(id.person.subject, PERSON);
    assert_eq!(server.asked("/.well-known/jwks.json").len(), 1);
}

#[tokio::test]
async fn a_failed_id_check_never_hides_rotated_tokens() {
    use jsonwebtoken::Algorithm;
    let server = StandIn::start().await;
    let claims = changed("/id_token", &json!({"at_hash": null}));
    let valid = Key::first().sign(&claims);
    let wrong = Key::second().sign_with(Some("first"), Algorithm::RS256, &claims);
    for (id_token, expected, error) in [
        (json!(valid), OWNER, Refusal::Subject.into()),
        (json!(wrong), PERSON, Refusal::Signature.into()),
        (
            json!(Key::first().sign(&example("/id_token"))),
            PERSON,
            Refusal::Signature.into(),
        ),
        (json!("bad"), PERSON, Refusal::Malformed.into()),
        (json!({}), PERSON, Refusal::Malformed.into()),
        (json!(valid), PERSON, Error::Unavailable),
    ] {
        if error == Error::Unavailable {
            server.answer("/.well-known/jwks.json", 503, "");
        }
        let response = changed(
            "/grant/refresh",
            &json!({
                "id_token": id_token, "refresh_token": "rotated", "access_token": "new-access"
            }),
        );
        server.answer("/oauth/token", 200, response);
        let result = server
            .nyxid()
            .refresh_for(&client(), &"old".into(), expected)
            .await
            .unwrap();
        assert_eq!(result.id_token, Err(error));
        assert!(result.tokens.refresh.unwrap().expose() == "rotated");
        assert!(result.tokens.access.expose() == "new-access");
    }
    assert_eq!(server.asked("/oauth/token").len(), 6);
}

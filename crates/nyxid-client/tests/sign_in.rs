//! Signing in with a browser.

mod support;

use std::{collections::BTreeMap, time::Duration};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::Algorithm;
use nyxid_client::{
    Callback, Error, Expected, Jwks, NyxId, Refusal, SignIn, SignInMemory, SignInRequest, SignedIn,
    verify_id_token,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use support::*;

const BACK: &str = "https://app.test/callback?from=nyxid";

#[tokio::test]
async fn prompt_is_optional_and_appears_only_once() {
    use nyxid_client::Prompt;

    let nyxid = StandIn::start().await.nyxid();
    let request = SignInRequest::new(BACK).scopes(&["email"]);
    for (prompt, suffix) in [
        (None, ""),
        (Some(Prompt::None), "&prompt=none"),
        (Some(Prompt::Login), "&prompt=login"),
        (Some(Prompt::Consent), "&prompt=consent"),
        (Some(Prompt::LoginConsent), "&prompt=login+consent"),
    ] {
        let mut request = request.clone();
        if let Some(prompt) = prompt {
            request = request.prompt(Prompt::None).prompt(prompt);
        }
        let sign_in = nyxid.start_sign_in(&client(), &request);
        let memory = serde_json::to_value(sign_in.memory).unwrap();
        let state = memory["state"].as_str().unwrap();
        let nonce = memory["nonce"].as_str().unwrap();
        let verifier = memory["verifier"].as_str().unwrap();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
        let expected = format!(
            "response_type=code&client_id=app&redirect_uri=https%3A%2F%2Fapp.test%2Fcallback%3Ffrom%3Dnyxid\
             &scope=openid+email&state={state}&nonce={nonce}&code_challenge={challenge}\
             &code_challenge_method=S256{suffix}"
        );
        assert!(sign_in.address.query() == Some(&expected));
    }
}

fn start(nyxid: &NyxId) -> (SignIn, BTreeMap<String, String>) {
    let request = SignInRequest::new(BACK).scopes(&["profile", "openid", "email"]);
    let sign_in = nyxid.start_sign_in(&client(), &request);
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
async fn a_callback_must_name_this_issuer_before_any_request() {
    let server = StandIn::start().await;
    let alias = "https://alias.test";
    let nyxid = server.named(&[ISSUER, alias], &[ISSUER]);
    let (sign_in, query) = start(&nyxid);
    grant(&server, &query["nonce"], &json!({}));
    let state = ("state", query["state"].as_str());
    for issuer in ["https://other.test", "", "https://nyxid.test/"] {
        for result in [("code", "code"), ("error", "access_denied")] {
            let back = callback(&[state, result, ("iss", issuer)]);
            let error = nyxid
                .finish_sign_in(&client(), sign_in.memory.clone(), back)
                .await
                .unwrap_err();
            assert_eq!(error, Refusal::Issuer.into());
        }
    }
    assert!(server.asked("/.well-known/jwks.json").is_empty());
    assert!(server.asked("/oauth/token").is_empty());
    let back = callback(&[state, ("code", "code"), ("iss", alias)]);
    nyxid
        .finish_sign_in(&client(), sign_in.memory, back)
        .await
        .unwrap();
}

#[test]
fn an_id_token_must_name_the_right_authorized_party() {
    let key = Key::first();
    let keys = Jwks::from_json(&key.jwks()).unwrap();
    let expected = Expected {
        client_id: "app",
        issuers: &[ISSUER],
        nonce: Some("nonce"),
        access_token: None,
    };
    let verify = |claims: Value| verify_id_token(&key.sign(&claims), &keys, &expected);
    for change in [
        json!({"aud": ["app", "other"]}),
        json!({"aud": ["app", "other"], "azp": "other"}),
        json!({"azp": "other"}),
        json!({"azp": ""}),
    ] {
        assert_eq!(
            verify(changed("/id_token", &change)),
            Err(Refusal::Audience)
        );
    }
    for invalid in [Value::Null, json!(["app"]), json!(1)] {
        let mut claims = example("/id_token");
        claims["azp"] = invalid;
        assert_eq!(verify(claims), Err(Refusal::Malformed));
    }
    for change in [
        json!({"aud": ["app"]}),
        json!({"azp": "app"}),
        json!({"aud": ["other", "app"], "azp": "app"}),
    ] {
        assert!(verify(changed("/id_token", &change)).is_ok());
    }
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
        ("server_error", useless(503)),
        ("temporarily_unavailable", useless(503)),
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
        (400, r#"{"error":"temporarily_unavailable"}"#, useless(400)),
        (400, r#"{"error":"server_error"}"#, useless(400)),
        (429, "", useless(429)),
        (503, "", useless(503)),
        (200, "{}", useless(200)),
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
    let (tokens, id_token) = nyxid.refresh(&client(), &"r1".into()).await.unwrap();
    assert_eq!(id_token.check(PERSON).await, Ok(None));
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
        Err(useless(503))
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
        assert_eq!(error, useless(status), "{status}");
    }
}

/// NyxID has used up the code or the refresh token by then. So this can never mean that the sign-in is over.
#[tokio::test]
async fn a_grant_that_makes_no_sense_is_no_refusal() {
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    let kind = |kind: Value| changed("/grant/refresh", &json!({ "token_type": kind })).to_string();
    for grant in [
        kind(json!("DPoP")),
        kind(json!("")),
        kind(json!(42)),
        kind(Value::Null),
        changed("/grant/refresh", &json!({ "access_token": null })).to_string(),
        changed("/grant/refresh", &json!({ "expires_in": "soon" })).to_string(),
        "<html>Welcome</html>".into(),
        String::new(),
    ] {
        server.answer("/oauth/token", 200, &grant);
        let renewed = nyxid.refresh(&client(), &"refresh".into()).await;
        assert_eq!(renewed.map(|_| ()), Err(useless(200)), "{grant}");
        let (sign_in, query) = start(&nyxid);
        let signed_in = finish(&nyxid, sign_in.memory, &query["state"]).await;
        assert_eq!(signed_in.map(|_| ()), Err(useless(200)), "{grant}");
    }
}

/// A code counts once. So what its answer is checked with must be there first.
#[tokio::test]
async fn an_outage_of_the_keys_uses_up_no_code() {
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    let (sign_in, query) = start(&nyxid);
    grant(&server, &query["nonce"], &json!({}));
    server.answer("/.well-known/jwks.json", 503, "");
    let failed = finish(&nyxid, sign_in.memory.clone(), &query["state"]).await;
    assert_eq!(failed.map(|_| ()), Err(useless(503)));
    assert_eq!(server.asked("/oauth/token").len(), 0);

    server.recover("/.well-known/jwks.json");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let signed_in = finish(&nyxid, sign_in.memory, &query["state"]).await;
    assert_eq!(signed_in.unwrap().person.subject, PERSON);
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
    let key = Key::first();
    let keys = Jwks::from_json(&key.jwks()).unwrap();
    let hash = URL_SAFE_NO_PAD.encode(&Sha256::digest("access")[..16]);
    let claims = changed("/id_token", &json!({"at_hash": hash, "iat": now() + 5}));
    let expected = Expected {
        client_id: "app",
        issuers: &["https://alias.test", ISSUER],
        nonce: Some("nonce"),
        access_token: Some("access"),
    };
    let verify = |token: &str| verify_id_token(token, &keys, &expected);
    let signed = key.sign(&claims);
    let person = verify(&signed).unwrap();
    assert_eq!(
        (person.subject.as_str(), person.issuer.as_str()),
        (PERSON, ISSUER)
    );
    assert_eq!(person.expires, claims["exp"]);
    assert_eq!(verify(&key.sign_as(None, &claims)), Ok(person.clone()));

    // With new tokens, no nonce comes. The hash of the access token may be missing too.
    let bare = changed(
        "/id_token",
        &json!({"nonce": null, "at_hash": null, "exp": person.expires}),
    );
    let later = Expected {
        nonce: None,
        ..expected.clone()
    };
    let check = |token: &str, expected: Expected<'_>| verify_id_token(token, &keys, &expected);
    assert_eq!(check(&key.sign(&bare), later.clone()), Ok(person.clone()));
    let alone = Expected {
        access_token: None,
        ..later.clone()
    };
    let other = key.sign(&changed("/id_token", &json!({"exp": person.expires})));
    assert_eq!(check(&other, alone), Ok(person));
    assert_eq!(check(&other, later.clone()), Err(Refusal::Signature));

    // An empty name matches nothing, not even an empty name in the token.
    let nobody = key.sign(&changed("/id_token", &json!({"aud": "", "at_hash": hash})));
    let nowhere = key.sign(&changed("/id_token", &json!({"iss": "", "at_hash": hash})));
    for (token, client_id) in [(&signed, "different"), (&signed, ""), (&nobody, "")] {
        let expected = Expected {
            client_id,
            ..expected.clone()
        };
        assert_eq!(check(token, expected), Err(Refusal::Audience));
    }
    let without = key.sign(&changed(
        "/id_token",
        &json!({"nonce": "", "at_hash": hash}),
    ));
    let lost = Expected {
        nonce: Some(""),
        ..expected.clone()
    };
    assert_eq!(check(&without, lost), Err(Refusal::State));
    for issuers in [&["https://other.test"][..], &[], &[""], &["", ISSUER]] {
        let expected = Expected {
            issuers,
            ..expected.clone()
        };
        assert_eq!(check(&nowhere, expected), Err(Refusal::Issuer));
    }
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
        assert_eq!(verify(&token), Err(reason));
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
        assert_eq!(verify(&key.sign(&wrong)), Err(reason), "{field}");
    }
}

/// NyxID's answer with new tokens and this beside them.
fn renewed(id_token: Value) -> Value {
    let new = json!({
        "id_token": id_token, "refresh_token": "rotated", "access_token": "new-access"
    });
    changed("/grant/refresh", &new)
}

/// The old refresh token is used up. So the new one must reach the app before anything that can fail.
#[tokio::test]
async fn new_tokens_wait_for_nothing() {
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    let claims = changed("/id_token", &json!({"at_hash": null, "nonce": null}));
    let token = json!(Key::first().sign(&claims));
    server.answer("/oauth/token", 200, renewed(token));
    server.answer("/.well-known/jwks.json", 503, "");
    let (tokens, id_token) = nyxid.refresh(&client(), &"old".into()).await.unwrap();
    assert_eq!(tokens.refresh.unwrap().expose(), "rotated");
    assert_eq!(tokens.access.expose(), "new-access");
    assert_eq!(server.asked("/.well-known/jwks.json").len(), 0);

    // An outage decides nothing, and the check can come again when it is over.
    assert_eq!(id_token.check(PERSON).await, Err(useless(503)));
    server.recover("/.well-known/jwks.json");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let person = id_token.check(PERSON).await.unwrap().unwrap();
    assert_eq!(
        (person.subject.as_str(), person.issuer.as_str()),
        (PERSON, ISSUER)
    );
    assert_eq!(id_token.check(OWNER).await, Err(Refusal::Subject.into()));
    assert_eq!(server.asked("/oauth/token").len(), 1);
}

#[tokio::test]
async fn a_wrong_id_token_never_hides_new_tokens() {
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    let claims = changed("/id_token", &json!({"at_hash": null}));
    let valid = Key::first().sign(&claims);
    let forged = Key::second().sign_with(Some("first"), Algorithm::RS256, &claims);
    let with = |changes: Value| {
        let mut claims = claims.clone();
        for (name, value) in changes.as_object().unwrap() {
            claims[name] = value.clone();
        }
        json!(Key::first().sign(&claims))
    };
    for (id_token, subject, refusal) in [
        (json!(valid), OWNER, Refusal::Subject),
        (json!(valid), "", Refusal::Subject),
        (json!(forged), PERSON, Refusal::Signature),
        // It belongs to another access token.
        (
            json!(Key::first().sign(&example("/id_token"))),
            PERSON,
            Refusal::Signature,
        ),
        (
            with(json!({"iss": "https://other.test"})),
            PERSON,
            Refusal::Issuer,
        ),
        (
            with(json!({"aud": "another-app"})),
            PERSON,
            Refusal::Audience,
        ),
        (with(json!({"exp": now() - 1})), PERSON, Refusal::Expired),
        (with(json!({"sub": ""})), "", Refusal::Malformed),
        (json!("bad"), PERSON, Refusal::Malformed),
        (json!({}), PERSON, Refusal::Malformed),
    ] {
        server.answer("/oauth/token", 200, renewed(id_token));
        let (tokens, id_token) = nyxid.refresh(&client(), &"old".into()).await.unwrap();
        assert_eq!(id_token.check(subject).await, Err(refusal.into()));
        assert_eq!(tokens.refresh.unwrap().expose(), "rotated");
        assert_eq!(tokens.access.expose(), "new-access");
    }
}

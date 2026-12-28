//! One NyxID with two names, as while it moves to another address.

mod support;

use std::collections::BTreeMap;

use nyxid_client::{
    Accepted, Callback, Error, InMemory, NyxId, Refusal, SettingsError, SignInRequest,
};
use serde_json::{Value, json};
use support::*;

const OTHER: &str = "https://new.nyxid.test";
const STRANGER: &str = "https://other.test";

fn both(stand_in: &StandIn) -> NyxId {
    stand_in.named(&[ISSUER, OTHER], &[ISSUER, OTHER])
}

fn app() -> Accepted {
    Accepted::clients(["app"])
}

fn signed(path: &str, changes: &Value) -> String {
    Key::first().sign(&changed(path, changes))
}

/// The same person, whatever name NyxID and its audience have in the token.
#[tokio::test]
async fn an_access_token_counts_under_each_name() {
    let stand_in = StandIn::start().await;
    let (one, both) = (stand_in.nyxid(), both(&stand_in));
    let read = async |nyxid: &NyxId, issuer: &str, audience: &str| {
        let token = signed("/access/person", &json!({ "iss": issuer, "aud": audience }));
        let read = nyxid.access_token(&app(), &token).await;
        read.map(|token| token.person().map(str::to_owned))
    };
    let person = Ok(Some(PERSON.to_owned()));
    let (issuer, audience) = (Err(Refusal::Issuer.into()), Err(Refusal::Audience.into()));
    assert_eq!(read(&one, ISSUER, ISSUER).await, person);
    assert_eq!(read(&one, OTHER, ISSUER).await, issuer);
    assert_eq!(read(&one, ISSUER, OTHER).await, audience);
    for (iss, aud) in [
        (ISSUER, ISSUER),
        (OTHER, OTHER),
        (OTHER, ISSUER),
        (ISSUER, OTHER),
    ] {
        assert_eq!(read(&both, iss, aud).await, person, "{iss} {aud}");
    }
    // Each list is for its own claim.
    let mixed = stand_in.named(&[OTHER], &[ISSUER]);
    assert_eq!(read(&mixed, OTHER, ISSUER).await, person);
    assert_eq!(read(&mixed, ISSUER, ISSUER).await, issuer);
    assert_eq!(read(&mixed, OTHER, OTHER).await, audience);
    assert_eq!(read(&both, STRANGER, OTHER).await, issuer);
    let list = signed("/access/person", &json!({ "iss": [ISSUER, OTHER] }));
    let refused = both.access_token(&app(), &list).await.unwrap_err();
    assert_eq!(refused, Refusal::Malformed.into());
    assert_eq!(read(&both, OTHER, STRANGER).await, audience);
    // It is still a token for one of your own clients only.
    let foreign = json!({ "iss": OTHER, "aud": OTHER, "client_id": "another-app" });
    let foreign = signed("/access/person", &foreign);
    let refused = both.access_token(&app(), &foreign).await.unwrap_err();
    assert_eq!(refused, Refusal::Client.into());
}

/// Its audience is that of the service. A second name of NyxID changes nothing there.
#[tokio::test]
async fn an_identity_is_the_same_under_each_name() {
    let stand_in = StandIn::start().await;
    let both = both(&stand_in);
    let (old, new) = (
        signed("/identity/person", &json!({})),
        signed("/identity/person", &json!({ "iss": OTHER })),
    );
    let mut read = vec![];
    for token in [&old, &new] {
        let identity = both.identity(&[service()], token).await.unwrap();
        read.push(identity.repeatable());
    }
    assert_eq!(read[0].person(), Some(PERSON));
    assert_eq!(
        (&read[0].subject, &read[0].caller),
        (&read[1].subject, &read[1].caller)
    );
    for (claims, expected) in [
        (json!({ "iss": STRANGER }), Refusal::Issuer),
        (json!({ "iss": [ISSUER] }), Refusal::Malformed),
        (json!({ "aud": OTHER }), Refusal::Audience),
    ] {
        let token = signed("/identity/person", &claims);
        let refused = both.identity(&[service()], &token).await.unwrap_err();
        assert_eq!(refused, expected.into(), "{claims}");
    }
}

/// While the settings change, replicas run that know other names, or have them in another order.
#[tokio::test]
async fn an_identity_counts_once_on_all_replicas_together() {
    let stand_in = StandIn::start().await;
    let knows = |names: &[&str]| stand_in.named(names, &[ISSUER]);
    let (old, new) = (knows(&[ISSUER]), knows(&[OTHER]));
    let (old_first, new_first) = (knows(&[ISSUER, OTHER]), knows(&[OTHER, ISSUER]));
    let seen = InMemory::default();
    let use_it = async |nyxid: &NyxId, token: &str| {
        let assertion = nyxid.identity(&[service()], token).await?;
        assertion.once(&seen).await.map(|_| ())
    };
    let again: Result<(), Error> = Err(Refusal::Again.into());
    for (name, replicas) in [
        (ISSUER, [&old, &old_first, &new_first]),
        (OTHER, [&new_first, &old_first, &new]),
    ] {
        let token = signed("/identity/person", &json!({ "iss": name }));
        let [first, others @ ..] = replicas;
        assert_eq!(use_it(first, &token).await, Ok(()), "{name}");
        for other in others {
            assert_eq!(use_it(other, &token).await, again, "{name}");
        }
    }
}

#[tokio::test]
async fn somebody_signs_in_under_each_name() {
    let stand_in = StandIn::start().await;
    let nyxid = both(&stand_in);
    for (issuer, expected) in [
        (ISSUER, Ok(PERSON.to_owned())),
        (OTHER, Ok(PERSON.to_owned())),
        (STRANGER, Err(Refusal::Issuer.into())),
    ] {
        let request = SignInRequest::new("https://app.test/callback");
        let sign_in = nyxid.start_sign_in(&client(), &request);
        let query: BTreeMap<_, _> = sign_in.address.query_pairs().into_owned().collect();
        let claims = json!({ "iss": issuer, "nonce": query["nonce"], "at_hash": null });
        let granted = json!({ "id_token": signed("/id_token", &claims) });
        stand_in.answer("/oauth/token", 200, changed("/grant/sign_in", &granted));
        let back = [("code", "code"), ("state", &query["state"])];
        let back = serde_urlencoded::to_string(back).unwrap();
        let back: Callback = serde_urlencoded::from_str(&back).unwrap();
        let signed_in = nyxid.finish_sign_in(&client(), sign_in.memory, back).await;
        let signed_in = signed_in.map(|signed_in| {
            assert_eq!(signed_in.person.issuer, issuer);
            signed_in.person.subject
        });
        assert_eq!(signed_in, expected, "{issuer}");
    }
}

/// These answers come from the address of NyxID itself, so their issuer decides nothing.
#[tokio::test]
async fn an_answer_counts_under_each_name() {
    let stand_in = StandIn::start().await;
    let nyxid = both(&stand_in);
    let token = signed("/access/person", &json!({ "iss": OTHER, "aud": OTHER }));
    let token = nyxid.access_token(&app(), &token).await.unwrap();
    for issuer in [ISSUER, OTHER] {
        let named = json!({ "iss": issuer });
        let answer = changed("/introspection/access_token", &named);
        stand_in.answer("/oauth/introspect", 200, answer);
        assert!(nyxid.confirm(&client(), &token).await.is_ok(), "{issuer}");
        let answer = changed("/introspection/agent_key", &named);
        stand_in.answer("/oauth/introspect", 200, answer);
        let key = nyxid.agent_key(&client(), &service(), "nyxid_ag_x").await;
        assert_eq!(key.unwrap().agent.key.unwrap().id, "key", "{issuer}");
    }
}

/// Without a list, its name is its address, whether that ends with a slash or not.
#[tokio::test]
async fn its_first_name_is_its_address() {
    let stand_in = StandIn::start().await;
    let address = stand_in.url.as_str();
    let builder = NyxId::builder(format!("{address}/")).transport(stand_in.clone());
    let nyxid = builder.build().unwrap();
    for (name, expected) in [
        (address, Ok(())),
        (&format!("{address}/"), Err(Refusal::Issuer.into())),
        (ISSUER, Err(Refusal::Issuer.into())),
    ] {
        let token = signed("/access/person", &json!({ "iss": name, "aud": address }));
        let read = nyxid.access_token(&app(), &token).await.map(|_| ());
        assert_eq!(read, expected, "{name}");
    }
    // A list is complete. What is not in it does not count, not even the address.
    let nyxid = stand_in.named(&[ISSUER], &[ISSUER]);
    let token = signed("/access/person", &json!({ "iss": address, "aud": ISSUER }));
    let refused = nyxid.access_token(&app(), &token).await.unwrap_err();
    assert_eq!(refused, Refusal::Issuer.into());
    let token = signed("/access/person", &json!({ "iss": ISSUER, "aud": address }));
    let refused = nyxid.access_token(&app(), &token).await.unwrap_err();
    assert_eq!(refused, Refusal::Audience.into());
}

#[tokio::test]
async fn a_list_without_a_name_is_refused() {
    let stand_in = StandIn::start().await;
    let build = |builder: nyxid_client::Builder| builder.build().map(|_| ());
    assert_eq!(build(stand_in.builder()), Ok(()));
    for names in [vec![], vec![""], vec![OTHER, ""]] {
        let issuers = stand_in.builder().issuers(names.clone());
        assert_eq!(build(issuers), Err(SettingsError::Empty), "{names:?}");
        let audiences = stand_in.builder().audiences(names.clone());
        assert_eq!(build(audiences), Err(SettingsError::Empty), "{names:?}");
    }
}

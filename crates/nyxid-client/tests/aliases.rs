//! One NyxID with two names, as while it moves to another address.

mod support;

use std::collections::BTreeMap;

use nyxid_client::{
    Accepted, Aliases, Callback, Error, InMemory, NyxId, Refusal, Settings, SettingsError,
    SignInRequest,
};
use serde_json::{Value, json};
use support::*;

const OTHER: &str = "https://new.nyxid.test";
const STRANGER: &str = "https://other.test";

fn both(stand_in: &StandIn) -> NyxId {
    let settings = stand_in.nyxid().settings().clone();
    let aliases = Aliases {
        issuers: vec![OTHER.into()],
        audiences: vec![OTHER.into()],
    };
    stand_in.configured(settings, aliases)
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
    let knows = |names: &[&str]| {
        let mut issuers: Vec<String> = names.iter().map(|&name| name.into()).collect();
        let mut settings = stand_in.nyxid().settings().clone();
        settings.issuer = issuers.remove(0);
        let aliases = Aliases {
            issuers,
            ..Aliases::default()
        };
        stand_in.configured(settings, aliases)
    };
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
        let request = SignInRequest {
            redirect_uri: "https://app.test/callback",
            scopes: &[],
        };
        let sign_in = nyxid.start_sign_in(&client(), &request).unwrap();
        let query: BTreeMap<_, _> = sign_in.address.query_pairs().into_owned().collect();
        let claims = json!({ "iss": issuer, "nonce": query["nonce"], "at_hash": null });
        let granted = json!({ "id_token": signed("/id_token", &claims) });
        stand_in.answer("/oauth/token", 200, changed("/grant/sign_in", &granted));
        let back = [("code", "code"), ("state", &query["state"])];
        let back = serde_urlencoded::to_string(back).unwrap();
        let back: Callback = serde_urlencoded::from_str(&back).unwrap();
        let signed_in = nyxid.finish_sign_in(&client(), sign_in.memory, back).await;
        let signed_in = signed_in.map(|signed_in| {
            assert_eq!(signed_in.issuer, issuer);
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

#[test]
fn an_empty_name_is_refused() {
    let new = |aliases| {
        let settings = Settings::at("https://nyxid.test");
        NyxId::with_aliases(settings, aliases).map(|_| ())
    };
    #[cfg(feature = "reqwest")]
    assert_eq!(new(Aliases::default()), Ok(()));
    #[cfg(not(feature = "reqwest"))]
    assert_eq!(new(Aliases::default()), Err(SettingsError::Http));
    let empty = || vec![OTHER.to_owned(), String::new()];
    for aliases in [
        Aliases {
            issuers: empty(),
            ..Aliases::default()
        },
        Aliases {
            audiences: empty(),
            ..Aliases::default()
        },
    ] {
        assert_eq!(new(aliases), Err(SettingsError::Empty));
    }
}

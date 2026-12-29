//! What must not count.

mod support;

use std::time::Duration;

use jsonwebtoken::Algorithm;
use nyxid_client::{
    Accepted, Check, Client, Error, InMemory, NoAnswer, NyxId, Refusal, Role, SeenOnce, Service,
    SettingsError, SignInRequest, StoreUnavailable,
};
use serde_json::{Value, json};
use support::*;

async fn identity(nyxid: &NyxId, token: &str) -> Result<(), Error> {
    nyxid.identity(&[service()], token).await.map(|_| ())
}

async fn access(nyxid: &NyxId, token: &str) -> Result<(), Error> {
    nyxid
        .access_token(&Accepted::clients(["app"]), token)
        .await
        .map(|_| ())
}

#[tokio::test]
async fn an_identity_counts_only_for_this_service_and_moment() {
    let nyxid = StandIn::start().await.nyxid();
    let cases = [
        (json!({}), None),
        (
            json!({ "nyx_service_id": "other" }),
            Some(Refusal::Audience),
        ),
        (
            json!({ "aud": "https://other.test" }),
            Some(Refusal::Audience),
        ),
        (
            json!({ "aud": ["https://app.test", "https://other.test"] }),
            Some(Refusal::Malformed),
        ),
        (
            json!({ "iss": "https://other.test" }),
            Some(Refusal::Issuer),
        ),
        (json!({ "exp": now() }), Some(Refusal::Expired)),
        (json!({ "exp": now() - 1 }), Some(Refusal::Expired)),
        (json!({ "nbf": now() + 30 }), Some(Refusal::NotYet)),
        (
            json!({ "nbf": now() + 30 + i64::MAX / 2 }),
            Some(Refusal::NotYet),
        ),
        (json!({ "exp": null }), Some(Refusal::Malformed)),
        (json!({ "sub": null }), Some(Refusal::Malformed)),
        (json!({ "sub": "" }), Some(Refusal::Malformed)),
        (json!({ "jti": null }), Some(Refusal::Malformed)),
        (json!({ "nyx_service_id": null }), Some(Refusal::Malformed)),
        (json!({ "token_type": "access" }), Some(Refusal::Kind)),
        (json!({ "api_key_id": "key" }), Some(Refusal::Contradiction)),
        (
            json!({ "principal_kind": "robot" }),
            Some(Refusal::Contradiction),
        ),
        (
            json!({ "principal_kind": null, "api_key_id": "key", "owner_sub": OWNER }),
            Some(Refusal::Contradiction),
        ),
    ];
    for (changes, expected) in cases {
        let token = Key::first().sign(&changed("/identity/person", &changes));
        assert_eq!(
            identity(&nyxid, &token).await,
            expected.map_or(Ok(()), |why| Err(why.into())),
            "{changes}"
        );
    }
}

/// Two services with other audiences. Each id counts only with its own audience.
#[tokio::test]
async fn services_do_not_mix() {
    let nyxid = StandIn::start().await.nyxid();
    let other = Service {
        id: "other".into(),
        audience: "https://other.test".into(),
    };
    let read = async |id: &str, audience: &str| {
        let claims = changed(
            "/identity/person",
            &json!({ "nyx_service_id": id, "aud": audience }),
        );
        let assertion = nyxid
            .identity(&[service(), other.clone()], &Key::first().sign(&claims))
            .await;
        assertion.map(|assertion| assertion.repeatable().service)
    };
    assert_eq!(
        read("service", "https://app.test").await,
        Ok("service".into())
    );
    assert_eq!(
        read("other", "https://other.test").await,
        Ok("other".into())
    );
    assert_eq!(
        read("service", "https://other.test").await,
        Err(Refusal::Audience.into())
    );
    assert_eq!(
        read("other", "https://app.test").await,
        Err(Refusal::Audience.into())
    );
    let token = Key::first().sign(&example("/identity/person"));
    assert_eq!(
        nyxid.identity(&[], &token).await.unwrap_err(),
        Refusal::Audience.into()
    );
}

#[tokio::test]
async fn a_listed_client_keeps_its_delegated_holder() {
    let nyxid = StandIn::start().await.nyxid();
    let claims = changed(
        "/access/delegated",
        &json!({"client_id": "app", "delegation_origin": "oauth"}),
    );
    let signed = Key::first().sign(&claims);
    let token = nyxid
        .access_token(&Accepted::clients(["app"]), &signed)
        .await
        .unwrap();
    assert_eq!(token.holder, nyxid_client::Holder::Delegated);
    assert_eq!(token.client.as_deref(), Some("app"));
    assert_eq!(token.person(), None);
    assert_eq!(
        nyxid
            .access_token(&Accepted::default(), &signed)
            .await
            .unwrap_err(),
        Refusal::Client.into()
    );
}

#[tokio::test]
async fn an_access_token_counts_only_for_accepted_clients() {
    let nyxid = StandIn::start().await.nyxid();
    let cases = [
        (json!({}), None),
        (json!({ "client_id": "another-app" }), Some(Refusal::Client)),
        (json!({ "client_id": null }), Some(Refusal::Client)),
        // A service account counts by its own id, whatever client it names.
        (json!({ "sa": true }), Some(Refusal::Client)),
        (json!({ "token_type": "refresh" }), Some(Refusal::Kind)),
        (json!({ "token_type": null }), Some(Refusal::Malformed)),
        (json!({ "assistant_forward": true }), Some(Refusal::Kind)),
        (json!({ "cnf": { "jkt": "x" } }), Some(Refusal::Kind)),
        (json!({ "cnf": {} }), Some(Refusal::Kind)),
        (json!({ "sa": "yes" }), Some(Refusal::Malformed)),
        (json!({ "name": 7 }), None),
        (json!({ "aud": "app" }), Some(Refusal::Audience)),
        (
            json!({ "authorization_details": [{ "type": "one_answer" }] }),
            Some(Refusal::Limited),
        ),
        (
            json!({ "authorization_details": "one_answer" }),
            Some(Refusal::Malformed),
        ),
        (
            json!({ "authorization_details": ["one_answer"] }),
            Some(Refusal::Malformed),
        ),
        (json!({ "authorization_details": [] }), None),
        (json!({ "authorization_details": null }), None),
    ];
    for (changes, expected) in cases {
        let token = Key::first().sign(&changed("/access/person", &changes));
        assert_eq!(
            access(&nyxid, &token).await,
            expected.map_or(Ok(()), |why| Err(why.into())),
            "{changes}"
        );
    }
    assert_eq!(
        nyxid
            .access_token(
                &Accepted::default(),
                &Key::first().sign(&example("/access/person"))
            )
            .await
            .unwrap_err(),
        Refusal::Client.into()
    );
    // One kind of token never passes for the other.
    assert!(
        access(&nyxid, &Key::first().sign(&example("/identity/person")))
            .await
            .is_err()
    );
    assert!(
        identity(&nyxid, &Key::first().sign(&example("/access/person")))
            .await
            .is_err()
    );
}

/// A token that is good for one thing reaches only a server that reads for what, and only if NyxID names
/// the same thing now.
#[tokio::test]
async fn a_limited_token_never_looks_like_an_ordinary_one() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let limits = json!([{ "type": "one_answer", "answer": 7 }]);
    let read = async |changes: Value, limited: bool| {
        let mut accepted = Accepted::clients(["app"]);
        accepted.limited = limited;
        let token = Key::first().sign(&changed("/access/person", &changes));
        nyxid.access_token(&accepted, &token).await
    };
    let signed = json!({ "authorization_details": limits });
    let good = read(signed.clone(), true).await.unwrap();
    assert_eq!(json!(good.details), limits);
    assert_eq!(
        read(signed, false).await.unwrap_err(),
        Refusal::Limited.into()
    );
    let ordinary = read(json!({}), true).await.unwrap();
    assert!(ordinary.details.is_empty());
    // Another client's token is refused for that reason, whatever it is good for.
    let other = json!({ "client_id": "another-app", "authorization_details": limits });
    assert_eq!(read(other, true).await.unwrap_err(), Refusal::Client.into());

    let confirm = async |token, said: Value| {
        let said = json!({ "authorization_details": said });
        let said = changed("/introspection/access_token", &said);
        stand_in.answer("/oauth/introspect", 200, said);
        nyxid.confirm(&client(), token).await.map(|_| ())
    };
    let limited = Err(Refusal::Limited.into());
    assert_eq!(confirm(&good, limits.clone()).await, Ok(()));
    assert_eq!(confirm(&good, Value::Null).await, limited);
    assert_eq!(confirm(&good, json!([])).await, limited);
    let more =
        json!([{ "type": "one_answer", "answer": 7 }, { "type": "one_answer", "answer": 8 }]);
    assert_eq!(confirm(&good, more).await, limited);
    let another = json!([{ "type": "one_answer", "answer": 8 }]);
    assert_eq!(confirm(&good, another).await, limited);
    assert_eq!(
        confirm(&good, json!("one_answer")).await,
        Err(Refusal::Malformed.into())
    );
    assert_eq!(confirm(&ordinary, Value::Null).await, Ok(()));
    assert_eq!(confirm(&ordinary, json!([])).await, Ok(()));
    assert_eq!(confirm(&ordinary, limits.clone()).await, limited);
}

#[tokio::test]
async fn only_nyxids_own_signature_counts() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let claims = example("/identity/person");
    let good = Key::first().sign(&claims);
    assert_eq!(identity(&nyxid, &good).await, Ok(()));

    // Signed by someone else under the name of NyxID's key.
    let forged = Key::second().sign_with(Some("first"), Algorithm::RS256, &claims);
    assert_eq!(
        identity(&nyxid, &forged).await,
        Err(Refusal::Signature.into())
    );
    let unknown = Key::second().sign(&claims);
    assert_eq!(
        identity(&nyxid, &unknown).await,
        Err(Refusal::UnknownKey.into())
    );
    let nameless = Key::first().sign_with(None, Algorithm::RS256, &claims);
    assert_eq!(
        identity(&nyxid, &nameless).await,
        Err(Refusal::Malformed.into())
    );
    let other = Key::first().sign_with(Some("first"), Algorithm::RS512, &claims);
    assert_eq!(identity(&nyxid, &other).await, Err(Refusal::Kind.into()));
    let kind = Key::first().sign_as(Some("at+jwt"), &claims);
    assert_eq!(identity(&nyxid, &kind).await, Err(Refusal::Kind.into()));

    // Changed after it was signed.
    let mut parts: Vec<&str> = good.split('.').collect();
    let someone_else = Key::second().sign(&changed("/identity/person", &json!({ "sub": OWNER })));
    parts[1] = someone_else.split('.').nth(1).unwrap();
    assert_eq!(
        identity(&nyxid, &parts.join(".")).await,
        Err(Refusal::Signature.into())
    );

    // `{"alg":"none"}`, `{"alg":"HS256"}` and things that are no token.
    let body = good.split('.').nth(1).unwrap();
    for token in [
        format!("eyJhbGciOiJub25lIn0.{body}."),
        format!("eyJhbGciOiJIUzI1NiIsImtpZCI6ImZpcnN0In0.{body}.AAAA"),
        String::new(),
        "..".into(),
        "a.b.c".into(),
        "x".repeat(20_000),
    ] {
        assert!(
            matches!(identity(&nyxid, &token).await, Err(Error::Refused(_))),
            "{token:.40}"
        );
    }
    // Nothing of this led to more than the two questions for keys: the first one, and none for the
    // unknown key right after it.
    assert_eq!(stand_in.asked("/.well-known/jwks.json").len(), 1);
}

#[tokio::test]
async fn an_identity_counts_once() {
    let nyxid = StandIn::start().await.nyxid();
    let seen = InMemory::default();
    let token = Key::first().sign(&example("/identity/person"));
    let use_it = async || {
        nyxid
            .identity(&[service()], &token)
            .await
            .unwrap()
            .once(&seen)
            .await
            .map(|_| ())
    };
    assert_eq!(use_it().await, Ok(()));
    assert_eq!(use_it().await, Err(Refusal::Again.into()));
    // The same id at another service of the same server is another token.
    let other = Service {
        id: "other".into(),
        audience: "https://app.test".into(),
    };
    let elsewhere = Key::first().sign(&changed(
        "/identity/person",
        &json!({ "nyx_service_id": "other" }),
    ));
    assert!(
        nyxid
            .identity(&[other], &elsewhere)
            .await
            .unwrap()
            .once(&seen)
            .await
            .is_ok()
    );

    // If nobody knows whether it was used, it does not count. That is no outage of NyxID.
    struct Away;
    impl SeenOnce for Away {
        async fn claim(&self, id: &str, until: i64) -> Result<bool, StoreUnavailable> {
            assert!(id.len() == 64 && until > now() + 60);
            Err(StoreUnavailable)
        }
    }
    let claims = changed("/identity/person", &json!({ "jti": "original-replay-id" }));
    let token = Key::first().sign(&claims);
    let assertion = nyxid.identity(&[service()], &token).await.unwrap();
    assert_eq!(assertion.replay_id(), "original-replay-id");
    assert_eq!(assertion.service(), service().id);
    assert_eq!(assertion.issued(), claims["iat"].as_i64());
    assert_eq!(assertion.expires(), claims["exp"]);
    assert!(!format!("{assertion:?}").contains("original-replay-id"));
    assert_eq!(assertion.once(&Away).await, Err(Error::Store));
}

#[tokio::test(flavor = "multi_thread")]
async fn of_many_at_once_one_wins() {
    let nyxid = StandIn::start().await.nyxid();
    let seen = std::sync::Arc::new(InMemory::default());
    let token = Key::first().sign(&example("/identity/person"));
    let tries: Vec<_> = (0..50)
        .map(|_| {
            let (nyxid, seen, token) = (nyxid.clone(), seen.clone(), token.clone());
            tokio::spawn(async move {
                nyxid
                    .identity(&[service()], &token)
                    .await
                    .unwrap()
                    .once(&*seen)
                    .await
                    .is_ok()
            })
        })
        .collect();
    let mut won = 0;
    for one in tries {
        won += usize::from(one.await.unwrap());
    }
    assert_eq!(won, 1);
}

#[tokio::test]
async fn keys_are_asked_for_together_and_can_be_forgotten() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let asked = || stand_in.asked("/.well-known/jwks.json").len();
    let token = Key::first().sign(&example("/identity/person"));
    stand_in.slow("/.well-known/jwks.json", Duration::from_millis(100));
    let all = (0..20).map(|_| {
        let (nyxid, token) = (nyxid.clone(), token.clone());
        tokio::spawn(async move { identity(&nyxid, &token).await })
    });
    for one in all.collect::<Vec<_>>() {
        assert_eq!(one.await.unwrap(), Ok(()));
    }
    assert_eq!(asked(), 1);

    // NyxID withdraws the first key.
    stand_in.publish(&[Key::second()]);
    assert_eq!(identity(&nyxid, &token).await, Ok(()));
    nyxid.forget_keys();
    assert_eq!(
        identity(&nyxid, &token).await,
        Err(Refusal::UnknownKey.into())
    );
    assert_eq!(
        identity(&nyxid, &Key::second().sign(&example("/identity/person"))).await,
        Ok(())
    );
    assert_eq!(asked(), 2);
}

/// The known keys still count for a while in an outage. Whoever asks for them hears about it at once.
#[tokio::test]
async fn whether_the_keys_can_be_had_is_asked_anew() {
    const PATH: &str = "/.well-known/jwks.json";
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let asked = || stand_in.asked(PATH).len();
    assert_eq!(nyxid.check_keys().await, Ok(()));
    stand_in.answer(PATH, 503, "");
    // They have just come. Many who ask at once cost NyxID nothing.
    assert_eq!(nyxid.check_keys().await, Ok(()));
    assert_eq!(asked(), 1);
    tokio::time::sleep(Duration::from_millis(5100)).await;
    assert_eq!(nyxid.check_keys().await, Err(useless(503)));
    let token = Key::first().sign(&example("/identity/person"));
    assert_eq!(identity(&nyxid, &token).await, Ok(()));
    assert_eq!(asked(), 2);

    stand_in.recover(PATH);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(nyxid.check_keys().await, Ok(()));
    assert_eq!(asked(), 3);
}

/// A caller who does not wait for the answer must not cost the others anything.
#[tokio::test]
async fn who_leaves_early_does_not_make_nyxid_say_it_again() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let asked = || stand_in.asked("/.well-known/jwks.json").len();
    let hurry = async |token: &str| {
        let wait = tokio::time::timeout(Duration::from_millis(20), identity(&nyxid, token));
        wait.await.ok()
    };
    stand_in.slow("/.well-known/jwks.json", Duration::from_millis(300));
    let token = Key::first().sign(&example("/identity/person"));
    for _ in 0..5 {
        assert_eq!(hurry(&token).await, None);
    }
    // The answer comes although nobody waits for it.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(hurry(&token).await, Some(Ok(())));
    assert_eq!(asked(), 1);

    // Now the known keys are old enough to ask about a new one. Anybody can make up any number of names.
    tokio::time::sleep(Duration::from_millis(5000)).await;
    for name in 0..30 {
        let claims = example("/identity/person");
        let made_up =
            Key::first().sign_with(Some(&format!("made-up-{name}")), Algorithm::RS256, &claims);
        hurry(&made_up).await;
    }
    assert_eq!(asked(), 2);
}

/// Made-up agent keys take the time of NyxID, and not the room of the people who are signed in.
#[tokio::test]
async fn made_up_agent_keys_hold_up_nobody_else() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    stand_in.slow("/oauth/introspect", Duration::from_secs(3));
    stand_in.answer("/oauth/token", 200, example("/grant/refresh"));
    for name in 0..100 {
        let nyxid = nyxid.clone();
        tokio::spawn(async move {
            let key = format!("nyxid_ag_{name}");
            nyxid.agent_key(&client(), &service(), &key).await.is_ok()
        });
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let others = async {
        nyxid.refresh(&client(), &"token".into()).await.map(drop)?;
        identity(&nyxid, &Key::first().sign(&example("/identity/person"))).await
    };
    let quick = tokio::time::timeout(Duration::from_secs(1), others).await;
    assert_eq!(quick, Ok(Ok(())));
    // The rest of them wait here, and not at NyxID.
    assert!(stand_in.asked("/oauth/introspect").len() <= 32);
}

/// Whoever finds no room hears it soon, and NyxID never sees their question.
#[tokio::test]
async fn a_question_without_room_is_never_sent() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    stand_in.slow("/oauth/token", Duration::from_secs(60));
    let ask = || {
        let nyxid = nyxid.clone();
        tokio::spawn(async move { nyxid.refresh(&client(), &"token".into()).await.map(|_| ()) })
    };
    let first: Vec<_> = (0..32).map(|_| ask()).collect();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(ask().await.unwrap(), Err(Error::Busy));
    for asked in first {
        assert_eq!(asked.await.unwrap(), Err(NoAnswer::TooSlow.into()));
    }
    assert_eq!(stand_in.asked("/oauth/token").len(), 32);
}

/// Four times as many questions come as NyxID can answer in time. It still answers as many as before, and
/// nobody hears that it is silent.
#[tokio::test]
async fn a_crowd_that_lasts_still_gets_answers() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    stand_in.slow("/oauth/token", Duration::from_millis(250));
    stand_in.answer("/oauth/token", 200, example("/grant/refresh"));
    let mut all = Vec::new();
    let mut tick = tokio::time::interval(Duration::from_millis(2));
    for _ in 0..1500 {
        tick.tick().await;
        let nyxid = nyxid.clone();
        all.push(tokio::spawn(async move {
            nyxid.refresh(&client(), &"token".into()).await.map(|_| ())
        }));
    }
    let mut said = Vec::new();
    for one in all {
        said.push(one.await.unwrap());
    }
    let silent = |said: &&Result<(), Error>| matches!(said, Err(Error::Unavailable(_)));
    assert_eq!(said.iter().find(silent), None);
    // Those who came last, when others had waited for seconds.
    let last = &said[1000..];
    assert!(last.contains(&Ok(())) && last.contains(&Err(Error::Busy)));
}

#[tokio::test]
async fn a_token_may_name_many_services() {
    let nyxid = StandIn::start().await.nyxid();
    let services = |count: usize| vec![PERSON; count];
    for (count, expected) in [(1000, Ok(())), (2000, Err(Refusal::Malformed.into()))] {
        let many = json!({ "allowed_service_ids": services(count) });
        let token = Key::first().sign(&changed("/access/person", &many));
        assert_eq!(access(&nyxid, &token).await, expected, "{}", token.len());
    }
}

/// NyxID signs with a new key. A server that has just read the old ones must not refuse it for long.
#[tokio::test]
async fn a_new_key_counts_within_seconds() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    assert_eq!(
        identity(&nyxid, &Key::first().sign(&example("/identity/person"))).await,
        Ok(())
    );
    stand_in.publish(&[Key::second(), Key::first()]);
    let token = Key::second().sign(&example("/identity/person"));
    assert_eq!(
        identity(&nyxid, &token).await,
        Err(Refusal::UnknownKey.into())
    );
    tokio::time::sleep(Duration::from_millis(5100)).await;
    assert_eq!(identity(&nyxid, &token).await, Ok(()));
}

#[tokio::test]
async fn no_answer_is_never_a_yes_or_a_no() {
    let stand_in = StandIn::start().await;
    let token = Key::first().sign(&example("/identity/person"));
    for (status, body) in [
        (500, ""),
        (404, ""),
        (200, "{"),
        (200, r#"{"keys":[]}"#),
        (302, "https://other.test"),
    ] {
        stand_in.answer("/.well-known/jwks.json", status, body);
        assert_eq!(
            identity(&stand_in.nyxid(), &token).await,
            Err(useless(status)),
            "{status} {body}"
        );
    }
    let nyxid = StandIn::start().await;
    let checked = nyxid.nyxid();
    let access = Key::first().sign(&example("/access/person"));
    let access = checked
        .access_token(&Accepted::clients(["app"]), &access)
        .await
        .unwrap();
    let huge = format!(r#"{{"active":true,"x":"{}"}}"#, "x".repeat(2_000_000));
    for (status, body) in [
        (500, ""),
        (408, r#"{"error":"invalid_grant"}"#),
        (425, r#"{"error":"invalid_grant"}"#),
        (429, ""),
        (503, ""),
        (200, ""),
        (200, "[]"),
        (302, "/elsewhere"),
        (200, huge.as_str()),
    ] {
        nyxid.answer("/oauth/introspect", status, body);
        assert_eq!(
            checked.confirm(&client(), &access).await.unwrap_err(),
            useless(status),
            "{status}"
        );
        nyxid.answer("/oauth/organization-memberships", status, body);
        let check = Check {
            organization_id: OWNER.into(),
            subject: PERSON.into(),
        };
        assert_eq!(
            checked.memberships(&client(), &[check]).await.unwrap_err(),
            useless(status),
            "{status}"
        );
        assert_eq!(
            checked.can_sign_in(&client(), &[PERSON]).await.unwrap_err(),
            useless(status),
            "{status}"
        );
        if status >= 300 {
            nyxid.answer("/oauth/revoke", status, body);
            assert_eq!(
                checked.revoke(&client(), &"refresh".into()).await,
                Err(useless(status))
            );
        }
        nyxid.answer("/oauth/userinfo", status, body);
        assert_eq!(
            checked.profile(&access).await.unwrap_err(),
            useless(status),
            "{status}"
        );
    }
}

#[tokio::test]
async fn an_answer_must_be_about_the_question() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let access = Key::first().sign(&example("/access/person"));
    let access = nyxid
        .access_token(&Accepted::clients(["app"]), &access)
        .await
        .unwrap();
    let confirm = async |changes: Value| {
        stand_in.answer(
            "/oauth/introspect",
            200,
            changed("/introspection/access_token", &changes),
        );
        nyxid.confirm(&client(), &access).await.map(|_| ())
    };
    assert_eq!(confirm(json!({})).await, Ok(()));
    assert_eq!(
        confirm(json!({"iss":"https://other.test"})).await,
        Err(useless(200))
    );
    assert_eq!(confirm(json!({"exp":now()})).await, Err(useless(200)));
    assert_eq!(
        confirm(json!({ "sub": OWNER })).await,
        Err(Refusal::Subject.into())
    );
    assert_eq!(
        confirm(json!({ "sub": null })).await,
        Err(Refusal::Subject.into())
    );
    assert_eq!(
        confirm(json!({ "token_type": "refresh" })).await,
        Err(Refusal::Inactive.into())
    );
    let asked = stand_in.asked("/oauth/introspect").pop().unwrap().form;
    assert_eq!(
        (asked["client_id"].as_str(), asked["client_secret"].as_str()),
        ("app", "app-secret")
    );
    assert_eq!(asked["token"], *access.token().expose());

    let key = async |changes: Value| {
        stand_in.answer(
            "/oauth/introspect",
            200,
            changed("/introspection/agent_key", &changes),
        );
        nyxid
            .agent_key(&client(), &service(), "nyxid_ag_x")
            .await
            .map(|_| ())
    };
    assert_eq!(key(json!({})).await, Ok(()));
    assert_eq!(
        key(json!({ "aud": "other" })).await,
        Err(Refusal::Audience.into())
    );
    assert_eq!(
        key(json!({ "aud": null })).await,
        Err(Refusal::Audience.into())
    );
    assert_eq!(
        key(json!({ "token_type": "access" })).await,
        Err(Refusal::Kind.into())
    );
    assert_eq!(
        key(json!({ "jti": "" })).await,
        Err(Refusal::Malformed.into())
    );
    assert_eq!(
        key(json!({ "sub": null })).await,
        Err(Refusal::Malformed.into())
    );
    let asked = stand_in.asked("/oauth/introspect").pop().unwrap().form;
    assert_eq!(
        (
            asked["token_type_hint"].as_str(),
            asked["service_id"].as_str()
        ),
        ("api_key", "service")
    );

    stand_in.answer(
        "/oauth/userinfo",
        200,
        changed("/userinfo", &json!({ "sub": OWNER })),
    );
    assert_eq!(
        nyxid.profile(&access).await.unwrap_err(),
        Refusal::Subject.into()
    );
    stand_in.answer(
        "/oauth/userinfo",
        200,
        changed("/userinfo", &json!({ "org_memberships": null })),
    );
    assert_eq!(nyxid.profile(&access).await.unwrap().organizations, None);
}

#[tokio::test]
async fn only_nyxids_forbidden_response_refuses_a_profile_on_403() {
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    let signed = Key::first().sign(&example("/access/person"));
    let access = nyxid
        .access_token(&Accepted::clients(["app"]), &signed)
        .await
        .unwrap();
    for body in [
        r#"{"error":"forbidden","error_code":1002,"message":"Denied"}"#,
        r#"{"error":"forbidden","error_code":1002}"#,
    ] {
        server.answer("/oauth/userinfo", 403, body);
        assert_eq!(
            nyxid.profile(&access).await.unwrap_err(),
            Refusal::Inactive.into()
        );
    }
    for body in [
        "",
        "<html>Access denied</html>",
        r#"{"error":"forbidden"}"#,
        r#"{"error_code":1002}"#,
        r#"{"error":"missing_access","error_code":1002}"#,
        r#"{"error":"forbidden","error_code":1001}"#,
        r#"{"error":"forbidden","error_code":"1002"}"#,
        r#"["forbidden",1002]"#,
    ] {
        server.answer("/oauth/userinfo", 403, body);
        assert_eq!(nyxid.profile(&access).await.unwrap_err(), useless(403));
    }
}

/// A name is only for people to read.
#[tokio::test]
async fn a_name_never_decides_who_gets_in() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    for name in [json!(7), json!(["A"]), json!({ "first": "A" }), Value::Null] {
        let named = |path: &str| {
            let mut example = example(path);
            example["name"] = name.clone();
            example
        };
        let token = Key::first().sign(&named("/access/person"));
        let token = nyxid
            .access_token(&Accepted::clients(["app"]), &token)
            .await
            .unwrap();
        assert_eq!((token.subject.as_str(), &token.name), (PERSON, &None));

        stand_in.answer(
            "/oauth/introspect",
            200,
            named("/introspection/access_token"),
        );
        let live = nyxid.confirm(&client(), &token).await.unwrap();
        assert_eq!((live.subject.as_str(), live.name), (PERSON, None), "{name}");

        let identity = Key::first().sign(&named("/identity/person"));
        let identity = nyxid.identity(&[service()], &identity).await.unwrap();
        let identity = identity.repeatable();
        assert_eq!(
            (identity.subject.as_str(), identity.name),
            (PERSON, None),
            "{name}"
        );

        let mut userinfo = named("/userinfo");
        userinfo["org_memberships"][0]["name"] = name.clone();
        stand_in.answer("/oauth/userinfo", 200, &userinfo);
        let profile = nyxid.profile(&token).await.unwrap();
        assert_eq!((profile.subject.as_str(), profile.name), (PERSON, None));
        let organizations = profile.organizations.unwrap();
        assert_eq!(
            organizations.len(),
            userinfo["org_memberships"].as_array().unwrap().len()
        );
        assert_eq!(organizations[0].organization_name, None, "{name}");
    }
}

#[tokio::test]
async fn memberships_keep_their_order() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let check = |subject: &str| Check {
        organization_id: "o".into(),
        subject: subject.into(),
    };
    let one = |subject: &str, role: Value| json!({ "organization_id": "o", "subject": subject, "role": role });
    let ask = async |answers: Vec<Value>| {
        stand_in.answer(
            "/oauth/organization-memberships",
            200,
            json!({ "memberships": answers }),
        );
        nyxid
            .memberships(&client(), &[check("a"), check("b")])
            .await
    };
    let good = ask(vec![
        one("a", json!("viewer")),
        one("b", json!("something new")),
    ])
    .await;
    assert_eq!(good, Ok(vec![Some(Role::Viewer), None]));
    for wrong in [
        vec![one("b", json!("admin")), one("a", json!(null))],
        vec![one("a", json!("admin"))],
        vec![
            json!({ "organization_id": "o", "subject": "a" }),
            one("b", json!(null)),
        ],
        vec![],
    ] {
        assert_eq!(ask(wrong).await, Err(useless(200)));
    }
    let asked = stand_in
        .asked("/oauth/organization-memberships")
        .pop()
        .unwrap();
    assert_eq!(
        asked.json["checks"][1],
        json!({ "organization_id": "o", "subject": "b" })
    );
    assert_eq!(
        asked.authorization.as_deref(),
        Some("Basic YXBwOmFwcC1zZWNyZXQ=")
    );
    assert!(nyxid.memberships(&client(), &[]).await.unwrap().is_empty());

    // One id that cannot exist must not spoil the answers about the others.
    stand_in.answer(
        "/oauth/organization-memberships",
        200,
        json!({ "memberships": [one("a", json!("admin")), one("b", json!("viewer"))] }),
    );
    let checks = [check(""), check("a"), check(&"x".repeat(129)), check("b")];
    assert_eq!(
        nyxid.memberships(&client(), &checks).await,
        Ok(vec![None, Some(Role::Admin), None, Some(Role::Viewer)])
    );
    let nobody = nyxid.memberships(&client(), &[check(" ")]).await;
    assert_eq!(nobody, Ok(vec![None]));
}

#[tokio::test]
async fn people_keep_their_order() {
    const PATH: &str = "/oauth/organization-memberships";
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let one = |subject: &str, active: bool| json!({ "subject": subject, "active": active });
    let ask = async |answer: Value| {
        stand_in.answer(PATH, 200, answer);
        nyxid.can_sign_in(&client(), &["a", "b"]).await
    };
    let good = json!({ "memberships": [], "people": [one("a", false), one("b", true)] });
    assert_eq!(ask(good).await, Ok(vec![false, true]));
    assert_eq!(
        stand_in.asked(PATH).pop().unwrap().json,
        json!({ "checks": [], "people": ["a", "b"] })
    );
    for wrong in [
        // A NyxID that does not know the question.
        json!({ "memberships": [] }),
        json!({ "people": [one("b", true), one("a", true)] }),
        json!({ "people": [one("a", true)] }),
        json!({ "people": [one("a", true), one("b", true), one("c", true)] }),
        json!({ "people": [{ "subject": "a" }, one("b", true)] }),
        json!({ "people": [{ "subject": "a", "active": null }, one("b", true)] }),
    ] {
        assert_eq!(ask(wrong.clone()).await, Err(useless(200)), "{wrong}");
    }

    // One id that cannot exist must not spoil the answers about the others.
    let good = json!({ "people": [one("a", true), one("b", true)] });
    stand_in.answer(PATH, 200, good);
    let long = "x".repeat(129);
    assert_eq!(
        nyxid
            .can_sign_in(&client(), &["", "a", &long, "b", " "])
            .await,
        Ok(vec![false, true, false, true, false])
    );
    let before = stand_in.asked(PATH).len();
    assert_eq!(nyxid.can_sign_in(&client(), &[]).await, Ok(vec![]));
    assert_eq!(nyxid.can_sign_in(&client(), &[""]).await, Ok(vec![false]));
    assert_eq!(stand_in.asked(PATH).len(), before);
}

/// An older NyxID answers a question about a token with the same "no" if the server's own secret is wrong.
#[tokio::test]
async fn a_wrong_secret_is_never_the_callers_fault() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    stand_in.answer("/oauth/introspect", 401, r#"{"error":"invalid_client"}"#);
    let access = Key::first().sign(&example("/access/person"));
    let access = nyxid
        .access_token(&Accepted::clients(["app"]), &access)
        .await
        .unwrap();
    assert_eq!(
        nyxid.confirm(&client(), &access).await.unwrap_err(),
        Error::Misconfigured
    );
    for (status, expected) in [
        (200, Ok(())),
        (403, Ok(())),
        (401, Err(Error::Misconfigured)),
        (503, Err(useless(503))),
    ] {
        stand_in.answer("/oauth/organization-memberships", status, "{}");
        assert_eq!(nyxid.check_client(&client()).await, expected, "{status}");
    }
    for status in [401, 403, 404] {
        stand_in.answer("/oauth/organization-memberships", status, "{}");
        let check = Check {
            organization_id: "o".into(),
            subject: "s".into(),
        };
        assert_eq!(
            nyxid.memberships(&client(), &[check]).await,
            Err(Error::Misconfigured)
        );
        assert_eq!(
            nyxid.can_sign_in(&client(), &["s"]).await,
            Err(Error::Misconfigured)
        );
    }
}

#[test]
fn only_a_safe_address_is_taken() {
    let new = |url: &str| NyxId::new(url).map(|_| ());
    let valid = if cfg!(feature = "reqwest") {
        Ok(())
    } else {
        Err(SettingsError::Http)
    };
    for good in [
        "https://nyxid.test",
        "https://nyxid.test/",
        "http://localhost:3001",
        "http://127.0.0.1:1",
        "http://[::1]:1",
    ] {
        assert_eq!(new(good), valid, "{good}");
    }
    for bad in [
        "http://nyxid.test",
        "ftp://nyxid.test",
        "nyxid.test",
        "",
        "https://a@nyxid.test",
        "https://a:b@nyxid.test",
        "https://nyxid.test?x",
        "https://nyxid.test#x",
        "http://localhost.nyxid.test",
    ] {
        assert_eq!(new(bad), Err(SettingsError::Address), "{bad}");
    }
}

#[tokio::test]
async fn nothing_prints_a_secret() {
    let nyxid = StandIn::start().await.nyxid();
    let token = Key::first().sign(&example("/access/person"));
    let access = nyxid
        .access_token(&Accepted::clients(["app"]), &token)
        .await
        .unwrap();
    let request = SignInRequest::new("https://app.test/back");
    let sign_in = nyxid.start_sign_in(&client(), &request);
    let printed = format!(
        "{access:?} {:?} {:?} {nyxid:?} {sign_in:?}",
        client(),
        Client::public("x")
    );
    assert!(
        !printed.contains(&token) && !printed.contains("app-secret"),
        "{printed}"
    );
    for (name, value) in sign_in.address.query_pairs() {
        let secret = matches!(&*name, "state" | "nonce" | "code_challenge");
        assert!(!secret || !printed.contains(&*value), "{name}: {printed}");
    }
}

#[tokio::test]
async fn a_delegation_must_be_signed_current_and_only_for_delegation() {
    let nyxid = StandIn::start().await.nyxid();
    let key = Key::first();
    for path in [
        "/access/person",
        "/access/service_account",
        "/access/relay",
        "/access/refresh",
        "/identity/person",
    ] {
        let claims = changed(path, &json!({"aud": ISSUER}));
        assert!(
            matches!(
                nyxid.delegation(&key.sign(&claims)).await,
                Err(Error::Refused(_))
            ),
            "{path}"
        );
    }
    for change in [
        json!({"sa":true}),
        json!({"relay":true}),
        json!({"assistant_forward":true}),
        json!({"cnf":{}}),
        json!({"delegated":false}),
        json!({"delegated":null}),
        json!({"token_type":"refresh"}),
        json!({"act":null}),
        json!({"act":{"sub":""}}),
        json!({"sub":""}),
        json!({"scope":null}),
        json!({"scope":[]}),
        json!({"delegation_origin":null}),
        json!({"delegation_origin":"unknown"}),
        json!({"client_id":"another"}),
        json!({"authorization_details":[{"type":"limited"}]}),
        json!({"iss":"https://another.test"}),
        json!({"aud":"another"}),
        json!({"exp":now()}),
        json!({"nbf":now()+10}),
    ] {
        let token = key.sign(&changed("/access/delegated", &change));
        assert!(
            matches!(nyxid.delegation(&token).await, Err(Error::Refused(_))),
            "{change}"
        );
    }
    let claims = example("/access/delegated");
    let foreign = Key::second().sign_with(Some("first"), Algorithm::RS256, &claims);
    assert_eq!(
        nyxid.delegation(&foreign).await.unwrap_err(),
        Refusal::Signature.into()
    );
    let other = key.sign_as(Some("nyxid-workspaces+jwt"), &claims);
    assert_eq!(
        nyxid.delegation(&other).await.unwrap_err(),
        Refusal::Kind.into()
    );
}

#[tokio::test]
async fn accepting_all_service_accounts_only_expands_the_service_account_list() {
    let nyxid = StandIn::start().await.nyxid();
    let mut accepted = Accepted::default();
    let read = async |accepted: &Accepted, path, change| {
        let token = Key::first().sign(&changed(path, &change));
        nyxid.access_token(accepted, &token).await
    };
    let account = "/access/service_account";
    assert_eq!(
        read(&accepted, account, json!({})).await.unwrap_err(),
        Refusal::Client.into()
    );
    accepted.all_service_accounts = true;
    for subject in ["a", "b"] {
        let result = read(&accepted, account, json!({"sub":subject}))
            .await
            .unwrap();
        assert_eq!(result.holder, nyxid_client::Holder::ServiceAccount);
        assert_eq!(result.subject, subject);
        assert!(result.scopes.contains("proxy"));
    }
    for (path, change) in [
        ("/access/person", json!({})),
        ("/access/delegated", json!({"sa":true})),
        (account, json!({"iss":"https://other.test"})),
        (account, json!({"sub":""})),
        (
            account,
            json!({"authorization_details":[{"type":"limited"}]}),
        ),
    ] {
        assert!(matches!(
            read(&accepted, path, change).await,
            Err(Error::Refused(_))
        ));
    }
}

#[tokio::test]
async fn a_forwarded_bearer_requires_the_verified_proxy_subject() {
    use nyxid_client::{Caller, Holder, Identity};
    let server = StandIn::start().await;
    let nyxid = server.nyxid();
    let key = Key::first();
    let verify = async |claims: Value| {
        nyxid
            .identity(&[service()], &key.sign(&claims))
            .await
            .unwrap()
            .once(&InMemory::default())
            .await
            .unwrap()
    };
    let identity = verify(example("/identity/person")).await;
    for client in [Value::Null, json!("another-app")] {
        let token = key.sign(&changed(
            "/access/person",
            &json!({"client_id":client,"scope":"openid proxy"}),
        ));
        let checked = nyxid.forwarded_token(&identity, &token).await.unwrap();
        assert_eq!(checked.holder, Holder::Person);
        assert_eq!(checked.client.as_deref(), client.as_str());
        assert!(checked.scopes.contains("proxy"));
        server.answer("/oauth/userinfo", 200, json!({"sub":PERSON}));
        assert_eq!(nyxid.profile(&checked).await.unwrap().subject, PERSON);
        assert_eq!(access(&nyxid, &token).await, Err(Refusal::Client.into()));
    }
    let service_token = key.sign(&example("/access/service_account"));
    for kind in [json!("service_account"), Value::Null] {
        let proxy = verify(changed(
            "/identity/service_account",
            &json!({"principal_kind":kind}),
        ))
        .await;
        let checked = nyxid.forwarded_token(&proxy, &service_token).await.unwrap();
        assert_eq!(checked.holder, Holder::ServiceAccount);
        assert_eq!(checked.subject, proxy.subject);
    }
    assert_eq!(
        nyxid
            .forwarded_token(&identity, &service_token)
            .await
            .unwrap_err(),
        Refusal::Subject.into()
    );
    let token = key.sign(&example("/access/person"));
    let other = "https://other.test";
    let foreign = server
        .named(&[other], &[other])
        .identity(
            &[service()],
            &key.sign(&changed("/identity/person", &json!({"iss":other}))),
        )
        .await
        .unwrap()
        .repeatable();
    assert_eq!(
        nyxid.forwarded_token(&foreign, &token).await.unwrap_err(),
        Refusal::Issuer.into()
    );
    let fake = Identity::new(PERSON, Caller::Person, "service", now() + 60);
    assert!(nyxid.forwarded_token(&fake, &token).await.is_err());
    let mut edited = verify(changed("/identity/person", &json!({"sub":"other"}))).await;
    edited.subject = PERSON.into();
    assert!(nyxid.forwarded_token(&edited, &token).await.is_err());
}

#[tokio::test]
async fn forwarding_cannot_turn_other_credentials_into_access_tokens() {
    let nyxid = StandIn::start().await.nyxid();
    let key = Key::first();
    let identity = nyxid
        .identity(&[service()], &key.sign(&example("/identity/person")))
        .await
        .unwrap()
        .repeatable();
    for path in [
        "/id_token",
        "/identity/person",
        "/access/relay",
        "/access/refresh",
        "/access/delegated",
    ] {
        let claims = changed(path, &json!({"aud":ISSUER}));
        assert!(
            matches!(
                nyxid.forwarded_token(&identity, &key.sign(&claims)).await,
                Err(Error::Refused(_))
            ),
            "{path}"
        );
    }
    for (change, why) in [
        (json!({"sub":"other"}), Refusal::Subject),
        (json!({"iss":"https://other.test"}), Refusal::Issuer),
        (json!({"aud":"other"}), Refusal::Audience),
        (json!({"exp":now()}), Refusal::Expired),
        (json!({"nbf":now()+30}), Refusal::NotYet),
        (json!({"cnf":{"jkt":"key"}}), Refusal::Kind),
        (json!({"assistant_forward":true}), Refusal::Kind),
        (json!({"delegated":true}), Refusal::Kind),
        (json!({"act":{"sub":"client"}}), Refusal::Kind),
        (json!({"authorization_details":[{}]}), Refusal::Limited),
    ] {
        let token = key.sign(&changed("/access/person", &change));
        assert_eq!(
            nyxid.forwarded_token(&identity, &token).await.unwrap_err(),
            why.into(),
            "{change}"
        );
    }
    let forged =
        Key::second().sign_with(Some("first"), Algorithm::RS256, &example("/access/person"));
    assert_eq!(
        nyxid.forwarded_token(&identity, &forged).await.unwrap_err(),
        Refusal::Signature.into()
    );
}

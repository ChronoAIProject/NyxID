//! Every example of the contract is read as what it is. NyxID's own tests hold NyxID to the same file.

mod support;

use nyxid_client::{Accepted, Caller, Check, Error, Holder, Refusal, Role};
use support::*;

fn accepted() -> Accepted {
    let mut accepted = Accepted::clients(["app"]);
    accepted
        .service_accounts
        .insert("22222222-2222-4222-8222-222222222222".into());
    accepted
}

#[tokio::test]
async fn it_reads_every_identity() {
    let nyxid = StandIn::start().await.nyxid();
    let read = async |name: &str| {
        let token = Key::first().sign(&example(&format!("/identity/{name}")));
        nyxid
            .identity(&[service()], &token)
            .await
            .unwrap()
            .repeatable()
    };
    let person = read("person").await;
    assert_eq!(
        (person.person(), &person.caller),
        (Some(PERSON), &Caller::Person)
    );
    assert_eq!(
        (person.name.as_deref(), person.email.as_deref()),
        (Some("A Person"), Some("person@example.com"))
    );
    assert_eq!(person.service, "service");
    assert_eq!(read("service_account").await.caller, Caller::ServiceAccount);
    assert_eq!(read("unstated").await.caller, Caller::Unstated);

    let agent = read("agent").await;
    let Caller::Agent(who) = &agent.caller else {
        panic!("{agent:?}")
    };
    let key = who.key.as_ref().unwrap();
    assert_eq!((key.id.as_str(), key.owner.as_str()), ("key", OWNER));
    assert_eq!(
        (who.organization.as_deref(), who.agent_id.as_deref()),
        (Some(OWNER), Some("agent"))
    );
    let Caller::Agent(who) = read("agent_without_key").await.caller else {
        panic!()
    };
    assert_eq!(who.key, None);

    for name in ["service_account", "agent", "agent_without_key", "unstated"] {
        assert_eq!(read(name).await.person(), None, "{name}");
    }
}

#[tokio::test]
async fn it_reads_every_access_token() {
    let nyxid = StandIn::start().await.nyxid();
    let read = async |claims| {
        nyxid
            .access_token(&accepted(), &Key::first().sign(&claims))
            .await
    };
    let person = read(example("/access/person")).await.unwrap();
    assert_eq!(
        (person.person(), person.holder),
        (Some(PERSON), Holder::Person)
    );
    assert_eq!(person.client.as_deref(), Some("app"));
    assert!(person.scopes.contains("profile"));
    let account = read(example("/access/service_account")).await.unwrap();
    assert_eq!(
        (account.person(), account.holder),
        (None, Holder::ServiceAccount)
    );
    // NyxID names no client in such a token, so nothing says that it is for this server.
    assert_eq!(
        read(example("/access/delegated")).await.unwrap_err(),
        Refusal::Client.into()
    );
    // Either mark alone is enough to say that an app acts for the person.
    for change in [
        serde_json::json!({ "client_id": "app" }),
        serde_json::json!({ "client_id": "app", "delegated": null }),
        serde_json::json!({ "client_id": "app", "act": null }),
    ] {
        let delegated = read(changed("/access/delegated", &change)).await.unwrap();
        assert_eq!(
            (delegated.person(), delegated.holder),
            (None, Holder::Delegated),
            "{change}"
        );
    }
    for name in ["relay", "refresh"] {
        let claims = changed(
            &format!("/access/{name}"),
            &serde_json::json!({ "client_id": "app" }),
        );
        assert_eq!(
            read(claims).await.unwrap_err(),
            Refusal::Kind.into(),
            "{name}"
        );
    }
}

#[tokio::test]
async fn it_reads_every_answer() {
    let stand_in = StandIn::start().await;
    let nyxid = stand_in.nyxid();
    let token = nyxid
        .access_token(&accepted(), &Key::first().sign(&example("/access/person")))
        .await
        .unwrap();

    stand_in.answer(
        "/oauth/introspect",
        200,
        example("/introspection/access_token"),
    );
    let live = nyxid.confirm(&client(), &token).await.unwrap();
    assert_eq!(
        (live.subject.as_str(), live.name.as_deref()),
        (PERSON, Some("A Person"))
    );
    stand_in.answer(
        "/oauth/introspect",
        200,
        example("/introspection/agent_key"),
    );
    let answer = nyxid
        .agent_key(&client(), &service(), "nyxid_ag_x")
        .await
        .unwrap();
    let key = answer.agent.key.unwrap();
    assert_eq!(
        (key.id.as_str(), key.owner.as_str(), answer.expires),
        ("key", OWNER, None)
    );
    stand_in.answer("/oauth/introspect", 200, example("/introspection/inactive"));
    let no = Error::Refused(Refusal::Inactive);
    assert_eq!(nyxid.confirm(&client(), &token).await.unwrap_err(), no);
    assert_eq!(
        nyxid
            .agent_key(&client(), &service(), "nyxid_ag_x")
            .await
            .unwrap_err(),
        no
    );

    stand_in.answer(
        "/oauth/organization-memberships",
        200,
        example("/memberships"),
    );
    let check = |subject: &str| Check {
        organization_id: OWNER.into(),
        subject: subject.into(),
    };
    let checks = [check(PERSON), check("44444444-4444-4444-8444-444444444444")];
    assert_eq!(
        nyxid.memberships(&client(), &checks).await.unwrap(),
        [Some(Role::Admin), None]
    );
    stand_in.answer("/oauth/organization-memberships", 200, example("/people"));
    let people = [PERSON, "44444444-4444-4444-8444-444444444444"];
    assert_eq!(
        nyxid.can_sign_in(&client(), &people).await.unwrap(),
        [true, false]
    );

    stand_in.answer("/oauth/token", 200, example("/grant/refresh"));
    let refreshed = nyxid.refresh(&client(), &"token".into()).await.unwrap();
    assert_eq!(refreshed.id_token, Ok(None));
    let tokens = refreshed.tokens;
    assert_eq!((tokens.expires_in.as_secs(), tokens.scopes), (900, None));

    stand_in.answer("/oauth/userinfo", 200, example("/userinfo"));
    let profile = nyxid.profile(&token).await.unwrap();
    assert_eq!(
        (profile.name.as_deref(), profile.email_verified),
        (Some("A Person"), true)
    );
    let organizations = profile.organizations.unwrap();
    assert_eq!(
        (
            organizations[0].organization_id.as_str(),
            organizations[0].role
        ),
        (OWNER, Role::Admin)
    );
    assert_eq!(
        organizations[0].organization_name.as_deref(),
        Some("An Organization")
    );
}

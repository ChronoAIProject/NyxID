//! An app can make in its own tests what the library gives it, although no struct is closed to new fields.

use std::time::Duration;

use nyxid_client::{
    Agent, AgentKey, AgentKeyAnswer, Caller, Identity, LiveToken, Membership, Person, Profile,
    Role, SignedIn, Tokens,
    events::{Change, Event},
};

#[test]
fn an_app_makes_what_it_gets() {
    let mut person = Person::new("person", "https://nyxid.test");
    person.name = Some("A Person".into());
    let mut tokens = Tokens::new("access", Duration::from_secs(900));
    tokens.refresh = Some("refresh".into());
    let signed_in = SignedIn::new(person, tokens);
    assert_eq!(signed_in.person.subject, "person");
    assert!(!signed_in.person.email_verified);
    assert_eq!(signed_in.tokens.refresh.unwrap().expose(), "refresh");

    let mut agent = Agent::default();
    agent.key = Some(AgentKey::new("key", "owner"));
    let called = Identity::new("person", Caller::Person, "service", 0);
    assert_eq!(called.person(), Some("person"));
    assert_eq!(called.app, None);
    let called = Identity::new("owner", Caller::Agent(agent.clone()), "service", 0);
    assert_eq!(called.person(), None);
    let mut answer = AgentKeyAnswer::new(agent.clone());
    answer.expires = Some(1);
    assert_eq!(answer.agent, agent);

    let mut live = LiveToken::new("person");
    live.roles.push("admin".into());
    assert_eq!((live.subject.as_str(), live.roles.len()), ("person", 1));
    let mut profile = Profile::new("person");
    profile.organizations = Some(vec![Membership::new("organization", Role::Admin)]);
    assert_eq!(profile.organizations.unwrap()[0].role, Role::Admin);

    let event = Event::new("event", "2026-01-01T00:00:00Z", Change::SigningKeysChanged);
    assert_eq!(event.change, Change::SigningKeysChanged);
}

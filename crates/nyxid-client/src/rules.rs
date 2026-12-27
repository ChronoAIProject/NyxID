//! Every decision that needs no question, as functions of plain values.

use crate::Refusal;

/// How far NyxID's clock may be ahead when a token starts to count.
const AHEAD: f64 = 5.0;

/// What made a call that came through NyxID's proxy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Caller {
    /// A signed-in person, or an app or command line that the person signed in to. It does not prove
    /// that somebody sits in front of a screen.
    Person,
    /// A service account.
    ServiceAccount,
    /// An agent, or NyxID itself on behalf of someone.
    Agent(Agent),
    /// NyxID was not told to say it for your service. Treat it as "not known to be a person". An
    /// administrator turns on `identity_include_principal` for the service in NyxID.
    Unstated,
}

/// An agent that calls through NyxID.
///
/// For your own tests, begin with `Agent::default()` and set the fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Agent {
    /// The key that made the call. None if NyxID acts for someone without one.
    pub key: Option<AgentKey>,
    /// The organization to which the key or the agent belongs.
    pub organization: Option<String>,
    /// The lasting id of an agent in NyxID. It stays when the key is replaced.
    pub agent_id: Option<String>,
}

/// An agent key of NyxID.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AgentKey {
    /// Its id, never the key itself.
    pub id: String,
    /// The person or organization whose key it is.
    pub owner: String,
}

impl AgentKey {
    /// For your own tests, or for a key that your server remembers.
    pub fn new(id: impl Into<String>, owner: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            owner: owner.into(),
        }
    }
}

/// Who holds an access token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// A person signed in to the client that has it.
    Person,
    /// A service account.
    ServiceAccount,
    /// Something that acts for the subject. It is not the person.
    Delegated,
}

/// What a signed identity says of who called.
#[derive(Default)]
pub(crate) struct Stated {
    pub kind: Option<String>,
    pub key: Option<String>,
    pub owner: Option<String>,
    pub organization: Option<String>,
    pub agent: Option<String>,
}

/// Anything that does not fit together is refused, so that it never counts as the owner of a key.
pub(crate) fn caller(stated: Stated) -> Result<Caller, Refusal> {
    let Stated {
        kind,
        key,
        owner,
        organization,
        agent,
    } = stated;
    let filled = |text: &Option<String>| text.as_ref().is_none_or(|text| !text.is_empty());
    if ![&key, &owner, &organization, &agent]
        .into_iter()
        .all(filled)
    {
        return Err(Refusal::Contradiction);
    }
    match (kind.as_deref(), key, owner) {
        (Some("agent"), Some(id), Some(owner)) => Ok(Caller::Agent(Agent {
            key: Some(AgentKey { id, owner }),
            organization,
            agent_id: agent,
        })),
        (Some("agent"), None, None) if agent.is_none() => Ok(Caller::Agent(Agent {
            key: None,
            organization,
            agent_id: None,
        })),
        (Some("person"), None, _) if agent.is_none() => Ok(Caller::Person),
        (Some("service_account"), None, _) if agent.is_none() => Ok(Caller::ServiceAccount),
        (None, None, None) if agent.is_none() && organization.is_none() => Ok(Caller::Unstated),
        _ => Err(Refusal::Contradiction),
    }
}

/// The marks on an access token.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Marks {
    /// `token_type` is `access`.
    pub access: bool,
    pub service_account: bool,
    pub delegated: bool,
    /// It names who acts for the subject.
    pub actor: bool,
    /// It counts only for NyxID's own channel relay.
    pub relay: bool,
    /// It was made to be passed on once.
    pub forwarded: bool,
    /// It counts only together with a key or certificate, which this library does not check.
    pub bound: bool,
}

pub(crate) fn holder(marks: Marks) -> Result<Holder, Refusal> {
    if !marks.access || marks.relay || marks.forwarded || marks.bound {
        return Err(Refusal::Kind);
    }
    Ok(match marks {
        Marks {
            delegated: true, ..
        }
        | Marks { actor: true, .. } => Holder::Delegated,
        Marks {
            service_account: true,
            ..
        } => Holder::ServiceAccount,
        _ => Holder::Person,
    })
}

/// Whether a token counts at this moment. No time is added after its end, because the longest time to
/// a withdrawal ends there.
pub(crate) fn in_time(not_before: Option<f64>, expires: i64, now: i64) -> Result<(), Refusal> {
    if expires <= now {
        return Err(Refusal::Expired);
    }
    started(not_before, now)
}

pub(crate) fn started(not_before: Option<f64>, now: i64) -> Result<(), Refusal> {
    if not_before.is_some_and(|start| start.is_nan() || start > now as f64 + AHEAD) {
        return Err(Refusal::NotYet);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stated(
        kind: Option<&str>,
        key: Option<&str>,
        owner: Option<&str>,
        agent: Option<&str>,
    ) -> Stated {
        let own = |text: Option<&str>| text.map(str::to_owned);
        Stated {
            kind: own(kind),
            key: own(key),
            owner: own(owner),
            organization: None,
            agent: own(agent),
        }
    }

    /// Goes through every mix of claims. Only the ones that NyxID makes may count, and whatever names
    /// a key or an agent must never come out as a person.
    #[test]
    fn no_mix_of_claims_turns_an_agent_into_a_person() {
        let kinds = [
            None,
            Some("person"),
            Some("service_account"),
            Some("agent"),
            Some("robot"),
            Some(""),
        ];
        let values = [None, Some(""), Some("x")];
        let mut counted = 0;
        for kind in kinds {
            for key in values {
                for owner in values {
                    for agent in values {
                        let result = caller(stated(kind, key, owner, agent));
                        counted += usize::from(result.is_ok());
                        let person_like = matches!(
                            result,
                            Ok(Caller::Person | Caller::ServiceAccount | Caller::Unstated)
                        );
                        assert!(
                            !person_like || (key.is_none() && agent.is_none()),
                            "{kind:?} {key:?} {agent:?}"
                        );
                        if let Ok(Caller::Agent(found)) = &result {
                            assert_eq!(kind, Some("agent"));
                            assert_eq!(found.key.as_ref().map(|key| key.id.as_str()), key);
                            assert_eq!(found.key.as_ref().map(|key| key.owner.as_str()), owner);
                        }
                        if kind.is_none() && result.is_ok() {
                            assert_eq!(result, Ok(Caller::Unstated));
                        }
                    }
                }
            }
        }
        // Unstated, person and service account with and without an owner, and three kinds of agent.
        assert_eq!(counted, 8);
    }

    /// Goes through every mix of marks.
    #[test]
    fn a_marked_token_is_never_a_person() {
        for bits in 0..128u8 {
            let bit = |at: u8| bits & (1 << at) != 0;
            let marks = Marks {
                access: bit(0),
                service_account: bit(1),
                delegated: bit(2),
                actor: bit(3),
                relay: bit(4),
                forwarded: bit(5),
                bound: bit(6),
            };
            let result = holder(marks);
            assert_eq!(result == Ok(Holder::Person), bits == 1, "{marks:?}");
            assert_eq!(
                result.is_ok(),
                bit(0) && !bit(4) && !bit(5) && !bit(6),
                "{marks:?}"
            );
            assert_eq!(
                result == Ok(Holder::ServiceAccount),
                bits == 0b11,
                "{marks:?}"
            );
        }
    }

    #[test]
    fn a_token_ends_on_the_second() {
        assert_eq!(in_time(None, 101, 100), Ok(()));
        assert_eq!(in_time(None, 100, 100), Err(Refusal::Expired));
        assert_eq!(in_time(None, i64::MIN, 100), Err(Refusal::Expired));
        assert_eq!(in_time(Some(105.0), 200, 100), Ok(()));
        assert_eq!(in_time(Some(105.5), 200, 100), Err(Refusal::NotYet));
        assert_eq!(in_time(Some(f64::NAN), 200, 100), Err(Refusal::NotYet));
    }
}

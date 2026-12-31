//! An uncertain answer can only end a job with evidence appropriate to its
//! furthest durable step. A new error defaults to retry, including after spend.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stage {
    Before,
    Sent,
    Agent,
    Permission,
    Closed,
}
impl Stage {
    pub(super) fn of(run: &Creation, c: &CmaSetup) -> Self {
        if run.complete || run.stopped {
            Self::Closed
        } else if c.spent.is_some() || c.grant.is_some() {
            Self::Permission
        } else if c.agent.is_some() || run.steps[1].result.is_some() {
            Self::Agent
        } else if run.steps[1].attempted_at.is_some() || c.operation.is_some() {
            Self::Sent
        } else {
            Self::Before
        }
    }
}

pub(super) enum Observation {
    Cancel,
    SessionLost,
    ConsentExpired,
    Attempt(Result<Option<String>>),
}

#[derive(Debug, PartialEq)]
pub(super) enum Decision {
    Reject,
    Stop,
    Advance(String),
    Ready(String),
    Retry(Error),
    Review(&'static str),
    Fail(&'static str),
}

pub(super) fn decide(stage: Stage, observed: Observation, expired: bool, last: bool) -> Decision {
    use Decision::*;
    use Observation::*;
    use Stage::*;
    match (stage, observed) {
        (Closed, _) | (Permission, Cancel) => Reject,
        (_, Cancel) => Stop,
        _ if expired => Fail("expired"),
        (Permission, SessionLost) => Review("session_review_required"),
        (_, SessionLost) => Review(REVIEW),
        (Agent, ConsentExpired) => Review("permission_expired"),
        (Permission, Attempt(Ok(Some(value)))) if last => Ready(value),
        (Before, Attempt(Err(Error::Reason(_, "cma_feature_disabled")))) => {
            Fail("cma_not_available")
        }
        (_, Attempt(Ok(Some(value)))) => Advance(value),
        (
            Before,
            Attempt(Err(Error::Reason(_, code @ (SLOT | HELD | LIMIT | PARENT | "cma_refused")))),
        ) => Fail(code),
        // These codes originate only in a validated operation, covered absence
        // or the definite first submission. A replay refusal is inconclusive.
        (
            Sent,
            Attempt(Err(Error::Reason(
                _,
                code @ ("cma_creation_failed" | START_FAILED | LIMIT | PARENT | "cma_refused"),
            ))),
        ) => Fail(code),
        (Agent | Permission, Attempt(Err(Error::Reason(_, AGENT_DELETED)))) => Fail(AGENT_DELETED),
        (
            Permission,
            Attempt(Err(Error::Reason(
                _,
                code @ ("cma_permission_absent" | LINK_CHANGED | LINK_ENDED),
            ))),
        ) => Fail(code),
        (
            Before | Agent,
            Attempt(Err(
                Error::Changed
                | Error::Refused
                | Error::Missing
                | Error::Reason(
                    _,
                    "connection_admin"
                    | "connection_disabled"
                    | "workspace_stopped"
                    | "cma_replaced",
                ),
            )),
        ) => Review(REVIEW),
        (_, Attempt(Err(e @ Error::RetryAfter(..)))) => Retry(e),
        _ => Retry(Error::Unavailable),
    }
}

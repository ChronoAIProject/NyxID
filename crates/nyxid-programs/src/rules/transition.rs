#[cfg(verus_only)]
use vstd::prelude::*;

use super::{Call, Effect, State};

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Pending,
    Approved,
    Denied,
    Expired,
    Revoked,
    Cancelled,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    Answer,
    ToolError,
    NotSent,
    /// The handler confirms the operation has not been sent.
    Wait,
    /// Another owner may send. Only its receipt can settle this call.
    Background,
    Failed,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The journal has admitted this member of a read group.
    Schedule,
    /// This writer won the conditional marker commit.
    Marked,
    Recover,
    Settle(Disposition),
    Resume(Decision),
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures
        now_ms >= expires_ms ==> result is Expired,
        now_ms < expires_ms ==> result == decision,
        result is Approved <==> decision is Approved && now_ms < expires_ms,
))]
pub fn resume(decision: Decision, now_ms: u64, expires_ms: u64) -> Decision {
    if now_ms >= expires_ms {
        Decision::Expired
    } else {
        decision
    }
}

#[cfg_attr(verus_only, verus_verify(dual_spec(disposition)))]
#[cfg_attr(verus_only, verus_spec(to =>
    ensures
        to == disposition(effect, result),
        to is Unknown <==> effect is Change && result is Failed,
        to is Waiting <==> result is Wait,
        to is Background <==> result is Background,
        to is Refused <==> result is NotSent,
        to is Answered <==> result is Answer || result is ToolError || (effect is Read && result is Failed),
))]
pub fn settle(effect: Effect, result: Disposition) -> State {
    match result {
        Disposition::Wait => State::Waiting,
        Disposition::Background => State::Background,
        Disposition::NotSent => State::Refused,
        Disposition::Failed if matches!(effect, Effect::Change) => State::Unknown,
        _ => State::Answered,
    }
}

#[cfg_attr(verus_only, verus_verify(dual_spec(transition)))]
#[cfg_attr(verus_only, verus_spec(to =>
    ensures
        to == transition(call, event),
        event is Recover && call.state is Dispatching ==> to == Some(State::Unknown),
        event is Recover && call.state is Reading ==> to == Some(State::Answered),
        event is Marked && call.matched && call.effect is Change && call.state is Prepared
            ==> to == Some(State::Dispatching),
        event is Marked && to is Some ==> call.matched && call.effect is Change
            && call.state is Prepared && to == Some(State::Dispatching),
        event is Schedule && to is Some ==> call.matched && call.effect is Read
            && call.state is Prepared && to == Some(State::Reading),
        event matches Event::Settle(d) ==> (call.state is Dispatching || call.state is Reading)
            ==> to == Some(disposition(call.effect, d)),
        event is Resume && (call.state is Waiting || call.state is Background) ==> to is Some,
        event matches Event::Resume(d) ==> to is Some ==> {
            &&& call.state is Waiting || call.state is Background
            &&& (d is Pending ==> to == Some(call.state))
            &&& (d is Approved && call.state is Waiting ==> to == Some(State::Prepared))
            &&& (d is Approved && call.state is Background ==> to == Some(State::Receipt))
            &&& (!(d is Pending || d is Approved) ==> to == Some(State::Stopped))
        },
))]
pub fn step(call: Call, event: Event) -> Option<State> {
    match (call.state, event) {
        (State::Prepared, Event::Schedule)
            if call.matched && matches!(call.effect, Effect::Read) =>
        {
            Some(State::Reading)
        }
        (State::Prepared, Event::Marked)
            if call.matched && matches!(call.effect, Effect::Change) =>
        {
            Some(State::Dispatching)
        }
        (State::Reading, Event::Recover) => Some(State::Answered),
        (State::Dispatching, Event::Recover) => Some(State::Unknown),
        (_, Event::Recover) => Some(call.state),
        (State::Reading | State::Dispatching, Event::Settle(result)) => {
            Some(settle(call.effect, result))
        }
        (State::Receipt, Event::Settle(Disposition::Wait | Disposition::Background)) => None,
        (State::Receipt, Event::Settle(result)) => Some(settle(call.effect, result)),
        (State::Waiting | State::Background, Event::Resume(Decision::Pending)) => Some(call.state),
        (State::Waiting, Event::Resume(Decision::Approved)) => Some(State::Prepared),
        (State::Background, Event::Resume(Decision::Approved)) => Some(State::Receipt),
        (State::Waiting | State::Background, Event::Resume(_)) => Some(State::Stopped),
        _ => None,
    }
}

#[cfg(verus_only)]
verus! {
// Project a journal onto one position. Polls without a transition disappear.
// Recovery can occur between any two events. The host keeps the effect fixed.
pub open spec fn history(calls: Seq<Call>, events: Seq<Event>) -> bool {
    &&& calls.len() == events.len() + 1
    &&& forall|i: int| 0 <= i < events.len() ==> {
        &&& calls[i].effect == calls[i + 1].effect
        &&& #[trigger] transition(calls[i], events[i]) == Some(calls[i + 1].state)
    }
}

spec fn sealed(s: State) -> bool {
    s is Answered || s is Refused || s is Stopped || s is Unknown || s is Background || s is Receipt
}

// This includes loss of a marked attempt, and transfer to a background owner.
proof fn no_reentry(c: Seq<Call>, e: Seq<Event>, i: int, j: int)
    requires history(c, e), 0 <= i <= j < c.len(), sealed(c[i].state),
    ensures
        sealed(c[j].state),
        !(c[j].state is Prepared),
        c[i].state is Unknown ==> c[j].state is Unknown,
        c[i].state is Stopped ==> c[j].state is Stopped,
    decreases j - i,
{
    if i < j {
        assert(transition(c[i], e[i]) == Some(c[i + 1].state));
        no_reentry(c, e, i + 1, j);
    }
}

// Only a decision on an unsent wait can enable a new attempt.
proof fn approval_required(c: Seq<Call>, e: Seq<Event>, i: int, j: int)
    requires history(c, e), 0 <= i < j < c.len(),
        c[i].state is Waiting, c[j].state is Prepared,
    ensures exists|k: int| i <= k < j && #[trigger] e[k] == Event::Resume(Decision::Approved),
    decreases j - i,
{
    assert(transition(c[i], e[i]) == Some(c[i + 1].state));
    if sealed(c[i + 1].state) {
        no_reentry(c, e, i + 1, j);
    } else if c[i + 1].state is Waiting {
        approval_required(c, e, i + 1, j);
    } else {
        assert(e[i] == Event::Resume(Decision::Approved));
    }
}

// Any second attempt requires an approved, durably unsent wait. This
// applies to a read retry in a buffered group as well as to a change.
proof fn retry_requires_wait(c: Seq<Call>, e: Seq<Event>, i: int, j: int)
    requires history(c, e), 0 <= i < j < e.len(),
        e[i] is Marked || e[i] is Schedule, e[j] is Marked || e[j] is Schedule,
    ensures
        i + 1 < j,
        e[i + 1] == Event::Settle(Disposition::Wait),
        exists|k: int| i + 1 < k < j && #[trigger] e[k] == Event::Resume(Decision::Approved),
{
    assert(transition(c[i], e[i]) == Some(c[i + 1].state));
    assert(transition(c[j], e[j]) == Some(c[j + 1].state));
    assert(transition(c[i + 1], e[i + 1]) == Some(c[i + 2].state));
    if sealed(c[i + 2].state) {
        no_reentry(c, e, i + 2, j);
    }
    approval_required(c, e, i + 2, j);
}

// Treat the last marker as possibly sent even with no disposition.
// Only the handler can attest to a pre-send refusal or unsent wait.
spec fn possibly_sent(e: Seq<Event>, i: int) -> bool {
    e[i] is Marked && (i + 1 == e.len()
        || (e[i + 1] != Event::Settle(Disposition::Wait)
            && e[i + 1] != Event::Settle(Disposition::NotSent)))
}

proof fn change_at_most_once(c: Seq<Call>, e: Seq<Event>, i: int, j: int)
    requires history(c, e), 0 <= i < j < e.len(), possibly_sent(e, i),
    ensures !(e[j] is Marked),
{
    if e[j] is Marked {
        retry_requires_wait(c, e, i, j);
    }
}

// Two approvals require two distinct entries into a wait. Recovery and polls
// can preserve a wait but cannot create one.
proof fn once_per_wait(c: Seq<Call>, e: Seq<Event>, i: int, j: int)
    requires history(c, e), 0 <= i < j < e.len(),
        e[i] == Event::Resume(Decision::Approved), e[j] == Event::Resume(Decision::Approved),
    ensures exists|k: int| i < k < j && (#[trigger] e[k] == Event::Settle(Disposition::Wait)
        || e[k] == Event::Settle(Disposition::Background)),
{
    assert(transition(c[i], e[i]) == Some(c[i + 1].state));
    assert(transition(c[j], e[j]) == Some(c[j + 1].state));
    wait_recorded(c, e, i + 1, j);
}

proof fn wait_recorded(c: Seq<Call>, e: Seq<Event>, i: int, j: int)
    requires history(c, e), 0 <= i <= j < c.len(),
        !(c[i].state is Waiting || c[i].state is Background),
        c[j].state is Waiting || c[j].state is Background,
    ensures exists|k: int| i <= k < j && (#[trigger] e[k] == Event::Settle(Disposition::Wait)
        || e[k] == Event::Settle(Disposition::Background)),
    decreases j - i,
{
    assert(transition(c[i], e[i]) == Some(c[i + 1].state));
    if !(c[i + 1].state is Waiting || c[i + 1].state is Background) {
        wait_recorded(c, e, i + 1, j);
    }
}
}

#[cfg(verus_only)]
verus! {
pub proof fn state_progress(c: Call, e: Event, to: State)
    requires transition(c, e) == Some(to),
    ensures
        c.state is Answered || c.state is Refused ==> to == c.state,
        to is Reading || to is Dispatching || to is Background || to is Receipt ==>
            c.state is Reading || c.state is Dispatching || c.state is Background ||
            c.state is Receipt || e is Marked || e is Schedule,
{}
}

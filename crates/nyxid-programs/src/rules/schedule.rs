#[cfg(verus_only)]
use vstd::prelude::*;

use super::{Call, Effect, Event, MAX_CALLS, MAX_READS, State, step};

/// A request to mark one prepared change. Only the current writer of the
/// run may acknowledge it, with the result of the corresponding attempt.
#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub struct Marker {
    call: Call,
    position: u32,
}

/// A fresh acknowledgment belongs to a single handler entry.
///
/// ```compile_fail,E0382
/// use nyxid_programs::rules::{Permit, send};
/// fn twice(permit: Permit) {
///     send(permit);
///     send(permit);
/// }
/// ```
#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub struct Permit {
    position: u32,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Stop,
    Mismatch,
    Reads { first: u32, count: u32 },
    Mark(Marker),
    Await(u32),
    Receipt(u32),
    Feed(u32),
    Unknown(u32),
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    AlreadyEnded,
    End,
    Unknown(u32),
}

#[cfg_attr(verus_only, verus_spec(p =>
    ensures
        p == requested(*marker),
))]
pub fn position(marker: &Marker) -> u32 {
    marker.position
}

/// Only the fresh conditional commit can acknowledge this marker.
#[cfg_attr(verus_only, verus_spec(permit =>
    ensures
        permit is Some <==> committed && prepared(marker),
        permit matches Some(p) ==> committed && acknowledged(marker) && granted(p) == requested(marker),
))]
pub fn marked(marker: Marker, committed: bool) -> Option<Permit> {
    if committed && matches!(step(marker.call, Event::Marked), Some(State::Dispatching)) {
        Some(Permit {
            position: marker.position,
        })
    } else {
        None
    }
}

#[cfg_attr(verus_only, verus_spec(p =>
    ensures
        p == granted(permit),
))]
pub fn send(permit: Permit) -> u32 {
    permit.position
}

#[cfg_attr(verus_only, verus_spec(ok =>
    ensures
        ok <==> 1 <= position <= 50 && position == next_position,
))]
pub fn accept_answer(position: u32, next_position: u32) -> bool {
    position > 0 && position <= MAX_CALLS && position == next_position
}

#[cfg_attr(verus_only, verus_spec(ok =>
    ensures
        ok <==> 1 <= position <= 50 && position == recorded && name_equal && args_equal,
))]
pub fn matches(position: u32, recorded: u32, name_equal: bool, args_equal: bool) -> bool {
    accept_answer(position, recorded) && name_equal && args_equal
}

/// A forced end also resolves outstanding background changes as unknown.
/// During normal execution the host can still wait for their receipts.
#[cfg_attr(verus_only, verus_spec(out =>
    ensures
        ending(terminal, out),
        out is End ==> forall|i: int| 0 <= i < calls.len() && i < 50
            ==> !uncertain(#[trigger] calls@[i], true),
        out matches Finish::Unknown(p) ==> 1 <= p <= calls.len() && uncertain(calls@[p - 1], true),
))]
pub fn finish(calls: &[Call], terminal: bool) -> Finish {
    if terminal {
        return Finish::AlreadyEnded;
    }
    match unknown_position(calls, true) {
        Some(p) => Finish::Unknown(p),
        None => Finish::End,
    }
}

#[cfg_attr(verus_only, verus_spec(out =>
    ensures
        out is None ==> forall|i: int| 0 <= i < calls.len() && i < 50
            ==> !uncertain(#[trigger] calls@[i], ending_run),
        out matches Some(p) ==> 1 <= p <= calls.len() && uncertain(calls@[p - 1], ending_run)
            && forall|i: int| 0 <= i < p - 1 ==> !uncertain(#[trigger] calls@[i], ending_run),
))]
fn unknown_position(calls: &[Call], ending_run: bool) -> Option<u32> {
    let mut i = 0;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= calls.len(), i <= 50,
            forall|k: int| 0 <= k < i ==> !uncertain(#[trigger] calls@[k], ending_run),
        decreases calls.len() - i,
    ))]
    while i < calls.len() && i < MAX_CALLS as usize {
        let c = calls[i];
        if matches!(c.state, State::Dispatching | State::Unknown)
            || (ending_run
                && matches!(c.effect, Effect::Change)
                && matches!(c.state, State::Background | State::Receipt))
        {
            return Some(i as u32 + 1);
        }
        i += 1;
    }
    None
}

/// Inspect all positions, including the first `fed` answers already given
/// to the engine. `prefix_checked` covers the input and every checkpoint.
/// Drain each admitted read group before requesting another. A marker in
/// this snapshot is a recovery case and can never create a permit.
#[cfg_attr(verus_only, verus_spec(a =>
    ensures
        cursor_rule(terminal, fed, a),
        calls.len() > 50 ==> a is Stop,
        !terminal && calls.len() <= 50 && (exists|i: int| 0 <= i < calls.len()
            && unresolved(#[trigger] calls@[i])) ==> a is Unknown,
        !terminal && calls.len() <= 50 && (!prefix_checked || exists|i: int|
            0 <= i < calls.len() && !(#[trigger] calls@[i]).matched) ==> a is Mismatch || a is Unknown,
        a matches Action::Unknown(p) ==> 1 <= p <= calls.len() && unresolved(calls@[p - 1])
            && forall|i: int| 0 <= i < p - 1 ==> !unresolved(#[trigger] calls@[i]),
        !terminal && calls.len() <= 50 && (fed > calls.len() || exists|i: int|
            0 <= i < fed && i < calls.len() && !settled(#[trigger] calls@[i]))
            ==> a is Mismatch || a is Unknown,
        !terminal && prefix_checked && checked(calls@, fed as int)
            && !available(calls@, fed as int) ==> a is Stop,
        admission(calls@, fed as int, a),
        a is Reads || a is Mark || a is Feed ==> prefix_checked && !terminal && available(calls@, fed as int),
        a is Feed ==> settled(calls@[fed as int]),
        a matches Action::Await(p) ==> p == fed + 1 && 1 <= p <= calls.len()
            && (calls@[p - 1].state is Waiting || calls@[p - 1].state is Background)
            && forall|i: int| 0 <= i < p - 1 ==> !parked(#[trigger] calls@[i]),
        a matches Action::Receipt(p) ==> p == fed + 1 && 1 <= p <= calls.len()
            && calls@[p - 1].state is Receipt
            && forall|i: int| 0 <= i < p - 1 ==> !parked(#[trigger] calls@[i]),
        !terminal && prefix_checked && available(calls@, fed as int) ==> {
            &&& ready_read(calls@[fed as int]) && read_window(calls@, fed as int) ==> a is Reads
            &&& calls@[fed as int].state is Waiting || calls@[fed as int].state is Background ==> a is Await
            &&& calls@[fed as int].state is Receipt ==> a is Receipt
            &&& settled(calls@[fed as int]) ==> a is Feed
            &&& calls@[fed as int].effect is Change && calls@[fed as int].state is Prepared
                && no_wait(calls@) ==> a is Mark
            &&& calls@[fed as int].state is Prepared && !(a is Reads || a is Mark) ==> a is Stop
        },
))]
pub fn next(calls: &[Call], fed: u32, prefix_checked: bool, terminal: bool) -> Action {
    if terminal || calls.len() > MAX_CALLS as usize {
        return Action::Stop;
    }
    if let Some(p) = unknown_position(calls, false) {
        return Action::Unknown(p);
    }
    if !prefix_checked || fed as usize > calls.len() {
        return Action::Mismatch;
    }
    let mut i = 0;
    // An in-flight read blocks admission but must not mask later drift.
    let mut blocked = false;
    let mut wait_end = 0usize;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            wait_end <= i <= calls.len(), fed <= calls.len() <= 50,
            wait_end > 0 ==> parked(calls@[wait_end - 1]),
            forall|k: int| wait_end <= k < i ==> !parked(#[trigger] calls@[k]),
            !terminal, prefix_checked,
            forall|k: int| 0 <= k < calls.len() ==> !unresolved(#[trigger] calls@[k]),
            blocked ==> exists|k: int| 0 <= k < i &&
                ((#[trigger] calls@[k]).state is Reading || calls@[k].state is Stopped),
            forall|k: int| 0 <= k < i ==> {
                let c = #[trigger] calls@[k];
                &&& c.matched
                &&& !blocked ==> !(c.state is Reading || c.state is Stopped)
                &&& k < fed ==> settled(c)
            },
        decreases calls.len() - i,
    ))]
    while i < calls.len() {
        let state = calls[i].state;
        if !calls[i].matched
            || (i < fed as usize && !matches!(state, State::Answered | State::Refused))
        {
            return Action::Mismatch;
        }
        if matches!(state, State::Reading | State::Stopped) {
            blocked = true;
        }
        if matches!(state, State::Waiting | State::Background | State::Receipt) {
            wait_end = i + 1;
        }
        i += 1;
    }
    let start = fed as usize;
    if blocked || start == calls.len() {
        return Action::Stop;
    }
    let first = fed + 1;
    match calls[start].state {
        State::Answered | State::Refused => Action::Feed(first),
        State::Waiting | State::Background => Action::Await(first),
        State::Receipt => Action::Receipt(first),
        State::Prepared if wait_end > 0 => {
            // The earliest read may have been re-prepared after approval.
            // A later wait must belong to that same drained group. No new
            // position or change may be admitted while a wait is buffered.
            if wait_end > start + MAX_READS as usize || !matches!(calls[start].effect, Effect::Read)
            {
                return Action::Stop;
            }
            let mut j = start + 1;
            #[cfg_attr(verus_only, verus_spec(
                invariant
                    start < j <= wait_end <= calls.len() <= 50,
                    available(calls@, start as int), prefix_checked, !terminal,
                    start == fed, ready_read(calls@[start as int]), parked(calls@[wait_end - 1]),
                    forall|k: int| start < k < j ==> buffered(#[trigger] calls@[k]),
                decreases wait_end - j,
            ))]
            while j < wait_end {
                if !matches!(calls[j].effect, Effect::Read)
                    || matches!(calls[j].state, State::Prepared)
                {
                    return Action::Stop;
                }
                j += 1;
            }
            Action::Reads { first, count: 1 }
        }
        State::Prepared => match calls[start].effect {
            Effect::Change => Action::Mark(Marker {
                call: calls[start],
                position: first,
            }),
            Effect::Read => {
                let mut count = 1u32;
                #[cfg_attr(verus_only, verus_spec(
                    invariant
                        1 <= count <= 8,
                        start + count <= calls.len() <= 50,
                        forall|k: int| start <= k < start + count ==> ready_read(#[trigger] calls@[k]),
                    decreases 8 - count,
                ))]
                while count < MAX_READS
                    && start + (count as usize) < calls.len()
                    && matches!(
                        calls[start + count as usize],
                        Call {
                            state: State::Prepared,
                            effect: Effect::Read,
                            ..
                        }
                    )
                {
                    count += 1;
                }
                Action::Reads { first, count }
            }
        },
        _ => Action::Stop,
    }
}

#[cfg(verus_only)]
verus! {
pub closed spec fn acknowledged(m: Marker) -> bool {
    super::transition::transition(m.call, Event::Marked) == Some(State::Dispatching)
}
pub closed spec fn requested(m: Marker) -> u32 { m.position }
pub closed spec fn granted(p: Permit) -> u32 { p.position }
pub closed spec fn prepared(m: Marker) -> bool {
    m.call.matched && m.call.effect is Change && m.call.state is Prepared
}

pub open spec fn unresolved(c: Call) -> bool {
    c.state is Dispatching || c.state is Unknown
}

pub open spec fn uncertain(c: Call, ending_run: bool) -> bool {
    unresolved(c) || (ending_run && c.effect is Change && (c.state is Background || c.state is Receipt))
}

pub open spec fn settled(c: Call) -> bool {
    c.state is Answered || c.state is Refused
}

pub open spec fn parked(c: Call) -> bool {
    c.state is Waiting || c.state is Background || c.state is Receipt
}

pub open spec fn ready_read(c: Call) -> bool {
    c.effect is Read && c.state is Prepared
}

pub open spec fn checked(calls: Seq<Call>, fed: int) -> bool {
    &&& 0 <= fed <= calls.len() <= 50
    &&& forall|i: int| 0 <= i < calls.len() ==> {
        let c = #[trigger] calls[i];
        &&& c.matched
        &&& !unresolved(c)
        &&& i < fed ==> settled(c)
    }
}

pub open spec fn available(calls: Seq<Call>, fed: int) -> bool {
    &&& checked(calls, fed) && fed < calls.len()
    &&& forall|i: int| 0 <= i < calls.len() ==>
        !((#[trigger] calls[i]).state is Reading || calls[i].state is Stopped)
}

pub open spec fn no_wait(calls: Seq<Call>) -> bool {
    forall|i: int| 0 <= i < calls.len() ==> !parked(#[trigger] calls[i])
}

pub open spec fn buffered(c: Call) -> bool {
    c.effect is Read && !(c.state is Prepared)
}

pub open spec fn read_window(calls: Seq<Call>, fed: int) -> bool {
    forall|i: int| 0 <= i < calls.len() && parked(#[trigger] calls[i]) ==> {
        &&& fed < i < fed + 8
        &&& forall|j: int| fed < j <= i ==> buffered(#[trigger] calls[j])
    }
}

pub open spec fn group(calls: Seq<Call>, start: int, n: int) -> bool {
    &&& 1 <= n <= 8
    &&& start + n <= calls.len()
    &&& forall|i: int| start <= i < start + n ==> ready_read(#[trigger] calls[i])
    &&& n < 8 && start + n < calls.len() ==> !ready_read(calls[start + n])
}

pub open spec fn admission(calls: Seq<Call>, fed: int, a: Action) -> bool {
    match a {
        Action::Reads { first, count } => available(calls, fed) && first == fed + 1
            && read_window(calls, fed) && (no_wait(calls) || count == 1)
            && group(calls, fed, count as int),
        Action::Mark(m) => available(calls, fed) && no_wait(calls)
            && requested(m) == fed + 1 && prepared(m)
            && calls[fed].effect is Change && calls[fed].state is Prepared,
        _ => true,
    }
}
}

#[cfg(verus_only)]
verus! {
pub open spec fn ending(terminal: bool, out: Finish) -> bool {
    out is AlreadyEnded <==> terminal
}

pub open spec fn cursor_rule(terminal: bool, fed: u32, a: Action) -> bool {
    &&& terminal ==> a is Stop
    &&& a matches Action::Feed(p) ==> p == fed + 1 && p <= 50
}

// Project successful journal commits onto the two fields that move the
// replay cursor. A crash before commit leaves the old cursor intact.
struct Cursor {
    fed: u32,
    ended: bool,
}

enum Record {
    Apply(Action),
    Finish(Finish),
    Recover,
}

spec fn ends(r: Record) -> bool {
    match r {
        Record::Apply(a) => a is Unknown || a is Mismatch,
        Record::Finish(f) => !(f is AlreadyEnded),
        Record::Recover => false,
    }
}

spec fn records(from: Cursor, r: Record, to: Cursor) -> bool {
    &&& match r {
        Record::Apply(a) => cursor_rule(from.ended, from.fed, a),
        Record::Finish(f) => ending(from.ended, f),
        Record::Recover => true,
    }
    &&& to.ended == (from.ended || ends(r))
    &&& to.fed == match r {
        Record::Apply(Action::Feed(p)) => p,
        _ => from.fed,
    }
}

spec fn run(c: Seq<Cursor>, r: Seq<Record>) -> bool {
    &&& c.len() == r.len() + 1
    &&& forall|k: int| 0 <= k < r.len() ==> #[trigger] records(c[k], r[k], c[k + 1])
}

proof fn progress(c: Seq<Cursor>, r: Seq<Record>, i: int, j: int)
    requires run(c, r), 0 <= i <= j < c.len(),
    ensures
        c[i].fed <= c[j].fed,
        c[i].ended ==> c[j].ended && c[i].fed == c[j].fed,
    decreases j - i,
{
    if i < j {
        assert(records(c[i], r[i], c[i + 1]));
        progress(c, r, i + 1, j);
    }
}

proof fn end_once(c: Seq<Cursor>, r: Seq<Record>, i: int, j: int)
    requires run(c, r), 0 <= i < j < r.len(), ends(r[i]),
    ensures
        !ends(r[j]),
        r[j] matches Record::Apply(a) ==> a is Stop,
{
    assert(records(c[i], r[i], c[i + 1]));
    progress(c, r, i + 1, j);
    assert(records(c[j], r[j], c[j + 1]));
}

proof fn feed_in_order(c: Seq<Cursor>, r: Seq<Record>, i: int, j: int, p: u32, q: u32)
    requires run(c, r), 0 <= i < j < r.len(),
        r[i] == Record::Apply(Action::Feed(p)), r[j] == Record::Apply(Action::Feed(q)),
    ensures 1 <= p < q <= 50,
{
    assert(records(c[i], r[i], c[i + 1]));
    progress(c, r, i + 1, j);
    assert(records(c[j], r[j], c[j + 1]));
}
}

#[cfg(verus_only)]
verus! {
// A batch may complete in any order. Count a background owner as open
// until the receipt settles the operation.
spec fn active(c: Call) -> bool {
    c.state is Reading || c.state is Dispatching || c.state is Background || c.state is Receipt
}

spec fn compatible(calls: Seq<Call>, i: int, j: int) -> bool {
    &&& active(calls[i]) && active(calls[j]) ==>
        calls[i].effect is Read && calls[j].effect is Read && j - i < 8
    &&& active(calls[j]) && calls[j].effect is Change ==> settled(calls[i])
}

spec fn applied(from: Call, to: Call, a: Action, fed: int, i: int, event: Event) -> bool {
    &&& super::transition::transition(from, event) == Some(to.state)
    &&& event is Marked ==> a is Mark && i == fed
    &&& event is Schedule ==> (a matches Action::Reads { first, count } && fed <= i < fed + count)
}

// A journal update may apply any subset of the selected batch, settle
// outstanding work, recover, or append prepared calls.
spec fn update(before: Seq<Call>, after: Seq<Call>, a: Action, fed: int, i: int) -> bool {
    if i >= before.len() {
        after[i].state is Prepared
    } else {
        &&& before[i].effect == after[i].effect
        &&& before[i].state == after[i].state || exists|event: Event|
            #[trigger] applied(before[i], after[i], a, fed, i, event)
    }
}

proof fn active_source(before: Seq<Call>, after: Seq<Call>, a: Action, fed: int, i: int)
    requires 0 <= i < after.len(), before.len() <= after.len(),
        update(before, after, a, fed, i), admission(before, fed, a),
    ensures
        i < before.len() && settled(before[i]) ==> settled(after[i]),
        active(after[i]) ==> i < before.len() && (
            active(before[i]) ||
            (a is Mark && i == fed && after[i].effect is Change) ||
            (a is Reads && fed <= i < fed + 8 && after[i].effect is Read)),
{
    if i < before.len() && before[i].state != after[i].state {
        let e = choose|event: Event| applied(before[i], after[i], a, fed, i, event);
        super::transition::state_progress(before[i], e, after[i].state);
        if e is Schedule {
            assert(ready_read(before[i]));
        }
    }
}

// Pairwise distance below eight bounds even a group with holes to eight
// positions. Prove preservation for every pair, starting with no open calls.
proof fn isolation_preserved(
    before: Seq<Call>, after: Seq<Call>, a: Action, fed: int, i: int, j: int,
)
    requires
        0 <= i < j < after.len(), before.len() <= after.len(),
        j < before.len() ==> compatible(before, i, j),
        admission(before, fed, a),
        update(before, after, a, fed, i), update(before, after, a, fed, j),
    ensures compatible(after, i, j),
{
    active_source(before, after, a, fed, i);
    active_source(before, after, a, fed, j);
    if a is Mark && j < before.len() {
        assert(!active(before[i]) && !active(before[j]));
    }
    if a is Reads && j < before.len() && active(before[j]) {
        assert(parked(before[j]));
        assert(buffered(before[j]));
    }
}

// Positions are append-only while the run remains live. A restart may
// leave every position unchanged or apply the recovery transition.
spec fn batch(before: Seq<Call>, after: Seq<Call>, a: Action, fed: int) -> bool {
    &&& before.len() <= after.len()
    &&& admission(before, fed, a)
    &&& forall|i: int| 0 <= i < after.len() ==> #[trigger] update(before, after, a, fed, i)
}

proof fn isolation(journals: Seq<Seq<Call>>, actions: Seq<Action>, fed: Seq<int>, n: int)
    requires
        journals.len() == actions.len() + 1, fed.len() == actions.len(),
        journals[0].len() == 0, 0 <= n < journals.len(),
        forall|k: int| 0 <= k < actions.len() ==>
            #[trigger] batch(journals[k], journals[k + 1], actions[k], fed[k]),
    ensures forall|i: int, j: int| 0 <= i < j < journals[n].len()
        ==> #[trigger] compatible(journals[n], i, j),
    decreases n,
{
    if n > 0 {
        isolation(journals, actions, fed, n - 1);
        let k = n - 1;
        assert(batch(journals[k], journals[k + 1], actions[k], fed[k]));
        assert forall|i: int, j: int| 0 <= i < j < journals[n].len()
            implies #[trigger] compatible(journals[n], i, j) by {
            isolation_preserved(journals[k], journals[n], actions[k], fed[k], i, j);
        }
    }
}
}

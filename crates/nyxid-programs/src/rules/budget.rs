#[cfg(verus_only)]
use vstd::prelude::*;

#[cfg_attr(verus_only, verus_verify)]
pub const MAX_ANSWER: u64 = 1_048_576;
#[cfg_attr(verus_only, verus_verify)]
pub const MAX_ANSWERS: u64 = 4_194_304;
#[cfg_attr(verus_only, verus_verify)]
pub const MAX_REPLAY_FUEL: u64 = 2_000_000_000;
#[cfg_attr(verus_only, verus_verify)]
pub const MAX_FUEL: u64 = 10_000_000_000;
#[cfg_attr(verus_only, verus_verify)]
pub const MAX_VALUE: u64 = 262_144;
#[cfg_attr(verus_only, verus_verify)]
pub const CHAT_BYTES: u64 = 9_000;
#[cfg_attr(verus_only, verus_verify)]
pub const CLIENT_BYTES: u64 = 24_576;

#[cfg_attr(verus_only, verus_spec(sum =>
    ensures
        sum is Some <==> used + cost <= limit,
        sum matches Some(total) ==> total == used + cost && used <= total <= limit,
))]
pub fn charge(used: u64, cost: u64, limit: u64) -> Option<u64> {
    if used > limit || cost > limit - used {
        None
    } else {
        Some(used + cost)
    }
}

#[cfg_attr(verus_only, verus_spec(sum =>
    ensures
        accounted(used, bytes, 1_048_576, 4_194_304, sum),
))]
pub fn charge_answer(used: u64, bytes: u64) -> Option<u64> {
    if bytes > MAX_ANSWER {
        None
    } else {
        charge(used, bytes, MAX_ANSWERS)
    }
}

#[cfg_attr(verus_only, verus_spec(sum =>
    ensures
        accounted(used, fuel, 2_000_000_000, 10_000_000_000, sum),
))]
pub fn charge_fuel(used: u64, fuel: u64) -> Option<u64> {
    if fuel > MAX_REPLAY_FUEL {
        None
    } else {
        charge(used, fuel, MAX_FUEL)
    }
}

#[cfg_attr(verus_only, verus_spec(ok =>
    ensures
        ok ==> wire <= limit && wire <= 24_576 && kept <= full && kept <= 262_144,
        ok && limit == CHAT_BYTES ==> wire <= 9_000,
        ok && kept < full ==> marked,
        wire <= limit && wire <= 24_576 && kept <= full && kept <= 262_144
            && (marked || kept == full) ==> ok,
))]
pub fn fits(wire: u64, limit: u64, kept: u64, full: u64, marked: bool) -> bool {
    wire <= limit
        && wire <= CLIENT_BYTES
        && kept <= MAX_VALUE
        && kept <= full
        && (kept == full || marked)
}

#[cfg(verus_only)]
verus! {
pub open spec fn accounted(used: u64, cost: u64, single: u64, limit: u64, sum: Option<u64>) -> bool {
    &&& sum is Some <==> cost <= single && used + cost <= limit
    &&& sum matches Some(total) ==> total == used + cost && total <= limit
}

spec fn total(costs: Seq<u64>, n: int) -> int
    decreases n,
{
    if n <= 0 { 0 } else { total(costs, n - 1) + costs[n - 1] }
}

// Both meters use this relation. Recovering the same durable balance
// contributes zero. A rejected debit cannot enter the accepted history.
proof fn cumulative_bound(costs: Seq<u64>, balances: Seq<u64>, single: u64, limit: u64, n: int)
    requires
        balances.len() == costs.len() + 1, balances[0] == 0,
        0 <= n <= costs.len(),
        forall|i: int| 0 <= i < costs.len() ==>
            accounted(balances[i], #[trigger] costs[i], single, limit, Some(balances[i + 1])),
    ensures
        total(costs, n) == balances[n] as int,
        total(costs, n) <= limit,
        forall|i: int| 0 <= i < n ==> #[trigger] costs[i] <= single,
    decreases n,
{
    if n > 0 {
        cumulative_bound(costs, balances, single, limit, n - 1);
        assert(accounted(balances[n - 1], costs[n - 1], single, limit, Some(balances[n])));
        assert forall|i: int| 0 <= i < n implies #[trigger] costs[i] <= single by {
            assert(accounted(balances[i], costs[i], single, limit, Some(balances[i + 1])));
        }
    }
}
}

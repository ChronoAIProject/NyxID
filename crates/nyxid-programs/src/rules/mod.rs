//! Decisions over the journal of one program. Positions start at one.

#![cfg_attr(verus_only, feature(proc_macro_hygiene))]

#[cfg(verus_only)]
use vstd::prelude::*;

mod budget;
mod schedule;
mod transition;

pub use budget::*;
pub use schedule::*;
pub use transition::*;

#[cfg_attr(verus_only, verus_verify)]
pub const MAX_CALLS: u32 = 50;
#[cfg_attr(verus_only, verus_verify)]
pub const MAX_READS: u32 = 8;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Read,
    Change,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Prepared,
    Reading,
    Dispatching,
    Waiting,
    Background,
    Receipt,
    Answered,
    Refused,
    Unknown,
    Stopped,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Call {
    pub effect: Effect,
    pub state: State,
    pub matched: bool,
}

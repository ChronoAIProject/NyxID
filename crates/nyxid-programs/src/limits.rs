//! Host policy. The coordinator checks execution bounds. Journal and Tools
//! enforce the durable admission, retention and owner rate bounds.
use crate::rules;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub source: usize,
    pub name: usize,
    pub arguments: usize,
    pub calls: usize,
    pub reads: usize,
    pub answer: usize,
    pub answers: usize,
    pub fuel: u64,
    pub active_ms: u64,
    pub service_ms: u64,
    pub min_wait_seconds: i64,
    pub run_ms: u64,
    pub chat: usize,
    pub external: usize,
    pub diagnostic: usize,
    pub queue: usize,
    pub queue_ms: u64,
    pub repeat_ms: u64,
    pub running: usize,
    pub waiting: usize,
    pub owner_running: usize,
    pub owner_waiting: usize,
    pub owner_calls_per_second: u32,
    pub owner_burst: u32,
}

pub const DEFAULT: Limits = Limits {
    source: program_engine::Limits::CODE.program as usize,
    name: 200,
    arguments: 32_768,
    calls: rules::MAX_CALLS as usize,
    reads: rules::MAX_READS as usize,
    answer: rules::MAX_ANSWER as usize,
    answers: rules::MAX_ANSWERS as usize,
    fuel: rules::MAX_FUEL,
    active_ms: 120_000,
    service_ms: 30_000,
    min_wait_seconds: 10,
    run_ms: 86_400_000,
    chat: rules::CHAT_BYTES as usize,
    external: rules::CLIENT_BYTES as usize,
    diagnostic: 500,
    queue: 32,
    queue_ms: 5_000,
    repeat_ms: 600_000,
    running: 4,
    waiting: 10,
    owner_running: 8,
    owner_waiting: 20,
    owner_calls_per_second: 20,
    owner_burst: 50,
};

impl Default for Limits {
    fn default() -> Self {
        DEFAULT
    }
}

impl Limits {
    pub const fn wait_reserve_ms(&self) -> u64 {
        self.service_ms.saturating_add(5_000)
    }

    pub(crate) fn validate(&self) -> Result<(), crate::HostError> {
        use crate::HostError::InvalidLimit;
        macro_rules! check {
            ($($field:ident),*) => {$(
                if !(1..=DEFAULT.$field).contains(&self.$field) {
                    return Err(InvalidLimit(stringify!($field)));
                }
            )*};
        }
        check!(
            source,
            name,
            calls,
            reads,
            fuel,
            min_wait_seconds,
            run_ms,
            queue,
            queue_ms,
            repeat_ms,
            running,
            waiting,
            owner_running,
            owner_waiting,
            owner_calls_per_second,
            owner_burst
        );
        // Even the smallest argument is an object. A diagnostic can start
        // with a four-byte scalar. Source may be a single empty statement.
        if !(2..=DEFAULT.arguments).contains(&self.arguments) {
            return Err(InvalidLimit("arguments"));
        }
        if !(4..=DEFAULT.diagnostic).contains(&self.diagnostic) {
            return Err(InvalidLimit("diagnostic"));
        }
        // The largest answer::unavailable rejection includes the full
        // success warning and a seven-digit max_bytes. It must be catchable.
        const MIN_ANSWER: usize = 173;
        if !(MIN_ANSWER..=DEFAULT.answer).contains(&self.answer) {
            return Err(InvalidLimit("answer"));
        }
        if !(MIN_ANSWER..=DEFAULT.answers).contains(&self.answers) {
            return Err(InvalidLimit("answers"));
        }
        // Leave room for the fixed envelope, including a waiting decision.
        if !(512..=DEFAULT.chat).contains(&self.chat) {
            return Err(InvalidLimit("chat"));
        }
        if !(512..=DEFAULT.external).contains(&self.external) {
            return Err(InvalidLimit("external"));
        }
        if !(1..=600_000).contains(&self.active_ms) {
            return Err(InvalidLimit("active_ms"));
        }
        if !(1..=120_000).contains(&self.service_ms) || self.service_ms > self.active_ms {
            return Err(InvalidLimit("service_ms"));
        }
        Ok(())
    }
}

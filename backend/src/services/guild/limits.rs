pub(super) const MAX_CONFIG_BYTES: usize = 16 * 1024;
pub(crate) const MAX_PUSH_BYTES: usize = 1024 * 1024;
pub(crate) const PUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(9);
pub(super) const MAX_BATCH_EVENTS: usize = 100;
pub(super) const RECEIPT_TTL: chrono::TimeDelta = chrono::TimeDelta::days(90);

pub(super) const DIRECTORY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
pub(super) const ELIGIBILITY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
pub(super) const ELIGIBILITY_BATCH: i64 = 100;
pub(super) const RUNTIME_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(120);
pub(super) const TOKEN_MARGIN_SECONDS: i64 = 60;
pub(super) const SYNC_SWEEP: std::time::Duration = std::time::Duration::from_secs(15);
pub(super) const SYNC_LEASE: chrono::TimeDelta = chrono::TimeDelta::seconds(60);
pub(super) const SYNC_RETRY: chrono::TimeDelta = chrono::TimeDelta::minutes(1);
/// Levels below a goal. A department, one below it and a joint part of a
/// second department still leave room for the person who does the work.
pub(crate) const MAX_DEPTH: u32 = 6;
pub(super) const GOALS_PER_MESSAGE: u64 = 10;
pub(super) const CHILDREN_PER_PARENT: u32 = 20;
pub(super) const DESCENDANTS_PER_ROOT: u32 = 100;
pub(super) const OPEN_CHILDREN_ATTEMPTS: u32 = 4;
pub(super) const STARTS_PER_ROOT: u32 = 1_000;
pub(super) const MAX_AUTOMATIC_REPEATS: u32 = 2;
pub(super) const TURNS_PER_AGENT: u32 = 1;
pub(super) const OPEN_GOALS_PER_AGENT: u32 = 20;

pub(super) const fn open_goals(ready: bool) -> u32 {
    if ready {
        OPEN_GOALS_PER_AGENT
    } else {
        TURNS_PER_AGENT
    }
}

pub(super) const fn accepts_open_goals(count: u32) -> bool {
    matches!(count, TURNS_PER_AGENT | OPEN_GOALS_PER_AGENT)
}

pub(super) const LOCAL_LEASE_MS: i64 = 30_000;
pub(super) const LOCAL_RENEW_SECONDS: u64 = 10;
pub(super) const LEASE_SECONDS: u32 = 120;
pub(super) const HEARTBEAT_SECONDS: u64 = 40;
pub(super) const SAFETY_SECONDS: u64 = 5;
pub(super) const ANSWERS_PER_ROOT: u32 = 1_000;
pub(super) const ANSWER_QUEUE_RETRY: chrono::TimeDelta = chrono::TimeDelta::seconds(5);
pub(super) const REVIEW_CHARS: usize = 48_000;
pub(super) const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
pub(super) const ANSWER_ATTEMPTS: usize = 2;
pub(super) const ANSWER_CHARS: usize = 16_000;
pub(super) const MAX_WORKERS: usize = 16;
pub(super) const CARD_SETTLE_SECONDS: i64 = 20;
pub(super) const METER_GRACE: std::time::Duration = std::time::Duration::from_secs(5);
pub(super) const MAX_PENDING: usize = 200;
pub(super) const CAPACITY_WAIT_SECONDS: i64 = 60;
pub(super) const MAX_ACTION_BYTES: usize = 32 * 1024;
pub(super) const MAX_INPUT_BYTES: usize = 96 * 1024;
/// The workspace note with an owner's decision, uncut.
pub(crate) const MAX_NOTE_CHARS: usize = 3000;
pub(super) const MAX_SUMMARY_CHARS: usize = 20_000;
pub(crate) const MAX_LIVE_INPUTS: usize = 20;
pub(super) const REPLAY_DAYS: i64 = 7;
pub(super) const RUN_MINUTES: u32 = 30;
/// Parts can queue behind other work for days. Every round starts it again.
pub(super) const CHILD_WAIT: chrono::TimeDelta = chrono::TimeDelta::days(5);
pub(super) const SYNTHESIS_ROUNDS: i32 = 60;
pub(super) const WAIT_STARTS: i32 = 2;
pub(super) const RETURN_RETRY: std::time::Duration = std::time::Duration::from_secs(2);
pub(super) const CONTACTS: usize = 25;
pub(super) const QUESTION_SECONDS: u32 = 600;
pub(super) const WAITING_QUESTIONS: i32 = 4;
pub(super) const FOLLOW_UPS: u32 = 25;
pub(super) const CHAT_CONTINUATIONS: i32 = 30;
pub(super) const MAX_LINE_MESSAGES: u32 = 200;

/// High enough that the agents of an automated workspace never reach it with
/// the places they have. The limit that people see and set is the one of the
/// workspace. These only stop a fault that starts work without end.
pub(super) struct Allowance {
    pub work_hour: u32,
    pub work_day: u32,
    pub question_hour: u32,
    pub question_day: u32,
    pub answer_slots: u32,
}

pub(super) const fn allowance(owner: crate::models::guild_share::OwnerKind) -> Allowance {
    use crate::models::guild_share::OwnerKind;
    match owner {
        OwnerKind::Person => Allowance {
            work_hour: 2_000,
            work_day: 20_000,
            question_hour: 4_000,
            question_day: 40_000,
            answer_slots: 1,
        },
        OwnerKind::Organization => Allowance {
            work_hour: 8_000,
            work_day: 80_000,
            question_hour: 16_000,
            question_day: 160_000,
            answer_slots: 3,
        },
    }
}

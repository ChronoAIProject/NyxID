//! Limits shared by execution, discovery and the storage adapter.
use crate::rules;
use program_engine::Limits;

pub const SOURCE: usize = Limits::CODE.program as usize;
pub const NAME: usize = 200;
pub const ARGUMENTS: usize = 32_768;
pub const CALLS: usize = rules::MAX_CALLS as usize;
pub const READS: usize = rules::MAX_READS as usize;
pub const ANSWER: usize = Limits::CODE.answer as usize;
pub const ANSWERS: usize = rules::MAX_ANSWERS as usize;
pub const FUEL: u64 = rules::MAX_FUEL;
pub const ACTIVE_MS: u64 = 120_000;
pub const SERVICE_MS: u64 = 30_000;
pub const WAIT_RESERVE_MS: u64 = SERVICE_MS + 5_000;
pub const MIN_WAIT_SECONDS: i64 = 10;
pub const RUN_MS: u64 = 86_400_000;
pub const CHAT: usize = rules::CHAT_BYTES as usize;
pub const EXTERNAL: usize = rules::CLIENT_BYTES as usize;
pub const DIAGNOSTIC: usize = 500;
pub const QUEUE: usize = 32;
pub const QUEUE_MS: u64 = 5_000;
pub const REPEAT_MS: u64 = 600_000;
pub const RUNNING: usize = 4;
pub const WAITING: usize = 10;
pub const OWNER_RUNNING: usize = 8;
pub const OWNER_WAITING: usize = 20;
pub const OWNER_CALLS_PER_SECOND: u32 = 20;
pub const OWNER_BURST: u32 = 50;

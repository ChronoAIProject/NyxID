use bson::{Binary, DateTime};
use serde::{Deserialize, Serialize};

pub const RETENTION_MS: i64 = 30 * 86_400_000;
pub const RUNS: &str = "mcp_program_runs";
pub const CALLERS: &str = "mcp_program_callers";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Interrupted,
    Waiting,
    Done,
    Error,
    Expired,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PositionState {
    Prepared,
    NotSent,
    Waiting,
    Dispatching,
    Answered,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Effect {
    Read,
    Change,
}

#[derive(Serialize, Deserialize)]
pub struct Sealed {
    pub revision: i64,
    pub ciphertext: Binary,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Ask(i32),
    Answer(i32),
}

#[derive(Serialize, Deserialize)]
pub struct Position {
    pub state: PositionState,
    pub effect: Effect,
    pub attempt: i32,
    pub bytes: i64,
    pub payload: Option<Sealed>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_digest: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct McpProgramRun {
    #[serde(rename = "_id")]
    pub id: String,
    pub owner_id: String,
    pub caller: String,
    pub fingerprint: String,
    pub sequence: i64,
    pub state: RunState,
    pub lease_token: Option<String>,
    pub lease_expires_at: Option<DateTime>,
    pub generation: i64,
    pub created_at: DateTime,
    pub updated_at: DateTime,
    pub expires_at: DateTime,
    pub wait_expires_at: Option<DateTime>,
    pub finished_at: Option<DateTime>,
    pub answer_expires_at: Option<DateTime>,
    pub purge_at: Option<DateTime>,
    pub calls: i32,
    pub changes: i32,
    pub steps: i64,
    pub engine: String,
    pub fuel: i64,
    pub program: Option<Sealed>,
    pub input: Option<Sealed>,
    pub checkpoint: Option<Sealed>,
    pub journal: Vec<Position>,
    pub history: Vec<Event>,
    pub replays: Vec<Sealed>,
    pub final_answer: Option<Sealed>,
    pub operation_digest: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct McpProgramCaller {
    #[serde(rename = "_id")]
    pub id: String,
    pub owner_id: String,
    /// A caller can act for an organization. The aggregate row belongs to
    /// that organization while the caller row retains its erasure owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_owner_id: Option<String>,
    pub sequence: i64,
    pub revision: i64,
    pub running: Vec<String>,
    pub waiting: Vec<String>,
    pub updated_at: DateTime,
    pub purge_at: Option<DateTime>,
}

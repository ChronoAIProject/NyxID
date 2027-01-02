//! Host boundaries. A journal and a tools adapter are bound to one authenticated
//! caller, including the effective credential, scope, audience and source turn.
use crate::answer::{Counts, Output};
use async_trait::async_trait;
use program_engine::{CodeId, Data, Entry, Program, Replay, Request};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

pub type Result<T> = std::result::Result<T, Failure>;
pub type Answer = std::result::Result<Data, Data>;
pub type Turn = std::result::Result<Replay, program_engine::Error>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Failure(pub &'static str);

#[derive(Clone, Copy)]
pub enum Selector {
    Latest,
    New,
    Id(Uuid),
}

pub struct Selected<L> {
    pub id: String,
    pub lease: L,
}

pub enum Selection<L> {
    Acquired(Selected<L>),
    Closed(Output),
    Waiting(Wait),
}

/// The adapter compares this snapshot again against the handler's actual
/// preparation before any approval or provider work.
#[derive(Clone, PartialEq)]
pub struct Binding {
    pub connection: String,
    pub destination: String,
    pub operation: String,
    pub generations: Value,
    pub read: bool,
}

#[derive(Clone)]
pub struct Prepared {
    pub request: Request,
    pub binding: Binding,
    pub attempt: u32,
    /// A durable, approved retry. The caller cannot choose this capability.
    pub continuation: Option<Pending>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    ApprovalRequired,
    AcknowledgementRequired,
    SharedConnectionConsentRequired,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pending {
    pub reference: String,
    pub reason: Reason,
    pub background: bool,
    #[serde(default)]
    pub assistant_proposal: bool,
    pub expires_ms: u64,
}

impl Pending {
    pub fn receipt_only(&self) -> bool {
        self.background || self.assistant_proposal
    }
}

#[derive(Clone)]
pub struct Wait {
    pub id: String,
    pub position: u32,
    pub pending: Pending,
    pub read: bool,
    pub counts: Counts,
}

pub struct Resolution<'a> {
    pub decision: crate::rules::Decision,
    /// Project the verified result only after acquiring the resume lease.
    /// Projection may attach media to the caller's live turn.
    pub receipt: Option<futures::future::BoxFuture<'a, Reply>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Stop {
    Denied,
    Expired,
    Cancelled,
    Revoked,
    TimeLimit,
    WaitingLimit,
    WorkspaceBusy,
    AnswerTooLarge,
    AnswersTooLarge,
}

impl Stop {
    pub fn failure(&self) -> Failure {
        Failure(match self {
            Self::Denied => "denied",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
            Self::Revoked => "authority_changed",
            Self::TimeLimit => "time_limit",
            Self::WaitingLimit => "waiting_limit",
            Self::WorkspaceBusy => "workspace_card_pending",
            Self::AnswerTooLarge => "answer_too_large",
            Self::AnswersTooLarge => "answers_too_large",
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub enum Reply {
    Stopped(Stop),
    Known(Answer),
    Refused(Data),
    Failed(Data),
    Wait(Pending),
}

#[derive(Clone)]
pub struct Boundary {
    pub after_entries: usize,
    pub identity: CodeId,
    pub replay: Replay,
}

/// A read group is durably scheduled before handler entry. Until its
/// dispositions are stored, recovery treats missing members as lost reads.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Progress {
    pub active_ms: u64,
    pub reads: Vec<(u32, u32)>,
    pub ready: Vec<(u32, Reply)>,
}

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::time::{Duration, Instant};

#[derive(Default)]
struct Pauses {
    waiting: usize,
    since: Option<Instant>,
    total: Duration,
}

impl Pauses {
    fn elapsed(&self) -> Duration {
        self.total + self.since.map_or(Duration::ZERO, |start| start.elapsed())
    }
}

/// The lease excludes the union of connected waits. Each parallel call
/// separately excludes only its own wait from its service timeout.
#[derive(Clone, Default)]
pub struct ActiveTime {
    pub(crate) limits: Arc<crate::Limits>,
    pub(crate) start: u64,
    pub(crate) prior: u64,
    lease: Arc<Mutex<Pauses>>,
    call: Arc<Mutex<Pauses>>,
    sent: Arc<AtomicBool>,
}

pub struct ConnectedPause(ActiveTime);
impl Drop for ConnectedPause {
    fn drop(&mut self) {
        for meter in [&self.0.lease, &self.0.call] {
            let mut meter = meter.lock().unwrap();
            meter.waiting -= 1;
            if meter.waiting == 0 {
                meter.total = meter.elapsed();
                meter.since = None;
            }
        }
    }
}

impl ActiveTime {
    pub(crate) fn new(start: u64, limits: Arc<crate::Limits>) -> Self {
        Self {
            limits,
            start,
            ..Self::default()
        }
    }

    pub(crate) fn for_call(&self) -> Self {
        Self {
            limits: self.limits.clone(),
            start: self.start,
            prior: self.prior,
            lease: self.lease.clone(),
            ..Self::default()
        }
    }

    pub fn limits(&self) -> &crate::Limits {
        &self.limits
    }

    pub fn elapsed(&self, now: u64) -> u64 {
        let paused = self.lease.lock().unwrap().elapsed().as_millis() as u64;
        let limit = self.limits.active_ms;
        crate::rules::charge(
            self.prior,
            now.saturating_sub(self.start).saturating_sub(paused),
            limit,
        )
        .unwrap_or(limit)
    }

    pub fn wait_budget_ms(&self, now: u64) -> u64 {
        self.limits
            .active_ms
            .saturating_sub(self.elapsed(now))
            .saturating_sub(self.limits.wait_reserve_ms())
    }

    pub fn pause(&self) -> ConnectedPause {
        for meter in [&self.lease, &self.call] {
            let mut meter = meter.lock().unwrap();
            meter.waiting += 1;
            meter.since.get_or_insert_with(Instant::now);
        }
        ConnectedPause(self.clone())
    }

    /// Called by the transport at the last boundary before a possible send.
    pub fn dispatching(&self) {
        self.sent.store(true, Ordering::Release);
    }

    pub(crate) async fn timed(
        &self,
        remaining: u64,
        future: impl std::future::Future<Output = Reply>,
    ) -> Reply {
        let service = Duration::from_millis(self.limits.service_ms.min(remaining));
        let maximum =
            Duration::from_millis(remaining.saturating_sub(self.limits.wait_reserve_ms()));
        let start = Instant::now();
        tokio::pin!(future);
        loop {
            let allowance = service + self.call.lock().unwrap().elapsed().min(maximum);
            let Some(left) = allowance
                .checked_sub(start.elapsed())
                .filter(|d| !d.is_zero())
            else {
                return if self.sent.load(Ordering::Acquire) {
                    Reply::Failed(crate::answer::failed(None))
                } else {
                    Reply::Stopped(Stop::TimeLimit)
                };
            };
            if let Ok(reply) = tokio::time::timeout(left, &mut future).await {
                return reply;
            }
        }
    }
}

#[derive(Default, Clone)]
pub struct History {
    /// The host prelude sealed at admission, including across deployments.
    pub prelude: Option<String>,
    pub boundaries: Vec<Boundary>,
    pub entries: Vec<Entry>,
    pub prepared: Vec<Prepared>,
    pub progress: Progress,
    pub fuel_used: u64,
    pub counts: Counts,
    pub dispatching: Option<u32>,
}

#[async_trait]
pub trait Journal: Sync {
    type Lease: Send + Sync;

    fn caller(&self) -> &str;
    async fn admit(
        &self,
        program: &Program,
        input: &Data,
        selector: Selector,
    ) -> Result<Selection<Self::Lease>>;
    /// Commit the position, original deadline and waiting slot together.
    async fn park(&self, lease: &Self::Lease, wait: &Wait, progress: &Progress) -> Result<Wait>;
    /// CAS the exact wait to a fresh lease, advancing the attempt only for
    /// caller-owned work. A background owner retains its dispatch marker.
    async fn resume(
        &self,
        program: &Program,
        input: &Data,
        wait: &Wait,
    ) -> Result<Selected<Self::Lease>>;
    async fn stop(
        &self,
        program: &Program,
        input: &Data,
        wait: &Wait,
        output: &Output,
    ) -> Result<()>;
    async fn renew(&self, lease: &Self::Lease) -> Result<()>;
    /// Verify caller, original program and ordered input before returning history.
    async fn history(
        &self,
        lease: &Self::Lease,
        program: &Program,
        input: &Data,
    ) -> Result<History>;
    async fn checkpoint(
        &self,
        lease: &Self::Lease,
        id: &CodeId,
        turn: &Turn,
        progress: &Progress,
    ) -> Result<()>;
    async fn charge_check(&self, lease: &Self::Lease, fuel: u64) -> Result<()>;
    async fn prepare(&self, lease: &Self::Lease, call: &Prepared) -> Result<()>;
    /// Schedule a read group, then persist each arriving disposition without
    /// adding any Answer event. Only answer() advances the replay prefix.
    async fn progress(&self, lease: &Self::Lease, progress: &Progress) -> Result<()>;
    /// Check the cross-run operation claim and commit a conditional marker.
    /// Only a definite, fresh commit may return Ok.
    async fn mark(&self, lease: &Self::Lease, call: &Prepared) -> Result<()>;
    /// Release a proven unsent marker and stop in one transaction.
    async fn stop_unsent(&self, lease: &Self::Lease, n: u32, out: &Output) -> Result<()>;
    async fn refuse(&self, lease: &Self::Lease, n: u32, refusal: &Data) -> Result<()>;
    async fn unknown(&self, lease: &Self::Lease, n: u32) -> Result<()>;
    /// A size failure on a marked operation commits its known effect and
    /// terminal size error together. It cannot leave the marker unresolved.
    async fn answer(&self, lease: &Self::Lease, n: u32, answer: &Answer) -> Result<()>;
    /// Retain the numbered timeout for a resumed read even without changes.
    /// A journal with selective retention must override this method. Close
    /// the run at the pending or just-answered receipt before further replay.
    /// Preserve a committed answer when its write used the last active time.
    async fn finish_read_timeout(
        &self,
        lease: &Self::Lease,
        _n: u32,
        output: &Output,
    ) -> Result<()> {
        self.finish(lease, output).await
    }
    async fn finish(&self, lease: &Self::Lease, output: &Output) -> Result<()>;
}

#[async_trait]
pub trait Tools<L>: Sync {
    /// Recheck the switch, serving readiness, credential and cancellation.
    async fn live(&self) -> Result<()>;
    /// Take the key and owner permits before the first preparation of an
    /// occurrence in this execution. Waiting consumes active time.
    async fn admit_call(&self) -> Result<()>;
    async fn prepare(&self, request: &Request) -> Result<Binding>;
    async fn call(&self, lease: &L, call: &Prepared, active: ActiveTime) -> Reply;
    /// Only consult the authoritative owner. Never consume a grant or send.
    /// A pending poll costs no active time. For an approved receipt-only
    /// wait the runner charges this lookup, including any stored result read.
    /// Defer projection and other effects to the winning lease's receipt future.
    async fn decision(&self, pending: &Pending) -> Result<Resolution<'_>>;
}

pub trait Clock: Sync {
    fn now_ms(&self) -> u64;
}

pub struct SystemClock;
impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        chrono::Utc::now().timestamp_millis().max(0) as u64
    }
}

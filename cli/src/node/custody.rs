//! Observe credential custody using real opens and key-service retrievals under
//! the worker's OS identity. Missing services/objects never establish denial.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::{io::AsyncWriteExt, process::Command};

use super::{config::NodeConfig, machine::process::Identity};

const CADENCE: Duration = Duration::from_secs(60);
const BOUND: Duration = Duration::from_secs(5);
const KILL_WAIT: Duration = Duration::from_secs(1);
const FRESH_REUSE: Duration = Duration::from_secs(30);
const RETRY_CADENCE: Duration = Duration::from_secs(5);
const IN_FLIGHT_WAIT: Duration = Duration::from_secs(10);
const REQUEST_LIMIT: u64 = 64 * 1024;
const WARNING: &str = "Node credential custody is not verified: agent commands or browsers may access node tokens, signing secrets and stored credentials. Use a separated Linux supervisor with private node storage; install the node executable where every worker identity can execute it (e.g. /usr/local/bin); shared_legacy retains the owner's OS access.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Observation {
    Denied,
    Accessible,
    Unknown,
}

impl Observation {
    fn exit_code(self) -> i32 {
        match self {
            Self::Denied => 40,
            Self::Accessible => 41,
            Self::Unknown => 42,
        }
    }
    fn from_exit(code: Option<i32>) -> Self {
        match code {
            Some(40) => Self::Denied,
            Some(41) => Self::Accessible,
            _ => Self::Unknown,
        }
    }
    fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Accessible, _) | (_, Self::Accessible) => Self::Accessible,
            (Self::Denied, Self::Denied) => Self::Denied,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Status {
    pub(crate) command: Observation,
    pub(crate) browser: Observation,
    pub(crate) developer: Observation,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            command: Observation::Unknown,
            browser: Observation::Unknown,
            developer: Observation::Unknown,
        }
    }
}

type IdentityStamp = Vec<Option<(u32, u32, Vec<u32>)>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Role {
    Command,
    Browser,
    Developer,
}

impl Role {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Browser => "browser",
            Self::Developer => "developer",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureKind {
    NotObserved,
    ObservationExpired,
    StorageDirectoryUntrusted,
    ConfigFileUntrusted,
    TargetValidationFailed,
    StorageDirectoryChanged,
    StorageBackendUnsupported,
    IdentityMissing,
    IdentityChanged,
    SameUidAsSupervisor,
    HelperNotExecutable,
    HelperSpawnFailed,
    ProbeTimeout,
    FileAccessible,
    FileProbeInconclusive,
    KeychainSeedFailed,
    KeychainAccessible,
    KeychainProbeInconclusive,
    KeychainCleanupFailed,
}

impl FailureKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::NotObserved => "not_observed",
            Self::ObservationExpired => "observation_expired",
            Self::StorageDirectoryUntrusted => "storage_directory_untrusted",
            Self::ConfigFileUntrusted => "config_file_untrusted",
            Self::TargetValidationFailed => "target_validation_failed",
            Self::StorageDirectoryChanged => "storage_directory_changed",
            Self::StorageBackendUnsupported => "storage_backend_unsupported",
            Self::IdentityMissing => "identity_missing",
            Self::IdentityChanged => "identity_changed",
            Self::SameUidAsSupervisor => "same_uid_as_supervisor",
            Self::HelperNotExecutable => "helper_not_executable",
            Self::HelperSpawnFailed => "helper_spawn_failed",
            Self::ProbeTimeout => "probe_timeout",
            Self::FileAccessible => "file_accessible",
            Self::FileProbeInconclusive => "file_probe_inconclusive",
            Self::KeychainSeedFailed => "keychain_seed_failed",
            Self::KeychainAccessible => "keychain_accessible",
            Self::KeychainProbeInconclusive => "keychain_probe_inconclusive",
            Self::KeychainCleanupFailed => "keychain_cleanup_failed",
        }
    }

    fn guidance(self) -> &'static str {
        match self {
            Self::NotObserved => {
                "credential custody probe has not completed yet; run 'nyxid node machine status' to inspect per-role custody state and retry once online"
            }
            Self::ObservationExpired => {
                "cached credential custody observation expired before the monitor refreshed it; check daemon health and 'nyxid node machine status', then restart the node if the monitor is stalled"
            }
            Self::StorageDirectoryUntrusted => {
                "node config directory or an ancestor failed ownership, permission or symlink custody checks; ensure the node directory is owned by the supervisor with mode 0700 and ancestors disallow group/other writes, then verify with 'nyxid node machine status'"
            }
            Self::ConfigFileUntrusted => {
                "node config file failed regular-file, ownership, link-count or mode 0600 custody checks; ensure the config file is a private 0600 regular file owned by the supervisor, then verify with 'nyxid node machine status'"
            }
            Self::TargetValidationFailed => {
                "node profile or sibling profile storage failed custody target checks (missing config/keyfile, symlink, or untrusted permissions); inspect profile directory permissions and verify with 'nyxid node machine status'"
            }
            Self::StorageDirectoryChanged => {
                "node config directory changed inode during the custody probe; verify the storage mount and rerun 'nyxid node machine status'"
            }
            Self::StorageBackendUnsupported => {
                "node storage_backend must be 'file' or 'keychain' to verify credential custody; check node configuration and 'nyxid node machine status'"
            }
            Self::IdentityMissing => {
                "required separated worker OS user is not configured; rerun separated node setup and verify with 'nyxid node machine status'"
            }
            Self::IdentityChanged => {
                "worker OS user no longer matches its recorded UID/GID; verify the OS account and restart the node"
            }
            Self::SameUidAsSupervisor => {
                "worker identity runs as root or shares the supervisor UID; use a root supervisor with distinct non-root command, secure-browser and developer-browser users, then verify with 'nyxid node machine status'"
            }
            Self::HelperNotExecutable => {
                "worker identity cannot execute the nyxid binary to run custody probes; install the node executable at a shared administrator-owned path (e.g. /usr/local/bin, mode 0755) and verify with 'nyxid node machine status'"
            }
            Self::HelperSpawnFailed => {
                "custody probe helper could not be spawned under the worker identity; verify supervisor privileges, process limits and the node executable, then check 'nyxid node machine status'"
            }
            Self::ProbeTimeout => {
                "custody probe exceeded its five-second bound under the worker identity; check host CPU/IO load or OS key-service responsiveness and inspect 'nyxid node machine status'"
            }
            Self::FileAccessible => {
                "worker identity was able to open protected node config or key storage; restrict node storage permissions to mode 0700/0600 owned by the supervisor and verify with 'nyxid node machine status'"
            }
            Self::FileProbeInconclusive => {
                "worker file open check did not return permission denied (e.g. missing file, symlink, or unexpected OS error); verify private node storage permissions and run 'nyxid node machine status'"
            }
            Self::KeychainSeedFailed => {
                "supervisor could not write and read a synthetic custody sentinel in the OS key service; verify the supervisor key-service session and run 'nyxid node machine status'"
            }
            Self::KeychainAccessible => {
                "worker identity was able to read the supervisor's OS key-service custody sentinel; isolate the supervisor's key-service session from worker users and verify with 'nyxid node machine status'"
            }
            Self::KeychainProbeInconclusive => {
                "worker key-service probe did not establish permission denial (e.g. NoEntry, unreachable service, or unsupported bus address); verify the supervisor's local Unix Secret Service binding and run 'nyxid node machine status'"
            }
            Self::KeychainCleanupFailed => {
                "supervisor could not retire its synthetic key-service custody sentinel; check OS key-service health and run 'nyxid node machine status'"
            }
        }
    }
}

/// Fixed, non-secret custody failure classification. Never contains paths,
/// credentials, key identifiers, usernames or provider error text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Diagnostic {
    pub(crate) check: FailureKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) role: Option<Role>,
}

impl Diagnostic {
    pub(crate) fn public_message(&self) -> String {
        match self.role {
            Some(role) => format!(
                "node_custody_unverified (check={}, role={}): {}",
                self.check.as_str(),
                role.as_str(),
                self.check.guidance()
            ),
            None => format!(
                "node_custody_unverified (check={}): {}",
                self.check.as_str(),
                self.check.guidance()
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("node_custody_unverified")]
pub(crate) struct Unverified {
    pub(crate) diagnostic: Diagnostic,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct StatusSnapshot {
    pub(crate) status: Status,
    pub(crate) diagnostic: Option<Diagnostic>,
    pub(crate) observed_at_ms: i64,
}

#[derive(Clone, Debug)]
struct Cached {
    status: Status,
    diagnostic: Option<Diagnostic>,
    at: Instant,
    observed_at_ms: i64,
    identities: IdentityStamp,
}

#[derive(Clone, Copy)]
struct Timing {
    cadence: Duration,
    bound: Duration,
    fresh_reuse: Duration,
    retry_cadence: Duration,
    in_flight_wait: Duration,
}

impl Timing {
    const DEFAULT: Self = Self {
        cadence: CADENCE,
        bound: BOUND,
        fresh_reuse: FRESH_REUSE,
        retry_cadence: RETRY_CADENCE,
        in_flight_wait: IN_FLIGHT_WAIT,
    };

    fn max_age(self) -> Duration {
        self.cadence + self.bound * 8
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RefreshPolicy {
    External,
    Scheduled,
    OnDemandExpired,
}

#[derive(Clone, Copy, Debug)]
struct ObservationReport {
    status: Status,
    diagnostic: Option<Diagnostic>,
    transient_timeout_only: bool,
}

struct InFlightGuard<'a> {
    custody: &'a Custody,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        self.custody
            .in_flight
            .store(false, std::sync::atomic::Ordering::Release);
        self.custody
            .completed
            .send_modify(|generation| *generation = generation.wrapping_add(1));
    }
}

#[cfg(test)]
type TestProbeHook = Arc<
    dyn Fn(
            &[Option<Identity>; 3],
        )
            -> std::pin::Pin<Box<dyn std::future::Future<Output = ObservationReport> + Send>>
        + Send
        + Sync,
>;

pub(crate) struct Custody {
    directory: PathBuf,
    timing: Timing,
    cached: RwLock<Option<Cached>>,
    last_timeout: RwLock<Option<Diagnostic>>,
    refresh: tokio::sync::Mutex<()>,
    in_flight: std::sync::atomic::AtomicBool,
    completed: tokio::sync::watch::Sender<u64>,
    wake: Arc<tokio::sync::Notify>,
    monitoring: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    test_probe: RwLock<Option<TestProbeHook>>,
}

impl Custody {
    pub(crate) fn new(directory: &Path) -> Self {
        Self::with_timing(directory, Timing::DEFAULT)
    }

    fn with_timing(directory: &Path, timing: Timing) -> Self {
        // Retain the spelling used by later configuration readers. Resolving it
        // here would hide alias parents from observation. The storage walk
        // checks every supplied/expanded parent, so only root or the supervisor
        // UID can redirect an accepted alias (outside this custody boundary).
        Self {
            directory: directory.into(),
            timing,
            cached: RwLock::new(None),
            last_timeout: RwLock::new(None),
            refresh: tokio::sync::Mutex::new(()),
            in_flight: std::sync::atomic::AtomicBool::new(false),
            completed: tokio::sync::watch::channel(0).0,
            wake: Arc::new(tokio::sync::Notify::new()),
            monitoring: std::sync::atomic::AtomicBool::new(false),
            #[cfg(test)]
            test_probe: RwLock::new(None),
        }
    }
    /// Contexts share the supervisor's credential location, never its identity
    /// observations. Their actual provisioned users must be observed separately.
    #[cfg(target_os = "linux")]
    pub(crate) fn for_context(&self) -> Self {
        Self::with_timing(&self.directory, self.timing)
    }
    pub(crate) fn status(&self) -> Status {
        self.cached
            .read()
            .ok()
            .and_then(|cache| {
                cache
                    .as_ref()
                    .filter(|c| c.at.elapsed() <= self.timing.max_age())
                    .map(|c| c.status)
            })
            .unwrap_or_default()
    }
    fn diagnostic_for(&self, entry: Option<&Cached>, expired: bool) -> Option<Diagnostic> {
        let Some(entry) = entry else {
            return Some(Diagnostic {
                check: FailureKind::NotObserved,
                role: None,
            });
        };
        if expired {
            if !entry.status.all_denied()
                && let Some(diagnostic) = entry.diagnostic
            {
                return Some(diagnostic);
            }
            if let Ok(last) = self.last_timeout.read()
                && let Some(diagnostic) = *last
            {
                return Some(diagnostic);
            }
            return Some(Diagnostic {
                check: FailureKind::ObservationExpired,
                role: None,
            });
        }
        if entry.status.all_denied() {
            None
        } else {
            Some(
                entry
                    .diagnostic
                    .unwrap_or_else(|| entry.status.default_diagnostic()),
            )
        }
    }
    pub(crate) fn diagnostic(&self) -> Option<Diagnostic> {
        let Ok(cache) = self.cached.read() else {
            return Some(Diagnostic {
                check: FailureKind::NotObserved,
                role: None,
            });
        };
        let expired = cache
            .as_ref()
            .is_some_and(|entry| entry.at.elapsed() > self.timing.max_age());
        self.diagnostic_for(cache.as_ref(), expired)
    }
    pub(crate) fn unverified(&self) -> Unverified {
        Unverified {
            diagnostic: self.diagnostic().unwrap_or(Diagnostic {
                check: FailureKind::NotObserved,
                role: None,
            }),
        }
    }
    #[cfg(test)]
    pub(crate) fn in_flight(&self) -> bool {
        self.in_flight.load(std::sync::atomic::Ordering::Acquire)
    }
    /// Snapshot live custody state with the wall-clock observation start time
    /// recorded when the probe began. Expired observations always fail closed
    /// to `Unknown` while preserving their recorded `observed_at_ms`.
    pub(crate) fn status_snapshot(&self) -> StatusSnapshot {
        let entry = self.cached.read().ok().and_then(|cache| cache.clone());
        match entry {
            Some(entry) => {
                let expired = entry.at.elapsed() > self.timing.max_age();
                if expired
                    && entry.status.all_denied()
                    && self.monitoring.load(std::sync::atomic::Ordering::Acquire)
                {
                    self.wake.notify_one();
                }
                StatusSnapshot {
                    status: if expired {
                        Status::default()
                    } else {
                        entry.status
                    },
                    diagnostic: self.diagnostic_for(Some(&entry), expired),
                    observed_at_ms: entry.observed_at_ms,
                }
            }
            None => StatusSnapshot {
                status: Status::default(),
                diagnostic: self.diagnostic_for(None, false),
                observed_at_ms: 0,
            },
        }
    }
    #[cfg(test)]
    pub(crate) fn install_test_probe_gate(
        &self,
        verified: bool,
        diagnostic: Option<Diagnostic>,
        started: Arc<tokio::sync::Notify>,
        release: Arc<tokio::sync::Notify>,
    ) {
        let report = if verified {
            ObservationReport {
                status: Status {
                    command: Observation::Denied,
                    browser: Observation::Denied,
                    developer: Observation::Denied,
                },
                diagnostic: None,
                transient_timeout_only: false,
            }
        } else {
            let status = match diagnostic {
                Some(Diagnostic {
                    check: FailureKind::FileAccessible | FailureKind::KeychainAccessible,
                    role: Some(Role::Command),
                }) => Status {
                    command: Observation::Accessible,
                    browser: Observation::Denied,
                    developer: Observation::Denied,
                },
                _ => Status::default(),
            };
            ObservationReport {
                status,
                diagnostic,
                transient_timeout_only: false,
            }
        };
        *self.test_probe.write().unwrap() = Some(Arc::new(move |_| {
            let started = started.clone();
            let release = release.clone();
            Box::pin(async move {
                started.notify_one();
                release.notified().await;
                report
            })
        }));
    }
    #[cfg(test)]
    pub(crate) fn seed_status_for_test(&self, status: Status, diagnostic: Option<Diagnostic>) {
        let identities = self
            .cached
            .read()
            .unwrap()
            .as_ref()
            .map(|c| c.identities.clone())
            .unwrap_or_default();
        *self.cached.write().unwrap() = Some(Cached {
            status,
            diagnostic,
            at: Instant::now(),
            observed_at_ms: chrono::Utc::now().timestamp_millis(),
            identities,
        });
    }
    #[cfg(test)]
    pub(crate) fn seed_expired_verified_for_test(&self) {
        let max_age = self.timing.max_age();
        let age = max_age + Duration::from_secs(1);
        let age_ms = i64::try_from(age.as_millis()).unwrap_or(i64::MAX);
        let identities = self
            .cached
            .read()
            .unwrap()
            .as_ref()
            .map(|c| c.identities.clone())
            .unwrap_or_default();
        *self.cached.write().unwrap() = Some(Cached {
            status: Status {
                command: Observation::Denied,
                browser: Observation::Denied,
                developer: Observation::Denied,
            },
            diagnostic: None,
            at: Instant::now() - age,
            observed_at_ms: chrono::Utc::now().timestamp_millis().saturating_sub(age_ms),
            identities,
        });
    }
    #[cfg(test)]
    pub(crate) fn install_probe_counter_for_test(
        &self,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    ) {
        *self.test_probe.write().unwrap() = Some(Arc::new(move |_| {
            let calls = calls.clone();
            Box::pin(async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                ObservationReport {
                    status: Status::default(),
                    diagnostic: Some(Diagnostic {
                        check: FailureKind::NotObserved,
                        role: None,
                    }),
                    transient_timeout_only: false,
                }
            })
        }));
    }
    /// Synchronous cache-only check used when no async wait is desired.
    /// Ordinary/shared-legacy jobs keep their existing owner-risk behavior.
    pub(crate) fn require(&self, separated: bool) -> Result<()> {
        if separated && !self.status().all_denied() {
            return Err(self.unverified().into());
        }
        Ok(())
    }
    /// Hot path reads only the cache (no I/O). If a custody probe is already
    /// running, or a live monitored cache expired, waits briefly for a single
    /// coalesced probe before refusing.
    pub(crate) async fn require_ready(&self, separated: bool) -> Result<()> {
        if !separated || self.status().all_denied() {
            return Ok(());
        }
        if self.in_flight.load(std::sync::atomic::Ordering::Acquire) {
            let mut rx = self.completed.subscribe();
            let _ = rx.borrow_and_update();
            if self.in_flight.load(std::sync::atomic::Ordering::Acquire) {
                let _ = tokio::time::timeout(self.timing.in_flight_wait, rx.changed()).await;
            }
            if self.status().all_denied() {
                return Ok(());
            }
        }
        if self.needs_on_demand_refresh()
            && self.monitoring.load(std::sync::atomic::Ordering::Acquire)
        {
            let mut rx = self.completed.subscribe();
            let _ = rx.borrow_and_update();
            // Re-check after subscribing so a completion between the earlier
            // check and subscribe() cannot miss a wakeup. Waking the monitor
            // lets one request be cancelled without aborting the monitor's
            // shared probe (direct `observe` callers still run inline).
            if self.needs_on_demand_refresh() {
                self.wake.notify_one();
                let _ = tokio::time::timeout(self.timing.in_flight_wait, rx.changed()).await;
            }
        }
        self.require(separated)
    }
    fn needs_on_demand_refresh(&self) -> bool {
        match self.cached.read() {
            Ok(cache) => match cache.as_ref() {
                None => true,
                Some(entry) => entry.at.elapsed() > self.timing.max_age(),
            },
            Err(_) => false,
        }
    }
    pub(crate) async fn observe(&self, identities: &[Option<Identity>; 3]) {
        let _ = self
            .observe_with_policy(identities, RefreshPolicy::External)
            .await;
    }
    async fn observe_with_policy(
        &self,
        identities: &[Option<Identity>; 3],
        policy: RefreshPolicy,
    ) -> bool {
        let _refresh = self.refresh.lock().await;
        let stamp = identities
            .iter()
            .map(|identity| {
                identity
                    .as_ref()
                    .map(|identity| (identity.uid, identity.gid, identity.policy_groups.clone()))
            })
            .collect::<Vec<_>>();
        let skip = self.cached.read().ok().is_some_and(|c| {
            c.as_ref().is_some_and(|v| {
                v.identities == stamp
                    && match policy {
                        RefreshPolicy::External | RefreshPolicy::Scheduled => {
                            v.status.all_denied() && v.at.elapsed() < self.timing.fresh_reuse
                        }
                        RefreshPolicy::OnDemandExpired => {
                            v.at.elapsed() < self.timing.cadence
                                || (!v.status.all_denied()
                                    && v.at.elapsed() <= self.timing.max_age())
                        }
                    }
            })
        });
        if skip {
            return false;
        }
        self.in_flight
            .store(true, std::sync::atomic::Ordering::Release);
        let _in_flight = InFlightGuard { custody: self };
        // An identity change invalidates prior authority before any OS I/O.
        let started = Instant::now();
        let observed_at_ms = chrono::Utc::now().timestamp_millis();
        if let Ok(mut cached) = self.cached.write()
            && cached
                .as_ref()
                .is_some_and(|prior| prior.identities != stamp)
        {
            *cached = None;
            if let Ok(mut last) = self.last_timeout.write() {
                *last = None;
            }
        }
        let report = self.observe_report(identities).await;
        let preserved_verified = if report.transient_timeout_only {
            if let Ok(cached) = self.cached.read()
                && let Some(prior) = cached.as_ref()
                && prior.identities == stamp
                && prior.status.all_denied()
                && prior.at.elapsed() <= self.timing.max_age()
            {
                if let Ok(mut last) = self.last_timeout.write() {
                    *last = report.diagnostic;
                }
                tracing::warn!(
                    check = ?report.diagnostic.map(|d| d.check),
                    role = ?report.diagnostic.and_then(|d| d.role),
                    "Custody refresh probe timed out; retaining prior verified observation within its expiry window and retrying"
                );
                true
            } else {
                false
            }
        } else {
            false
        };
        if !preserved_verified {
            if report.status.all_denied() {
                if let Ok(mut last) = self.last_timeout.write() {
                    *last = None;
                }
            } else {
                tracing::warn!(
                    check = ?report.diagnostic.map(|d| d.check),
                    role = ?report.diagnostic.and_then(|d| d.role),
                    "{WARNING}"
                );
            }
            if let Ok(mut cached) = self.cached.write() {
                *cached = Some(Cached {
                    status: report.status,
                    diagnostic: report.diagnostic,
                    at: started,
                    observed_at_ms,
                    identities: stamp,
                });
            }
        }
        report.transient_timeout_only
    }
    #[cfg(test)]
    async fn observe_uncached(&self, identities: &[Option<Identity>; 3]) -> Result<Status> {
        let report = self.observe_report(identities).await;
        if matches!(
            report.diagnostic.map(|d| d.check),
            Some(
                FailureKind::StorageDirectoryUntrusted
                    | FailureKind::ConfigFileUntrusted
                    | FailureKind::TargetValidationFailed
                    | FailureKind::StorageDirectoryChanged
            )
        ) {
            anyhow::bail!(
                "{}",
                report
                    .diagnostic
                    .map_or("node_custody_unverified", |d| d.check.as_str())
            );
        }
        Ok(report.status)
    }
    async fn observe_report(&self, identities: &[Option<Identity>; 3]) -> ObservationReport {
        #[cfg(test)]
        if let Some(hook) = self.test_probe.read().ok().and_then(|slot| slot.clone()) {
            return hook(identities).await;
        }
        let Ok(directory) = super::storage::Directory::open(&self.directory) else {
            return ObservationReport {
                status: Status::default(),
                diagnostic: Some(Diagnostic {
                    check: FailureKind::StorageDirectoryUntrusted,
                    role: None,
                }),
                transient_timeout_only: false,
            };
        };
        let Ok(config) = NodeConfig::load_in(&directory, &self.directory.join("config.toml"))
        else {
            return ObservationReport {
                status: Status::default(),
                diagnostic: Some(Diagnostic {
                    check: FailureKind::ConfigFileUntrusted,
                    role: None,
                }),
                transient_timeout_only: false,
            };
        };
        let Ok(paths) = targets(&self.directory) else {
            return ObservationReport {
                status: Status::default(),
                diagnostic: Some(Diagnostic {
                    check: FailureKind::TargetValidationFailed,
                    role: None,
                }),
                transient_timeout_only: false,
            };
        };
        if config.storage_backend != "file" && config.storage_backend != "keychain" {
            return ObservationReport {
                status: Status::default(),
                diagnostic: Some(Diagnostic {
                    check: FailureKind::StorageBackendUnsupported,
                    role: None,
                }),
                transient_timeout_only: false,
            };
        }
        let roles = [Role::Command, Role::Browser, Role::Developer];
        let mut outcomes = [Observation::Unknown; 3];
        let mut accessible_diag: Option<Diagnostic> = None;
        let mut deterministic_diag: Option<Diagnostic> = None;
        let mut timeout_diag: Option<Diagnostic> = None;
        for (index, identity) in identities.iter().enumerate() {
            let role = roles[index];
            let Some(identity) = identity else {
                deterministic_diag.get_or_insert(Diagnostic {
                    check: FailureKind::IdentityMissing,
                    role: Some(role),
                });
                continue;
            };
            if !Identity::resolve(Some(&identity.name))
                .is_ok_and(|current| current.uid == identity.uid && current.gid == identity.gid)
            {
                deterministic_diag.get_or_insert(Diagnostic {
                    check: FailureKind::IdentityChanged,
                    role: Some(role),
                });
                continue;
            }
            if identity.uid == 0 || identity.uid == unsafe { libc::geteuid() } {
                // Same-UID data cannot be protected by a per-user keychain.
                outcomes[index] = Observation::Unknown;
                deterministic_diag.get_or_insert(Diagnostic {
                    check: FailureKind::SameUidAsSupervisor,
                    role: Some(role),
                });
                continue;
            }
            let mut request = Request {
                paths: paths.clone(),
                keychain: None,
            };
            if config.storage_backend == "keychain" {
                // Synthetic, non-secret entry; never retrieve an actual node
                // credential for a probe or send secret bytes to the child.
                let key = KeyProbe {
                    owner: config.node.id.clone(),
                    key: format!("object/v1/custody/{}", uuid::Uuid::new_v4()),
                    action: Action::Seed,
                };
                let seeded = helper_with_timeout_retry(
                    None,
                    &Request {
                        paths: vec![],
                        keychain: Some(key.clone()),
                    },
                    self.timing.bound,
                )
                .await;
                if seeded != HelperOutcome::Denied {
                    // Even failed/uncertain seeding attempts must try retirement.
                    let mut retirement = key;
                    retirement.action = Action::Delete;
                    let _ = helper_with_timeout_retry(
                        None,
                        &Request {
                            paths: vec![],
                            keychain: Some(retirement),
                        },
                        self.timing.bound,
                    )
                    .await;
                    if seeded == HelperOutcome::TimedOut {
                        timeout_diag.get_or_insert(Diagnostic {
                            check: FailureKind::ProbeTimeout,
                            role: Some(role),
                        });
                    } else {
                        deterministic_diag.get_or_insert(Diagnostic {
                            check: FailureKind::KeychainSeedFailed,
                            role: Some(role),
                        });
                    }
                    continue;
                }
                let mut read = key.clone();
                read.action = Action::Read;
                request.keychain = Some(read);
                let read_outcome =
                    helper_with_timeout_retry(Some(identity), &request, self.timing.bound).await;
                outcomes[index] = read_outcome.observation();
                match read_outcome {
                    HelperOutcome::Denied => {}
                    HelperOutcome::Accessible => {
                        accessible_diag.get_or_insert(Diagnostic {
                            check: FailureKind::KeychainAccessible,
                            role: Some(role),
                        });
                    }
                    HelperOutcome::TimedOut => {
                        timeout_diag.get_or_insert(Diagnostic {
                            check: FailureKind::ProbeTimeout,
                            role: Some(role),
                        });
                    }
                    HelperOutcome::ExecDenied => {
                        deterministic_diag.get_or_insert(Diagnostic {
                            check: FailureKind::HelperNotExecutable,
                            role: Some(role),
                        });
                    }
                    HelperOutcome::SpawnFailed => {
                        deterministic_diag.get_or_insert(Diagnostic {
                            check: FailureKind::HelperSpawnFailed,
                            role: Some(role),
                        });
                    }
                    HelperOutcome::Inconclusive => {
                        deterministic_diag.get_or_insert(Diagnostic {
                            check: FailureKind::KeychainProbeInconclusive,
                            role: Some(role),
                        });
                    }
                }
                let mut retirement = key;
                retirement.action = Action::Delete;
                let deleted = helper_with_timeout_retry(
                    None,
                    &Request {
                        paths: vec![],
                        keychain: Some(retirement),
                    },
                    self.timing.bound,
                )
                .await;
                if deleted != HelperOutcome::Denied && outcomes[index] != Observation::Accessible {
                    outcomes[index] = Observation::Unknown;
                    if deleted == HelperOutcome::TimedOut {
                        timeout_diag.get_or_insert(Diagnostic {
                            check: FailureKind::ProbeTimeout,
                            role: Some(role),
                        });
                    } else {
                        deterministic_diag.get_or_insert(Diagnostic {
                            check: FailureKind::KeychainCleanupFailed,
                            role: Some(role),
                        });
                    }
                }
            } else {
                let file_outcome =
                    helper_with_timeout_retry(Some(identity), &request, self.timing.bound).await;
                outcomes[index] = file_outcome.observation();
                match file_outcome {
                    HelperOutcome::Denied => {}
                    HelperOutcome::Accessible => {
                        accessible_diag.get_or_insert(Diagnostic {
                            check: FailureKind::FileAccessible,
                            role: Some(role),
                        });
                    }
                    HelperOutcome::TimedOut => {
                        timeout_diag.get_or_insert(Diagnostic {
                            check: FailureKind::ProbeTimeout,
                            role: Some(role),
                        });
                    }
                    HelperOutcome::ExecDenied => {
                        deterministic_diag.get_or_insert(Diagnostic {
                            check: FailureKind::HelperNotExecutable,
                            role: Some(role),
                        });
                    }
                    HelperOutcome::SpawnFailed => {
                        deterministic_diag.get_or_insert(Diagnostic {
                            check: FailureKind::HelperSpawnFailed,
                            role: Some(role),
                        });
                    }
                    HelperOutcome::Inconclusive => {
                        deterministic_diag.get_or_insert(Diagnostic {
                            check: FailureKind::FileProbeInconclusive,
                            role: Some(role),
                        });
                    }
                }
            }
        }
        let status = Status {
            command: outcomes[0],
            browser: outcomes[1],
            developer: outcomes[2],
        };
        if directory.check_path(&self.directory).is_err() {
            return ObservationReport {
                status: if accessible_diag.is_some() {
                    status
                } else {
                    Status::default()
                },
                diagnostic: accessible_diag.or(Some(Diagnostic {
                    check: FailureKind::StorageDirectoryChanged,
                    role: None,
                })),
                transient_timeout_only: false,
            };
        }
        let diagnostic = if status.all_denied() {
            None
        } else {
            accessible_diag
                .or(deterministic_diag)
                .or(timeout_diag)
                .or_else(|| Some(status.default_diagnostic()))
        };
        let transient_timeout_only = !status.all_denied()
            && accessible_diag.is_none()
            && deterministic_diag.is_none()
            && timeout_diag.is_some();
        ObservationReport {
            status,
            diagnostic,
            transient_timeout_only,
        }
    }
    fn next_monitor_delay(&self) -> Duration {
        let Ok(cache) = self.cached.read() else {
            return self.timing.retry_cadence;
        };
        let Some(entry) = cache.as_ref() else {
            return Duration::ZERO;
        };
        self.timing.cadence.saturating_sub(entry.at.elapsed())
    }
    /// A weak reference keeps shutdown finite. No inherited key-service session
    /// or parent environment is supplied to agent/browser jobs by this monitor.
    pub(crate) fn monitor(self: &Arc<Self>, identities: [Option<Identity>; 3]) {
        if self
            .monitoring
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return;
        }
        let weak = Arc::downgrade(self);
        let wake = self.wake.clone();
        tokio::spawn(async move {
            let mut next_override: Option<Duration> = None;
            loop {
                let delay = match next_override.take() {
                    Some(delay) => delay,
                    None => {
                        let Some(custody) = weak.upgrade() else { break };
                        custody.next_monitor_delay()
                    }
                };
                let woken = if !delay.is_zero() {
                    tokio::select! {
                        _ = tokio::time::sleep(delay) => false,
                        _ = wake.notified() => true,
                    }
                } else {
                    false
                };
                let Some(custody) = weak.upgrade() else { break };
                let policy = if woken {
                    RefreshPolicy::OnDemandExpired
                } else {
                    RefreshPolicy::Scheduled
                };
                let transient_timeout = custody.observe_with_policy(&identities, policy).await;
                if transient_timeout
                    || custody
                        .cached
                        .read()
                        .ok()
                        .and_then(|c| c.as_ref().map(|v| v.at.elapsed() >= custody.timing.cadence))
                        .unwrap_or(false)
                {
                    next_override = Some(custody.timing.retry_cadence);
                }
            }
        });
    }
}

impl Status {
    pub(crate) fn all_denied(self) -> bool {
        [self.command, self.browser, self.developer]
            .iter()
            .all(|v| *v == Observation::Denied)
    }

    fn default_diagnostic(self) -> Diagnostic {
        for (role, observation) in [
            (Role::Command, self.command),
            (Role::Browser, self.browser),
            (Role::Developer, self.developer),
        ] {
            if observation == Observation::Accessible {
                return Diagnostic {
                    check: FailureKind::FileAccessible,
                    role: Some(role),
                };
            }
        }
        for (role, observation) in [
            (Role::Command, self.command),
            (Role::Browser, self.browser),
            (Role::Developer, self.developer),
        ] {
            if observation != Observation::Denied {
                return Diagnostic {
                    check: FailureKind::FileProbeInconclusive,
                    role: Some(role),
                };
            }
        }
        Diagnostic {
            check: FailureKind::NotObserved,
            role: None,
        }
    }
}

/// Enumerate the selected profile and supported sibling layouts. Validate
/// actual config/key files before probing: a missing path is never a denial.
fn targets(selected: &Path) -> Result<Vec<PathBuf>> {
    let mut directories = vec![selected.to_owned()];
    if let Some(home) = dirs::home_dir() {
        let default = home.join(".nyxid-node");
        if default.exists() {
            directories.push(default.clone());
            add_profiles(&default.join("profiles"), false, &mut directories)?;
        }
    }
    if selected
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|name| name == "profiles")
    {
        add_profiles(
            selected.parent().context("node_custody_targets_unknown")?,
            false,
            &mut directories,
        )?;
    }
    if selected.file_name().is_some_and(|name| name == "node") {
        let root = selected
            .parent()
            .and_then(Path::parent)
            .context("node_custody_targets_unknown")?;
        add_profiles(root, true, &mut directories)?;
    }
    directories.sort();
    directories.dedup();
    ensure!(directories.len() <= 128, "node_custody_targets_unknown");
    let mut paths = vec![];
    for directory in directories {
        let mut found = vec![];
        for name in ["config.toml", ".keyfile"] {
            let path = directory.join(name);
            match std::fs::symlink_metadata(&path) {
                Ok(metadata) => {
                    ensure!(metadata.is_file(), "node_custody_targets_unknown");
                    found.push(path);
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if !found.is_empty() {
            super::storage::Directory::open(&directory)?;
            paths.extend(found);
        }
    }
    ensure!(!paths.is_empty(), "node_custody_targets_unknown");
    Ok(paths)
}

fn add_profiles(root: &Path, nested_node: bool, directories: &mut Vec<PathBuf>) -> Result<()> {
    match std::fs::read_dir(root) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => anyhow::bail!("node_custody_targets_unknown"),
        Ok(entries) => {
            for (index, entry) in entries.enumerate() {
                ensure!(index < 128, "node_custody_targets_unknown");
                let entry = entry?;
                let kind = entry.file_type()?;
                ensure!(!kind.is_symlink(), "node_custody_targets_unknown");
                if kind.is_dir() {
                    directories.push(if nested_node {
                        entry.path().join("node")
                    } else {
                        entry.path()
                    });
                }
            }
            ensure!(directories.len() <= 128, "node_custody_targets_unknown");
            Ok(())
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    paths: Vec<PathBuf>,
    keychain: Option<KeyProbe>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyProbe {
    owner: String,
    key: String,
    action: Action,
}
#[derive(Clone, Copy, Serialize, Deserialize)]
enum Action {
    Seed,
    Read,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelperOutcome {
    Denied,
    Accessible,
    TimedOut,
    ExecDenied,
    SpawnFailed,
    Inconclusive,
}

impl HelperOutcome {
    fn observation(self) -> Observation {
        match self {
            Self::Denied => Observation::Denied,
            Self::Accessible => Observation::Accessible,
            Self::TimedOut | Self::ExecDenied | Self::SpawnFailed | Self::Inconclusive => {
                Observation::Unknown
            }
        }
    }
}

async fn helper_with_timeout_retry(
    identity: Option<&Identity>,
    request: &Request,
    bound: Duration,
) -> HelperOutcome {
    let first = helper_detailed(identity, request, bound).await;
    if first == HelperOutcome::TimedOut {
        helper_detailed(identity, request, bound).await
    } else {
        first
    }
}

async fn helper(identity: Option<&Identity>, request: &Request) -> Observation {
    helper_detailed(identity, request, BOUND)
        .await
        .observation()
}

async fn helper_detailed(
    identity: Option<&Identity>,
    request: &Request,
    bound: Duration,
) -> HelperOutcome {
    let Ok(exe) = std::env::current_exe() else {
        return HelperOutcome::SpawnFailed;
    };
    let mut command = Command::new(exe);
    #[cfg(not(test))]
    command.args(["node", "custody-probe"]);
    #[cfg(test)]
    command.args([
        "--exact",
        &format!(
            "{}::tests::probe_child",
            module_path!().split_once("::").expect("crate module").1
        ),
        "--nocapture",
    ]);
    if let Some(identity) = identity {
        let identity = identity.clone();
        #[cfg(target_os = "linux")]
        let mut identity = identity;
        // Probe the OS identity's permissions, independently of a sandbox
        // which may hide a real resource and return a misleading ENOENT.
        #[cfg(target_os = "linux")]
        {
            identity.sandbox = None;
        }
        if identity.prepare(&mut command).is_err() {
            return HelperOutcome::SpawnFailed;
        }
        // Deliberately challenge the supervisor's real bus, rather than an
        // empty worker-local keychain. Never inherited by real worker jobs.
        if let Some(bus) = std::env::var_os("DBUS_SESSION_BUS_ADDRESS") {
            command.env("DBUS_SESSION_BUS_ADDRESS", bus);
        } else if cfg!(target_os = "linux") && request.keychain.is_some() {
            let runtime = std::env::var_os("XDG_RUNTIME_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }))
                });
            command.env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", runtime.join("bus").display()),
            );
        }
    }
    #[cfg(test)]
    command.env("NYXID_CUSTODY_TEST_CHILD", "1");
    command
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let Ok(bytes) = serde_json::to_vec(request) else {
        return HelperOutcome::Inconclusive;
    };
    if bytes.len() as u64 > REQUEST_LIMIT {
        return HelperOutcome::Inconclusive;
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            return HelperOutcome::ExecDenied;
        }
        Err(_) => return HelperOutcome::SpawnFailed,
    };
    let result = tokio::time::timeout(bound, async {
        let mut stdin = child.stdin.take().context("node_custody_stdin_unknown")?;
        stdin.write_all(&bytes).await?;
        drop(stdin);
        Ok::<_, anyhow::Error>(Observation::from_exit(child.wait().await?.code()))
    })
    .await;
    match result {
        Ok(Ok(Observation::Denied)) => HelperOutcome::Denied,
        Ok(Ok(Observation::Accessible)) => HelperOutcome::Accessible,
        Ok(Ok(Observation::Unknown)) | Ok(Err(_)) => HelperOutcome::Inconclusive,
        Err(_) => {
            let _ = child.start_kill();
            let _ = tokio::time::timeout(KILL_WAIT, child.wait()).await;
            HelperOutcome::TimedOut
        }
    }
}

/// Internal shell-free helper. It never reads file contents, prints a path,
/// secret, key identifier, provider message or untrusted input.
pub(crate) fn worker() -> ! {
    use std::io::Read;
    let mut bytes = vec![];
    let result = std::io::stdin()
        .take(REQUEST_LIMIT + 1)
        .read_to_end(&mut bytes);
    let observation = if result.is_err() || bytes.len() as u64 > REQUEST_LIMIT {
        Observation::Unknown
    } else {
        serde_json::from_slice::<Request>(&bytes)
            .map(observe_request)
            .unwrap_or(Observation::Unknown)
    };
    std::process::exit(observation.exit_code());
}

fn observe_request(request: Request) -> Observation {
    let no_paths = request.paths.is_empty();
    let mut outcome = if no_paths {
        Observation::Unknown
    } else {
        Observation::Denied
    };
    for path in request.paths {
        use std::os::unix::fs::OpenOptionsExt;
        let observed = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(_) => Observation::Accessible,
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                Observation::Denied
            }
            Err(_) => Observation::Unknown,
        };
        outcome = outcome.combine(observed);
    }
    if let Some(key) = request.keychain {
        let observed = observe_key(&key);
        outcome = if no_paths {
            observed
        } else {
            outcome.combine(observed)
        };
    }
    outcome
}

fn observe_key(key: &KeyProbe) -> Observation {
    // Helper protocol never permits reading a genuine credential reference.
    let Some(id) = key.key.strip_prefix("object/v1/custody/") else {
        return Observation::Unknown;
    };
    if uuid::Uuid::parse_str(id).is_err() || key.owner.len() > 256 {
        return Observation::Unknown;
    }
    // Probe only local Unix Secret Service transports, never TCP/fallbacks.
    if cfg!(target_os = "linux")
        && std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|address| {
            let Some(address) = address.to_str() else {
                return true;
            };
            !address.starts_with("unix:") || address.contains(';')
        })
    {
        return Observation::Unknown;
    }
    let Ok(entry) = keyring::Entry::new("nyxid-node", &format!("{}/{}", key.owner, key.key)) else {
        return Observation::Unknown;
    };
    match key.action {
        Action::Seed => match entry
            .set_password("nyxid-public-custody-sentinel")
            .and_then(|()| entry.get_password())
        {
            Ok(value) if value == "nyxid-public-custody-sentinel" => Observation::Denied, // setup success, not an isolation claim
            _ => Observation::Unknown,
        },
        Action::Delete => match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Observation::Denied,
            _ => Observation::Unknown,
        },
        Action::Read => match entry.get_password() {
            Ok(value) => {
                drop(zeroize::Zeroizing::new(value));
                Observation::Accessible
            }
            Err(keyring::Error::BadEncoding(bytes)) => {
                drop(zeroize::Zeroizing::new(bytes));
                Observation::Accessible
            }
            Err(error) => key_error(&error),
        },
    }
}

fn key_error(error: &(dyn std::error::Error + 'static)) -> Observation {
    // Never parse Display/Debug strings: they may contain provider data. zbus
    // wraps its OS error in Arc; preserve the typed permission classification.
    if error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
        || error
            .downcast_ref::<Arc<std::io::Error>>()
            .is_some_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
    {
        return Observation::Denied;
    }
    error
        .source()
        .map(key_error)
        .unwrap_or(Observation::Unknown)
}

pub(crate) async fn files_denied(identity: &Identity, directories: &[PathBuf]) -> bool {
    if identity.uid == 0 || identity.uid == unsafe { libc::geteuid() } || directories.is_empty() {
        return false;
    }
    let mut paths = vec![];
    for directory in directories {
        match targets(directory) {
            Ok(found) => paths.extend(found),
            Err(_) => return false,
        }
    }
    helper(
        Some(identity),
        &Request {
            paths,
            keychain: None,
        },
    )
    .await
        == Observation::Denied
}

/// Explicit pre-registration capability probe: disposable public sentinels,
/// never a production encryption key or an absent credential lookup repair.
pub(crate) async fn preflight_files(identities: &[Option<Identity>; 3]) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(temporary) = tempfile::tempdir() else {
        return false;
    };
    let profiles = temporary.path().join("profiles");
    for name in ["selected", "sibling"] {
        let path = profiles.join(name);
        if std::fs::create_dir_all(&path).is_err() {
            return false;
        }
        for file in ["config.toml", ".keyfile"] {
            let path = path.join(file);
            if std::fs::write(&path, b"public custody probe; not an encryption key").is_err()
                || std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).is_err()
            {
                return false;
            }
        }
    }
    for identity in identities {
        let Some(identity) = identity else {
            return false;
        };
        if !files_denied(identity, &[profiles.join("selected")]).await {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test-local private profile setup; never a substitute for registration.
    #[cfg(target_os = "linux")]
    fn mk_private_dir(path: &std::path::Path) {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .unwrap();
    }

    #[tokio::test]
    async fn own_uid_is_never_reported_as_command_isolated() {
        let directory = tempfile::tempdir().unwrap();
        let identity = Identity::resolve(None).unwrap();
        assert!(!files_denied(&identity, &[directory.path().to_owned()]).await);
        assert!(!files_denied(&identity, &[]).await);
    }

    #[test]
    fn probe_child() {
        if std::env::var_os("NYXID_CUSTODY_TEST_CHILD").is_some() {
            worker()
        }
    }

    #[test]
    fn production_helper_dispatch_precedes_network_and_configuration_hooks() {
        // Both binary and node-proxy library tests bind the real CLI entrypoint.
        // Native acceptance also checks an empty HOME and a telemetry trap.
        let main = include_str!("../main.rs");
        let body = main.split_once("async fn run_main()").unwrap().1;
        let dispatch = body.find("node::custody::worker();").unwrap();
        for hook in [
            "telemetry::TelemetryClient::init(",
            "skill_self_heal::maybe_self_heal(",
            "update_check::start_update_notice(",
        ] {
            assert!(body.find(hook).unwrap() > dispatch, "{hook}");
        }
    }

    #[test]
    fn only_expected_permission_errors_establish_denial() {
        for kind in [
            std::io::ErrorKind::NotFound,
            std::io::ErrorKind::ConnectionRefused,
            std::io::ErrorKind::TimedOut,
            std::io::ErrorKind::InvalidData,
        ] {
            assert_eq!(
                key_error(&keyring::Error::PlatformFailure(Box::new(
                    std::io::Error::from(kind)
                ))),
                Observation::Unknown
            );
        }
        assert_eq!(key_error(&keyring::Error::NoEntry), Observation::Unknown);
        assert_eq!(
            key_error(&keyring::Error::PlatformFailure(Box::new(Arc::new(
                std::io::Error::from(std::io::ErrorKind::PermissionDenied)
            )))),
            Observation::Denied
        );
    }

    #[test]
    fn same_uid_and_unknown_cache_never_block_shared_legacy() {
        let custody = Custody::new(Path::new("/unused"));
        custody.require(false).unwrap();
        assert_eq!(
            custody.require(true).unwrap_err().to_string(),
            "node_custody_unverified"
        );
        assert!(!custody.status().all_denied());
        *custody.cached.write().unwrap() = Some(Cached {
            status: Status {
                command: Observation::Accessible,
                browser: Observation::Denied,
                developer: Observation::Denied,
            },
            diagnostic: None,
            at: Instant::now(),
            observed_at_ms: chrono::Utc::now().timestamp_millis(),
            identities: vec![],
        });
        custody.require(false).unwrap();
        assert!(custody.require(true).is_err());
    }

    #[tokio::test]
    async fn custom_directory_alias_with_writable_parent_cannot_verify_custody() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let mk_private_dir = |path: &Path| {
            std::fs::create_dir(path).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        let fixture = tempfile::tempdir().unwrap();
        let selected = fixture.path().join("selected");
        mk_private_dir(&selected);
        NodeConfig::new("wss://example.test".into(), "node".into(), "file".into())
            .save(&selected.join("config.toml"))
            .unwrap();
        let mutable = fixture.path().join("mutable");
        mk_private_dir(&mutable);
        symlink(fixture.path(), mutable.join("alias")).unwrap();
        let custody = Custody::new(&mutable.join("alias/selected"));
        let identities = [None, None, None];
        custody.observe_uncached(&identities).await.unwrap();
        std::fs::set_permissions(&mutable, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(custody.observe_uncached(&identities).await.is_err());
        custody.observe(&identities).await;
        assert_eq!(custody.status(), Status::default());
        assert!(custody.require(true).is_err());
    }

    #[tokio::test]
    async fn actual_open_success_and_missing_file_are_distinct() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sentinel");
        std::fs::write(&path, "public sentinel").unwrap();
        for (paths, expected) in [
            (vec![path.clone()], Observation::Accessible),
            (vec![path.with_extension("missing")], Observation::Unknown),
            (vec![], Observation::Unknown),
        ] {
            assert_eq!(
                helper(
                    None,
                    &Request {
                        paths,
                        keychain: None
                    }
                )
                .await,
                expected
            );
        }
        let symlink = directory.path().join("link");
        std::os::unix::fs::symlink(path, &symlink).unwrap();
        assert_eq!(
            helper(
                None,
                &Request {
                    paths: vec![symlink],
                    keychain: None
                }
            )
            .await,
            Observation::Unknown
        );
    }

    #[test]
    fn cached_execution_does_not_probe_and_expires_closed() {
        let custody = Custody::new(Path::new("/no-such-node-custody"));
        let denied = Status {
            command: Observation::Denied,
            browser: Observation::Denied,
            developer: Observation::Denied,
        };
        *custody.cached.write().unwrap() = Some(Cached {
            status: denied,
            diagnostic: None,
            at: Instant::now(),
            observed_at_ms: chrono::Utc::now().timestamp_millis(),
            identities: vec![],
        });
        for _ in 0..1000 {
            custody.require(true).unwrap();
        }
        assert_eq!(custody.status(), denied);
        custody.cached.write().unwrap().as_mut().unwrap().at = Instant::now() - CADENCE - BOUND * 9;
        assert!(custody.require(true).is_err());
        custody.require(false).unwrap();
    }

    #[test]
    fn helper_refuses_real_credential_identifiers() {
        for key in [
            "auth_token",
            "vault",
            "cred/example",
            "object/v1/other",
            "object/v1/custody/not-uuid",
        ] {
            assert_eq!(
                observe_key(&KeyProbe {
                    owner: "test".into(),
                    key: key.into(),
                    action: Action::Read
                }),
                Observation::Unknown
            );
        }
    }

    #[test]
    fn sibling_keys_remain_probe_targets_without_config_and_links_are_unknown() {
        let root = tempfile::tempdir().unwrap();
        let selected = root.path().join("profiles/selected");
        let sibling = root.path().join("profiles/sibling");
        std::fs::create_dir_all(&selected).unwrap();
        std::fs::create_dir(&sibling).unwrap();
        std::fs::write(selected.join("config.toml"), b"public fixture").unwrap();
        let key = sibling.join(".keyfile");
        std::fs::write(&key, b"public key sentinel").unwrap();
        assert!(targets(&selected).unwrap().contains(&key));
        std::fs::remove_file(&key).unwrap();
        std::os::unix::fs::symlink(sibling.join("absent"), key).unwrap();
        assert!(
            targets(&selected).is_err(),
            "broken links cannot hide a target"
        );
    }

    /// Explicit disposable native acceptance, inert during ordinary discovery.
    /// Run as root with a private D-Bus/Secret Service and existing worker UIDs.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn native_linux_custody() {
        use std::os::unix::fs::PermissionsExt;
        let Some(root) = std::env::var_os("NYXID_TEST_CUSTODY_DIRECTORY") else {
            return;
        };
        assert_eq!(unsafe { libc::geteuid() }, 0);
        let root = PathBuf::from(root);
        assert!(
            std::fs::read_dir(&root).unwrap().next().is_none(),
            "fresh empty fixture required"
        );
        let names = std::env::var("NYXID_TEST_CUSTODY_IDENTITIES").unwrap();
        let identities = names
            .split(',')
            .map(|name| Some(Identity::resolve(Some(name)).unwrap()))
            .collect::<Vec<_>>();
        let identities: [Option<Identity>; 3] = identities.try_into().ok().unwrap();
        assert!(
            identities
                .iter()
                .all(|identity| identity.as_ref().unwrap().uid != 0)
        );
        assert_eq!(
            identities
                .iter()
                .map(|identity| identity.as_ref().unwrap().uid)
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            3,
            "three distinct worker identities required"
        );
        assert!(preflight_files(&identities).await);
        let selected = root.join("profiles/selected");
        let sibling = root.join("profiles/sibling");
        for directory in [&selected, &sibling] {
            mk_private_dir(directory);
            let config = NodeConfig::new(
                "wss://example.test".into(),
                uuid::Uuid::new_v4().to_string(),
                "file".into(),
            );
            config.save(&directory.join("config.toml")).unwrap();
            std::fs::write(directory.join(".keyfile"), [7; 32]).unwrap();
            std::fs::set_permissions(
                directory.join(".keyfile"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        let custody = Custody::new(&selected);
        assert!(
            custody
                .observe_uncached(&identities)
                .await
                .unwrap()
                .all_denied()
        );
        // A custom alias must not inherit the private destination's successful
        // claim when a different identity can replace its alias parent entry.
        let mutable = root.join("mutable");
        mk_private_dir(&mutable);
        std::os::unix::fs::symlink(root.join("profiles"), mutable.join("alias")).unwrap();
        std::fs::set_permissions(&mutable, std::fs::Permissions::from_mode(0o777)).unwrap();
        let alias_custody = Custody::new(&mutable.join("alias/selected"));
        alias_custody.observe(&identities).await;
        assert_eq!(alias_custody.status(), Status::default());
        assert!(alias_custody.require(true).is_err());
        let files = targets(&selected).unwrap();
        assert!(
            files.contains(&selected.join(".keyfile")) && files.contains(&sibling.join(".keyfile"))
        );
        assert_eq!(
            helper(
                None,
                &Request {
                    paths: files.clone(),
                    keychain: None
                }
            )
            .await,
            Observation::Accessible
        );
        // Positive control: real successful opens under each dropped UID.
        let public = root.join("public");
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(&public, b"non-secret permission control").unwrap();
        std::fs::set_permissions(&public, std::fs::Permissions::from_mode(0o644)).unwrap();
        for identity in identities.iter().flatten() {
            assert_eq!(
                helper(
                    Some(identity),
                    &Request {
                        paths: vec![public.clone()],
                        keychain: None
                    }
                )
                .await,
                Observation::Accessible
            );
        }
        let mut key = KeyProbe {
            owner: uuid::Uuid::new_v4().to_string(),
            key: format!("object/v1/custody/{}", uuid::Uuid::new_v4()),
            action: Action::Seed,
        };
        assert_eq!(
            helper(
                None,
                &Request {
                    paths: vec![],
                    keychain: Some(key.clone())
                }
            )
            .await,
            Observation::Denied
        );
        key.action = Action::Read;
        assert_eq!(
            helper(
                None,
                &Request {
                    paths: vec![],
                    keychain: Some(key.clone())
                }
            )
            .await,
            Observation::Accessible
        );
        for identity in identities.iter().flatten() {
            assert_eq!(
                helper(
                    Some(identity),
                    &Request {
                        paths: vec![],
                        keychain: Some(key.clone())
                    }
                )
                .await,
                Observation::Denied,
                "real key-service permission denial required"
            );
        }
        key.action = Action::Delete;
        assert_eq!(
            helper(
                None,
                &Request {
                    paths: vec![],
                    keychain: Some(key)
                }
            )
            .await,
            Observation::Denied
        );
        let mut config = NodeConfig::load(&selected.join("config.toml")).unwrap();
        config.storage_backend = "keychain".into();
        config.save(&selected.join("config.toml")).unwrap();
        assert!(
            custody
                .observe_uncached(&identities)
                .await
                .unwrap()
                .all_denied()
        );
        // A replaced OS account cannot inherit an earlier identity observation.
        let mut changed = identities;
        changed[0].as_mut().unwrap().uid = 0;
        assert!(
            !custody
                .observe_uncached(&changed)
                .await
                .unwrap()
                .all_denied()
        );
    }

    fn verified_report() -> ObservationReport {
        ObservationReport {
            status: Status {
                command: Observation::Denied,
                browser: Observation::Denied,
                developer: Observation::Denied,
            },
            diagnostic: None,
            transient_timeout_only: false,
        }
    }

    fn timeout_report(role: Role) -> ObservationReport {
        ObservationReport {
            status: Status {
                command: if role == Role::Command {
                    Observation::Unknown
                } else {
                    Observation::Denied
                },
                browser: if role == Role::Browser {
                    Observation::Unknown
                } else {
                    Observation::Denied
                },
                developer: if role == Role::Developer {
                    Observation::Unknown
                } else {
                    Observation::Denied
                },
            },
            diagnostic: Some(Diagnostic {
                check: FailureKind::ProbeTimeout,
                role: Some(role),
            }),
            transient_timeout_only: true,
        }
    }

    fn accessible_report(role: Role) -> ObservationReport {
        ObservationReport {
            status: Status {
                command: if role == Role::Command {
                    Observation::Accessible
                } else {
                    Observation::Denied
                },
                browser: if role == Role::Browser {
                    Observation::Accessible
                } else {
                    Observation::Denied
                },
                developer: if role == Role::Developer {
                    Observation::Accessible
                } else {
                    Observation::Denied
                },
            },
            diagnostic: Some(Diagnostic {
                check: FailureKind::FileAccessible,
                role: Some(role),
            }),
            transient_timeout_only: false,
        }
    }

    fn fast_timing() -> Timing {
        Timing {
            cadence: Duration::from_millis(100),
            bound: Duration::from_millis(8),
            fresh_reuse: Duration::from_millis(50),
            retry_cadence: Duration::from_millis(15),
            in_flight_wait: Duration::from_millis(500),
        }
    }

    #[tokio::test]
    async fn monitor_refreshes_on_cadence_without_skipping_or_expiring() {
        let custody = Arc::new(Custody::with_timing(Path::new("/unused"), fast_timing()));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_hook = calls.clone();
        *custody.test_probe.write().unwrap() = Some(Arc::new(move |_| {
            let calls_hook = calls_hook.clone();
            Box::pin(async move {
                calls_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(2)).await;
                verified_report()
            })
        }));
        let identities = [None, None, None];
        // Exact production sequence: initial observe(), then monitor() starts slightly after.
        custody.observe(&identities).await;
        assert!(custody.require(true).is_ok());
        tokio::time::sleep(Duration::from_millis(10)).await;
        custody.monitor(identities.clone());
        let start = Instant::now();
        let mut failures = 0usize;
        while start.elapsed() < Duration::from_millis(650) {
            if custody.require(true).is_err() {
                failures += 1;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(
            failures,
            0,
            "custody must never expire during healthy monitoring (probe calls={})",
            calls.load(std::sync::atomic::Ordering::SeqCst)
        );
        assert!(
            calls.load(std::sync::atomic::Ordering::SeqCst) >= 6,
            "monitor must refresh every cadence without skipping ticks"
        );
    }

    #[tokio::test]
    async fn concurrent_requests_wait_for_in_flight_probe_after_restart_and_identity_change() {
        let custody = Arc::new(Custody::with_timing(Path::new("/unused"), fast_timing()));
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let started_hook = started.clone();
        let release_hook = release.clone();
        *custody.test_probe.write().unwrap() = Some(Arc::new(move |_| {
            let started_hook = started_hook.clone();
            let release_hook = release_hook.clone();
            Box::pin(async move {
                started_hook.notify_one();
                release_hook.notified().await;
                verified_report()
            })
        }));
        let identities = [None, None, None];
        // Simulate restart window: initial observe() is in flight while cached is None.
        let probe_custody = custody.clone();
        let probe_ids = identities.clone();
        let initial = tokio::spawn(async move {
            probe_custody.observe(&probe_ids).await;
        });
        started.notified().await;
        assert!(custody.in_flight());
        // Synchronous require() without waiting still sees None (unobserved),
        // while async require_ready() waits for the in-flight probe.
        assert_eq!(
            custody
                .require(true)
                .unwrap_err()
                .downcast_ref::<Unverified>()
                .unwrap()
                .diagnostic
                .check,
            FailureKind::NotObserved
        );
        let mut waiters = Vec::new();
        for _ in 0..8 {
            let c = custody.clone();
            waiters.push(tokio::spawn(async move { c.require_ready(true).await }));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        release.notify_one();
        initial.await.unwrap();
        for waiter in waiters {
            waiter.await.unwrap().unwrap();
        }
        assert!(custody.status().all_denied());

        // Identity change invalidates the old cache while the replacement probe
        // runs; concurrent callers must wait for that probe instead of failing.
        let mut alt = Identity::resolve(None).unwrap();
        alt.uid = alt.uid.wrapping_add(1);
        let changed_ids = [Some(alt), None, None];
        let change_custody = custody.clone();
        let change_probe = tokio::spawn(async move {
            change_custody.observe(&changed_ids).await;
        });
        started.notified().await;
        assert!(custody.in_flight());
        assert!(
            custody.require(true).is_err(),
            "identity change must clear prior cached authority before probing"
        );
        let mut change_waiters = Vec::new();
        for _ in 0..4 {
            let c = custody.clone();
            change_waiters.push(tokio::spawn(async move { c.require_ready(true).await }));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        release.notify_one();
        change_probe.await.unwrap();
        for waiter in change_waiters {
            waiter.await.unwrap().unwrap();
        }
        assert!(custody.status().all_denied());
    }

    #[tokio::test]
    async fn expired_cache_on_monitored_custody_coalesces_single_refresh() {
        let timing = Timing {
            cadence: Duration::from_secs(60),
            bound: Duration::from_secs(5),
            fresh_reuse: Duration::from_secs(30),
            retry_cadence: Duration::from_millis(20),
            in_flight_wait: Duration::from_secs(2),
        };
        let custody = Arc::new(Custody::with_timing(Path::new("/unused"), timing));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_hook = calls.clone();
        *custody.test_probe.write().unwrap() = Some(Arc::new(move |_| {
            let calls_hook = calls_hook.clone();
            Box::pin(async move {
                calls_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(25)).await;
                verified_report()
            })
        }));
        let identities = [None, None, None];
        // Start real monitor while cache is fresh so it enters its 60s sleep,
        // then age the cached timestamp past max_age (simulating a VM pause).
        custody.observe(&identities).await;
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        custody.monitor(identities);
        tokio::time::sleep(Duration::from_millis(10)).await;
        custody.cached.write().unwrap().as_mut().unwrap().at =
            Instant::now() - timing.max_age() - Duration::from_secs(1);
        assert!(custody.require(true).is_err());

        // Cancelling one waiter mid-refresh must not abort the monitor's probe
        // or break other concurrent waiters.
        let cancelled = {
            let c = custody.clone();
            tokio::spawn(async move { c.require_ready(true).await })
        };
        let mut waiters = Vec::new();
        for _ in 0..10 {
            let c = custody.clone();
            waiters.push(tokio::spawn(async move { c.require_ready(true).await }));
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        cancelled.abort();
        for waiter in waiters {
            waiter.await.unwrap().unwrap();
        }
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "concurrent requests on an expired cache must wake monitor once and coalesce"
        );
    }

    #[tokio::test]
    async fn transient_timeout_retains_verified_cache_until_retry_recovers_and_expires_if_persistent()
     {
        let timing = Timing {
            cadence: Duration::from_millis(240),
            bound: Duration::from_millis(10), // max_age = 320ms
            fresh_reuse: Duration::from_millis(60),
            retry_cadence: Duration::from_millis(15),
            in_flight_wait: Duration::from_millis(200),
        };
        let custody = Arc::new(Custody::with_timing(Path::new("/unused"), timing));
        let attempt = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let recover_after_expiry = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let attempt_hook = attempt.clone();
        let recover_hook = recover_after_expiry.clone();
        *custody.test_probe.write().unwrap() = Some(Arc::new(move |_| {
            let n = attempt_hook.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let recover = recover_hook.load(std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                if recover {
                    return verified_report();
                }
                match n {
                    0 => verified_report(),               // initial verify
                    1 => timeout_report(Role::Command),   // single transient timeout
                    2 => verified_report(),               // prompt retry recovers
                    _ => timeout_report(Role::Developer), // persistent timeouts -> must expire closed
                }
            })
        }));
        let identities = [None, None, None];
        custody.observe(&identities).await;
        assert!(custody.require(true).is_ok());
        custody.monitor(identities.clone());
        // Wait past first cadence + transient timeout + prompt recovery retry.
        let recovery_deadline = Instant::now() + Duration::from_millis(310);
        while Instant::now() < recovery_deadline {
            assert!(
                custody.require(true).is_ok(),
                "single transient timeout must not poison a still-fresh verified cache"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            attempt.load(std::sync::atomic::Ordering::SeqCst) >= 3,
            "monitor must retry promptly after a transient timeout"
        );
        // Once persistent timeouts outlast max_age, custody MUST fail closed with ProbeTimeout.
        let expiry_deadline = Instant::now() + Duration::from_millis(800);
        let mut expired_diag = None;
        while Instant::now() < expiry_deadline {
            if let Err(error) = custody.require(true) {
                expired_diag = Some(error.downcast::<Unverified>().unwrap().diagnostic);
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            expired_diag,
            Some(Diagnostic {
                check: FailureKind::ProbeTimeout,
                role: Some(Role::Developer),
            }),
            "persistent timeouts must expire closed and report probe_timeout"
        );
        // Even after expiry, monitor keeps retrying at retry_cadence (not backing
        // off to a full cadence), so custody recovers quickly once timeouts clear.
        recover_after_expiry.store(true, std::sync::atomic::Ordering::SeqCst);
        let heal_start = Instant::now();
        let heal_deadline = heal_start + Duration::from_millis(120);
        while Instant::now() < heal_deadline {
            if custody.require(true).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            custody.require(true).is_ok(),
            "monitor must keep retrying at retry_cadence after timeout expiry instead of backing off to cadence (elapsed={:?})",
            heal_start.elapsed()
        );
    }

    #[tokio::test]
    async fn status_snapshot_preserves_recorded_wall_clock_time_and_reports_expired_downgrade() {
        let timing = fast_timing();
        let custody = Arc::new(Custody::with_timing(Path::new("/unused"), timing));
        let identities = [None, None, None];
        // Simulate a 10-minute host suspend where CLOCK_MONOTONIC stayed fresh
        // while wall-clock time moved far ahead of the recorded observation.
        let ten_minutes_ago = chrono::Utc::now().timestamp_millis() - 600_000;
        *custody.cached.write().unwrap() = Some(Cached {
            status: Status {
                command: Observation::Denied,
                browser: Observation::Denied,
                developer: Observation::Denied,
            },
            diagnostic: None,
            at: Instant::now(),
            observed_at_ms: ten_minutes_ago,
            identities: vec![None, None, None],
        });
        let snap = custody.status_snapshot();
        assert_eq!(
            snap.observed_at_ms, ten_minutes_ago,
            "status_snapshot must report recorded wall-clock time without forward-dating"
        );

        // Once monotonic age exceeds max_age, status_snapshot must immediately
        // fail closed to Unknown even if a refresh probe is in flight.
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        custody.install_test_probe_gate(true, None, started.clone(), release.clone());
        custody.cached.write().unwrap().as_mut().unwrap().at =
            Instant::now() - timing.max_age() - Duration::from_secs(1);
        let probe_custody = custody.clone();
        let probe = tokio::spawn(async move {
            probe_custody.observe(&identities).await;
        });
        started.notified().await;
        assert!(custody.in_flight());
        let expired_snap = custody.status_snapshot();
        assert_eq!(expired_snap.status, Status::default());
        assert_eq!(
            expired_snap.diagnostic,
            Some(Diagnostic {
                check: FailureKind::ObservationExpired,
                role: None,
            })
        );
        assert_eq!(expired_snap.observed_at_ms, ten_minutes_ago);
        release.notify_one();
        probe.await.unwrap();
        assert!(custody.status_snapshot().status.all_denied());
    }

    #[tokio::test]
    async fn real_failure_invalidates_verified_cache_immediately_with_safe_diagnostic() {
        let custody = Arc::new(Custody::with_timing(Path::new("/unused"), fast_timing()));
        let fail_now = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let fail_hook = fail_now.clone();
        *custody.test_probe.write().unwrap() = Some(Arc::new(move |_| {
            let broken = fail_hook.load(std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move {
                if broken {
                    accessible_report(Role::Browser)
                } else {
                    verified_report()
                }
            })
        }));
        let identities = [None, None, None];
        custody.observe(&identities).await;
        assert!(custody.require(true).is_ok());
        // Wait past fresh_reuse so next observe() runs, and inject a real Accessible failure.
        tokio::time::sleep(Duration::from_millis(60)).await;
        fail_now.store(true, std::sync::atomic::Ordering::SeqCst);
        custody.observe(&identities).await;
        let error = custody
            .require_ready(true)
            .await
            .unwrap_err()
            .downcast::<Unverified>()
            .unwrap();
        assert_eq!(
            error.diagnostic,
            Diagnostic {
                check: FailureKind::FileAccessible,
                role: Some(Role::Browser),
            }
        );
        let message = error.diagnostic.public_message();
        assert!(message.contains("node_custody_unverified"));
        assert!(message.contains("check=file_accessible"));
        assert!(message.contains("role=browser"));
        assert!(message.contains("nyxid node machine status"));
        assert!(!message.contains("/unused"));
    }

    #[test]
    fn every_diagnostic_identifies_check_and_verification_without_leaking_paths() {
        let checks = [
            FailureKind::NotObserved,
            FailureKind::ObservationExpired,
            FailureKind::StorageDirectoryUntrusted,
            FailureKind::ConfigFileUntrusted,
            FailureKind::TargetValidationFailed,
            FailureKind::StorageDirectoryChanged,
            FailureKind::StorageBackendUnsupported,
            FailureKind::IdentityMissing,
            FailureKind::IdentityChanged,
            FailureKind::SameUidAsSupervisor,
            FailureKind::HelperNotExecutable,
            FailureKind::HelperSpawnFailed,
            FailureKind::ProbeTimeout,
            FailureKind::FileAccessible,
            FailureKind::FileProbeInconclusive,
            FailureKind::KeychainSeedFailed,
            FailureKind::KeychainAccessible,
            FailureKind::KeychainProbeInconclusive,
            FailureKind::KeychainCleanupFailed,
        ];
        for check in checks {
            for role in [
                None,
                Some(Role::Command),
                Some(Role::Browser),
                Some(Role::Developer),
            ] {
                let diag = Diagnostic { check, role };
                let msg = diag.public_message();
                assert!(msg.starts_with("node_custody_unverified (check="), "{msg}");
                assert!(msg.contains(check.as_str()), "{msg}");
                if let Some(role) = role {
                    assert!(msg.contains(&format!("role={}", role.as_str())), "{msg}");
                }
                assert!(!msg.contains(".keyfile"), "{msg}");
                assert!(!msg.contains("config.toml"), "{msg}");
                assert!(!msg.contains("/var/lib"), "{msg}");
            }
        }
    }
}

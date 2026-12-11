mod authority;
pub mod browser;
mod browser_input;
mod browser_layout;
#[cfg(target_os = "linux")]
mod browser_probe;
mod cancellation;
#[cfg(target_os = "linux")]
mod context_dispatch;
#[cfg(target_os = "linux")]
mod context_policy;
#[cfg(target_os = "linux")]
pub mod context_runtime;
pub mod cua;
mod desktop;
#[cfg(all(test, target_os = "macos"))]
mod desktop_bench;
mod dev_browser;
#[cfg(target_os = "linux")]
mod dev_display;
mod external_authority;
mod external_dispatch;
mod files;
mod gateway;
mod jobs;
#[cfg(target_os = "macos")]
mod memory_capture;
mod native_desktop;
mod owner_job;
pub(crate) mod process;
mod separation;
pub mod transfer;
pub mod update;

use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use nyxid_machine::{
    MachineProfile, Operation, Request, config::Config, signing::ReplayGuard, text::Redactor,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Mutex,
};

const OPERATION_RECEIPT_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);
const OPERATION_RECEIPT_RUNNING_TTL: std::time::Duration = std::time::Duration::from_secs(5 * 60);
const OPERATION_RECEIPT_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
// A desktop stream can legitimately issue thousands of signed input requests
// in one turn. Complete receipts are FIFO-evicted; only in-flight operations
// can refuse admission.
const OPERATION_RECEIPT_LIMIT: usize = 4096;
const OPERATION_RECEIPT_RUNNING_LIMIT: usize = 4096;
const OPERATION_RECEIPT_RESULT_LIMIT: usize = 256 * 1024;
const OPERATION_RECEIPT_RESULT_BUDGET: usize = 32 * 1024 * 1024;

enum ReceiptState {
    Running(Arc<tokio::sync::Notify>),
    Complete { result: Value, bytes: usize },
}

struct OperationReceipt {
    fingerprint: [u8; 32],
    state: ReceiptState,
    expires_at: std::time::Instant,
}

#[derive(Default)]
struct OperationReceipts {
    entries: Mutex<ReceiptLedger>,
    replay_deliveries: Mutex<std::collections::HashMap<String, usize>>,
}

#[derive(Default)]
struct ReceiptLedger {
    entries: std::collections::HashMap<String, OperationReceipt>,
    completed: VecDeque<String>,
    result_bytes: usize,
}

enum ReceiptDecision {
    Execute,
    Wait(Arc<tokio::sync::Notify>),
    Complete(Value),
    Conflict,
    Capacity,
}

enum ReceiptWaitOutcome {
    Complete(Value),
    Conflict,
    Pending,
}

fn unknown_receipt_result() -> Value {
    json!({"error":{"code":12407,"message":"machine operation outcome unknown; observe before retrying"}})
}

fn bounded_receipt_result(result: Value) -> (Value, usize) {
    let bytes = serde_json::to_vec(&result).map_or(usize::MAX, |bytes| bytes.len());
    if bytes <= OPERATION_RECEIPT_RESULT_LIMIT {
        return (result, bytes);
    }
    let result = json!({"error":{"code":12407,"message":"machine operation completed; response exceeded the replay limit; observe before retrying"}});
    let bytes = serde_json::to_vec(&result).map_or(usize::MAX, |bytes| bytes.len());
    (result, bytes)
}

impl OperationReceipts {
    async fn begin(&self, request_id: &str, fingerprint: [u8; 32]) -> ReceiptDecision {
        let mut ledger = self.entries.lock().await;
        let now = std::time::Instant::now();
        ledger.sweep(now);
        match ledger.entries.get(request_id) {
            Some(receipt) if receipt.fingerprint != fingerprint => ReceiptDecision::Conflict,
            Some(OperationReceipt {
                state: ReceiptState::Complete { result, .. },
                ..
            }) => ReceiptDecision::Complete(result.clone()),
            Some(OperationReceipt {
                state: ReceiptState::Running(notify),
                ..
            }) => ReceiptDecision::Wait(notify.clone()),
            None if ledger.running_count() >= OPERATION_RECEIPT_RUNNING_LIMIT => {
                ReceiptDecision::Capacity
            }
            None => {
                ledger.evict_completed_until_admitted();
                if ledger.entries.len() >= OPERATION_RECEIPT_LIMIT {
                    ReceiptDecision::Capacity
                } else {
                    ledger.entries.insert(
                        request_id.to_owned(),
                        OperationReceipt {
                            fingerprint,
                            state: ReceiptState::Running(Arc::new(tokio::sync::Notify::new())),
                            expires_at: now + OPERATION_RECEIPT_RUNNING_TTL,
                        },
                    );
                    ReceiptDecision::Execute
                }
            }
        }
    }

    async fn complete(&self, request_id: &str, result: Value) {
        let notify = {
            let mut ledger = self.entries.lock().await;
            ledger.sweep(std::time::Instant::now());
            let Some(receipt) = ledger.entries.get_mut(request_id) else {
                return;
            };
            let ReceiptState::Running(notify) = &receipt.state else {
                return;
            };
            let notify = notify.clone();
            let (result, bytes) = bounded_receipt_result(result);
            receipt.state = ReceiptState::Complete { result, bytes };
            receipt.expires_at = std::time::Instant::now() + OPERATION_RECEIPT_TTL;
            ledger.result_bytes = ledger.result_bytes.saturating_add(bytes);
            ledger.completed.push_back(request_id.to_owned());
            ledger.evict_completed_for_budget(Some(request_id));
            notify
        };
        notify.notify_waiters();
    }

    async fn wait(
        &self,
        request_id: &str,
        fingerprint: [u8; 32],
        notify: Arc<tokio::sync::Notify>,
    ) -> ReceiptWaitOutcome {
        let deadline = tokio::time::Instant::now() + OPERATION_RECEIPT_WAIT_TIMEOUT;
        loop {
            // Register before checking state. If completion races the check,
            // Notify retains a permit and the waiter cannot miss the wakeup.
            let notified = notify.notified();
            let state = {
                let mut ledger = self.entries.lock().await;
                ledger.sweep(std::time::Instant::now());
                match ledger.entries.get(request_id) {
                    Some(receipt) if receipt.fingerprint != fingerprint => {
                        ReceiptWaitOutcome::Conflict
                    }
                    Some(OperationReceipt {
                        state: ReceiptState::Complete { result, .. },
                        ..
                    }) => ReceiptWaitOutcome::Complete(result.clone()),
                    Some(OperationReceipt {
                        state: ReceiptState::Running(_),
                        ..
                    }) => ReceiptWaitOutcome::Pending,
                    None => ReceiptWaitOutcome::Complete(unknown_receipt_result()),
                }
            };
            match state {
                ReceiptWaitOutcome::Pending => {}
                outcome => return outcome,
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return ReceiptWaitOutcome::Complete(unknown_receipt_result());
            }
        }
    }

    #[cfg(test)]
    async fn result_bytes(&self) -> usize {
        self.entries.lock().await.result_bytes
    }

    async fn mark_replay(&self, request_id: &str) {
        let mut deliveries = self.replay_deliveries.lock().await;
        let count = deliveries.entry(request_id.to_owned()).or_default();
        *count = count.saturating_add(1);
    }

    async fn take_replay(&self, request_id: &str) -> bool {
        let mut deliveries = self.replay_deliveries.lock().await;
        let Some(count) = deliveries.get_mut(request_id) else {
            return false;
        };
        *count = count.saturating_sub(1);
        if *count == 0 {
            deliveries.remove(request_id);
        }
        true
    }
}

impl ReceiptLedger {
    fn running_count(&self) -> usize {
        self.entries
            .values()
            .filter(|receipt| matches!(receipt.state, ReceiptState::Running(_)))
            .count()
    }

    fn sweep(&mut self, now: std::time::Instant) {
        let mut expired_running = Vec::new();
        let mut expired_complete = Vec::new();
        for (request_id, receipt) in &self.entries {
            if receipt.expires_at > now {
                continue;
            }
            if matches!(receipt.state, ReceiptState::Running(_)) {
                expired_running.push(request_id.clone());
            } else {
                expired_complete.push(request_id.clone());
            }
        }
        for request_id in expired_running {
            let notify = match self.entries.get_mut(&request_id) {
                Some(receipt) => {
                    let ReceiptState::Running(notify) = &receipt.state else {
                        continue;
                    };
                    let notify = notify.clone();
                    let (result, bytes) = bounded_receipt_result(unknown_receipt_result());
                    receipt.state = ReceiptState::Complete { result, bytes };
                    receipt.expires_at = now + OPERATION_RECEIPT_TTL;
                    self.result_bytes = self.result_bytes.saturating_add(bytes);
                    self.completed.push_back(request_id.clone());
                    Some(notify)
                }
                None => None,
            };
            if let Some(notify) = notify {
                notify.notify_waiters();
            }
        }
        for request_id in expired_complete {
            self.remove_complete(&request_id);
        }
        self.evict_completed_for_budget(None);
    }

    fn evict_completed_until_admitted(&mut self) {
        while self.entries.len() >= OPERATION_RECEIPT_LIMIT {
            let Some(request_id) = self.completed.pop_front() else {
                break;
            };
            self.remove_complete(&request_id);
        }
    }

    fn evict_completed_for_budget(&mut self, protected: Option<&str>) {
        let mut inspected = 0;
        while self.result_bytes > OPERATION_RECEIPT_RESULT_BUDGET {
            let Some(request_id) = self.completed.pop_front() else {
                break;
            };
            if protected == Some(request_id.as_str()) {
                self.completed.push_back(request_id);
                inspected += 1;
                if inspected >= self.completed.len() {
                    break;
                }
                continue;
            }
            inspected = 0;
            self.remove_complete(&request_id);
        }
    }

    fn remove_complete(&mut self, request_id: &str) {
        let Some(receipt) = self.entries.remove(request_id) else {
            return;
        };
        if let ReceiptState::Complete { bytes, .. } = receipt.state {
            self.result_bytes = self.result_bytes.saturating_sub(bytes);
        } else {
            self.entries.insert(request_id.to_owned(), receipt);
        }
    }
}

struct ReceiptExecutionGuard {
    receipts: Arc<OperationReceipts>,
    request_id: String,
    finished: bool,
}

impl ReceiptExecutionGuard {
    fn new(receipts: Arc<OperationReceipts>, request_id: String) -> Self {
        Self {
            receipts,
            request_id,
            finished: false,
        }
    }

    async fn finish(mut self, result: Value) {
        self.receipts.complete(&self.request_id, result).await;
        self.finished = true;
    }
}

impl Drop for ReceiptExecutionGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let receipts = self.receipts.clone();
        let request_id = self.request_id.clone();
        let result = unknown_receipt_result();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                receipts.complete(&request_id, result).await;
            });
        }
    }
}

#[cfg(test)]
mod operation_receipt_tests {
    use super::*;

    async fn wait_until_complete(receipts: &OperationReceipts, request_id: &str) -> Value {
        for _ in 0..100 {
            if let ReceiptDecision::Complete(result) = receipts.begin(request_id, [7; 32]).await {
                return result;
            }
            tokio::task::yield_now().await;
        }
        panic!("receipt did not complete");
    }

    #[tokio::test]
    async fn same_request_id_replays_the_completed_result_without_reexecution() {
        let receipts = OperationReceipts::default();
        let fingerprint = [7; 32];
        assert!(matches!(
            receipts.begin("write-once", fingerprint).await,
            ReceiptDecision::Execute
        ));

        let waiter = receipts.begin("write-once", fingerprint).await;
        let ReceiptDecision::Wait(notify) = waiter else {
            panic!("duplicate must wait for the original operation");
        };
        let notified = tokio::spawn(async move {
            notify.notified().await;
        });
        tokio::task::yield_now().await;
        receipts
            .complete("write-once", json!({"sha256":"result","bytes":4}))
            .await;
        notified.await.unwrap();

        assert!(matches!(
            receipts.begin("write-once", fingerprint).await,
            ReceiptDecision::Complete(result) if result["bytes"] == 4
        ));
        assert!(matches!(
            receipts.begin("write-once", [8; 32]).await,
            ReceiptDecision::Conflict
        ));
        receipts.mark_replay("write-once").await;
        assert!(receipts.take_replay("write-once").await);
        assert!(!receipts.take_replay("write-once").await);
    }

    #[tokio::test]
    async fn completion_before_wait_registration_is_not_lost() {
        let receipts = OperationReceipts::default();
        assert!(matches!(
            receipts.begin("race", [7; 32]).await,
            ReceiptDecision::Execute
        ));
        let ReceiptDecision::Wait(notify) = receipts.begin("race", [7; 32]).await else {
            panic!("duplicate must wait");
        };
        receipts.complete("race", json!({"ok":true})).await;
        assert!(matches!(
            receipts.wait("race", [7; 32], notify).await,
            ReceiptWaitOutcome::Complete(result) if result["ok"] == true
        ));
    }

    #[tokio::test]
    async fn dropped_execution_records_a_deterministic_outcome() {
        let receipts = Arc::new(OperationReceipts::default());
        assert!(matches!(
            receipts.begin("aborted", [7; 32]).await,
            ReceiptDecision::Execute
        ));
        drop(ReceiptExecutionGuard::new(
            receipts.clone(),
            "aborted".into(),
        ));
        let result = wait_until_complete(&receipts, "aborted").await;
        assert_eq!(result["error"]["code"], 12407);
        assert_eq!(
            result["error"]["message"],
            "machine operation outcome unknown; observe before retrying"
        );
    }

    #[tokio::test]
    async fn sequential_desktop_burst_evicts_completed_receipts() {
        let receipts = OperationReceipts::default();
        for index in 0..10_000 {
            let request_id = format!("input-{index}");
            assert!(matches!(
                receipts.begin(&request_id, [7; 32]).await,
                ReceiptDecision::Execute
            ));
            receipts
                .complete(&request_id, json!({"accepted":true}))
                .await;
        }
        assert!(receipts.result_bytes().await <= OPERATION_RECEIPT_RESULT_BUDGET);
    }

    #[tokio::test]
    async fn completed_results_are_evicted_at_the_aggregate_byte_budget() {
        let receipts = OperationReceipts::default();
        let payload = "x".repeat(OPERATION_RECEIPT_RESULT_LIMIT - 128);
        for index in 0..200 {
            let request_id = format!("large-{index}");
            assert!(matches!(
                receipts.begin(&request_id, [7; 32]).await,
                ReceiptDecision::Execute
            ));
            receipts
                .complete(&request_id, json!({"payload":payload.as_str()}))
                .await;
        }
        assert!(receipts.result_bytes().await <= OPERATION_RECEIPT_RESULT_BUDGET);
    }
}

fn receipt_fingerprint(request: &Request) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(serde_json::to_vec(&request.operation).unwrap_or_default());
    digest.update(serde_json::to_vec(&request.authority).unwrap_or_default());
    digest.update(serde_json::to_vec(&request.external_authority).unwrap_or_default());
    digest.update(serde_json::to_vec(&request.parameters).unwrap_or_default());
    digest.finalize().into()
}

fn receipt_operation(operation: Operation) -> bool {
    matches!(
        operation,
        Operation::Exec
            | Operation::JobCancel
            | Operation::WriteFile
            | Operation::EditFile
            | Operation::SaveAttachment
            | Operation::ServiceCall
            | Operation::Browser
            | Operation::FillLogin
            | Operation::Computer
            | Operation::DesktopOpen
            | Operation::DesktopClose
            | Operation::DesktopControl
            | Operation::DesktopInput
            | Operation::Upgrade
            | Operation::ContainerMigrate
    )
}

#[derive(Debug, thiserror::Error)]
enum MachineError {
    #[error("node_custody_unverified")]
    Custody(crate::node::custody::Diagnostic),
    #[error("owner_in_control")]
    OwnerInControl,
    #[error("machine_turn_stopped")]
    TurnStopped,
    #[error("machine_authority_stale")]
    AuthorityStale,
    #[error("path_outside_roots")]
    PathOutsideRoots,
    #[error("job_not_found")]
    JobNotFound,
    #[error("computer unavailable")]
    Computer,
    #[error(transparent)]
    Driver(#[from] cua::DriverError),
    #[error("managed browser unavailable")]
    Browser,
    #[error("browser_policy_extension_mismatch")]
    BrowserPolicyMismatch { setup_command: String },
    #[error(transparent)]
    DevBrowser(#[from] dev_browser::Failure),
    #[error(transparent)]
    SecureBrowser(#[from] browser::Failure),
    #[error("secure_browser_screenshot_refused")]
    SecureBrowserScreenshotRefused,
    #[error("saved logins require the secure browser")]
    SecureBrowserRequired,
    #[error(transparent)]
    DesktopInput(#[from] desktop::DesktopInputFailure),
    #[error("machine operation refused")]
    File(FileFailure),
    #[error("machine operation refused")]
    Operation,
}

impl From<anyhow::Error> for MachineError {
    fn from(error: anyhow::Error) -> Self {
        if let Some(unverified) = error.downcast_ref::<crate::node::custody::Unverified>() {
            return Self::Custody(unverified.diagnostic);
        }
        if let Some(driver) = error.downcast_ref::<cua::DriverError>() {
            return Self::Driver(driver.clone());
        }
        if let Some(mismatch) = error.downcast_ref::<browser::PolicyMismatchError>() {
            return Self::BrowserPolicyMismatch {
                setup_command: mismatch.setup_command.clone(),
            };
        }
        if let Some(browser) = error.downcast_ref::<browser::Failure>() {
            return Self::SecureBrowser(*browser);
        }
        if let Some(browser) = error.downcast_ref::<dev_browser::Failure>() {
            return Self::DevBrowser(*browser);
        }
        if let Some(desktop) = error.downcast_ref::<desktop::DesktopInputFailure>() {
            return Self::DesktopInput(*desktop);
        }
        error.downcast::<Self>().unwrap_or(Self::Operation)
    }
}

impl MachineError {
    fn public(&self) -> (u32, std::borrow::Cow<'static, str>) {
        use std::borrow::Cow;
        match self {
            Self::Custody(diagnostic) => (12419, Cow::Owned(diagnostic.public_message())),
            Self::AuthorityStale => (
                12421,
                Cow::Borrowed("machine_authority_stale: acquire fresh authority"),
            ),
            Self::TurnStopped => (
                12418,
                Cow::Borrowed(
                    "machine_turn_stopped: the owner stopped this turn; wait for a new turn",
                ),
            ),
            Self::OwnerInControl => (
                12408,
                Cow::Borrowed("owner_in_control: wait for the owner to hand back control"),
            ),
            Self::PathOutsideRoots => (
                12402,
                Cow::Borrowed("path_outside_roots: choose a configured workspace"),
            ),
            Self::JobNotFound => (
                12403,
                Cow::Borrowed("job_not_found: jobs expire after one hour or a daemon restart"),
            ),
            Self::Computer | Self::Driver(cua::DriverError::Refused) => (
                12406,
                Cow::Borrowed(
                    "computer unavailable or action refused; check cua permissions and mode",
                ),
            ),
            Self::Driver(cua::DriverError::Restarting { .. }) => (
                12414,
                Cow::Borrowed(
                    "driver_restarting: retry after retry_after_ms; observe before repeating a changing action",
                ),
            ),
            Self::Driver(cua::DriverError::PermissionMissing) => (
                12415,
                Cow::Borrowed(
                    "computer_permission_missing: enable Accessibility and Screen Recording for the node",
                ),
            ),
            Self::Driver(cua::DriverError::ToolUnsupported) => (
                12416,
                Cow::Borrowed(
                    "computer_tool_not_supported: choose an advertised tool or the browser tools",
                ),
            ),
            Self::Driver(cua::DriverError::DisplayUnavailable) => (
                12417,
                Cow::Borrowed("display_unavailable: start the machine desktop session"),
            ),
            Self::Browser => (
                12413,
                Cow::Borrowed(
                    "managed browser unavailable; complete browser policy setup and restart the node",
                ),
            ),
            Self::BrowserPolicyMismatch { setup_command } => (
                12413,
                Cow::Owned(format!(
                    "{}: installed managed browser policy or native-messaging manifest names a different extension ID than this node requires; rerun setup to update managed browser policies: {setup_command}",
                    browser::POLICY_MISMATCH_REASON
                )),
            ),
            Self::DevBrowser(error) => (12413, Cow::Borrowed(error.message())),
            Self::SecureBrowser(error) => (12413, Cow::Borrowed(error.message())),
            Self::SecureBrowserScreenshotRefused => (
                12424,
                Cow::Borrowed(nyxid_machine::SECURE_BROWSER_SCREENSHOT_GUIDANCE),
            ),
            Self::SecureBrowserRequired => (
                12413,
                Cow::Borrowed("saved logins require the secure browser; use browser=secure"),
            ),
            Self::DesktopInput(failure) => (12407, Cow::Borrowed(failure.public_message())),
            Self::File(failure) if failure.reason == "disk_full" => (
                12407,
                Cow::Borrowed(
                    "disk_full: remove unneeded workspace or temporary files, then retry; reads, cancellation and pause remain available",
                ),
            ),
            Self::File(_) => (
                12407,
                Cow::Borrowed(
                    "machine operation refused; check capability, path, input, limits and expected SHA-256",
                ),
            ),
            Self::Operation => (
                12407,
                Cow::Borrowed(
                    "machine operation refused; check capability, path, input, limits and expected SHA-256",
                ),
            ),
        }
    }

    fn custody_error_json(diagnostic: crate::node::custody::Diagnostic) -> Value {
        let (code, message) = Self::Custody(diagnostic).public();
        let mut error = json!({
            "code": code,
            "reason": "node_custody_unverified",
            "check": diagnostic.check,
            "message": message,
        });
        if let Some(role) = diagnostic.role {
            error["role"] = json!(role);
        }
        json!({"error": error})
    }
}

fn custody_refusal(diagnostic: crate::node::custody::Diagnostic) -> Value {
    tracing::warn!(
        check = diagnostic.check.as_str(),
        role = diagnostic.role.map(crate::node::custody::Role::as_str),
        reason = "node_custody_unverified",
        "separated context refused because custody is unverified"
    );
    MachineError::custody_error_json(diagnostic)
}

fn cache_status(
    directory: &std::path::Path,
    profile: &nyxid_machine::MachineProfile,
    custody: crate::node::custody::Status,
    diagnostic: Option<crate::node::custody::Diagnostic>,
    observed_at_ms: i64,
) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.as_file()
        .set_permissions(std::fs::Permissions::from_mode(0o600))?;
    let mut value = serde_json::to_value(profile)?;
    value["credential_custody"] = serde_json::to_value(custody)?;
    if let Some(diagnostic) = diagnostic {
        value["credential_custody_diagnostic"] = serde_json::to_value(diagnostic)?;
    }
    value["observed_at_ms"] = serde_json::json!(observed_at_ms);
    file.write_all(&serde_json::to_vec(&value)?)?;
    file.persist(directory.join("machine-status.json"))?;
    Ok(())
}

#[derive(Clone, PartialEq, Eq)]
struct PersistedCustodyKey {
    generation: u64,
    status: crate::node::custody::Status,
    diagnostic: Option<crate::node::custody::Diagnostic>,
    observed_at_ms: i64,
    browser_policy_mismatch: Option<nyxid_machine::BrowserPolicyMismatch>,
    saved_login_ready: bool,
}

impl PersistedCustodyKey {
    fn new(
        generation: u64,
        snapshot: crate::node::custody::StatusSnapshot,
        profile: Option<&MachineProfile>,
    ) -> Self {
        Self {
            generation,
            status: snapshot.status,
            diagnostic: snapshot.diagnostic,
            observed_at_ms: snapshot.observed_at_ms,
            browser_policy_mismatch: profile
                .and_then(|profile| profile.browser_policy_mismatch.clone()),
            saved_login_ready: profile.is_some_and(|profile| profile.saved_login_ready),
        }
    }
}

#[derive(Default)]
struct StatusSnapshotState {
    generation: u64,
    latest_profile: Option<MachineProfile>,
    last_persisted: Option<PersistedCustodyKey>,
    dirty: bool,
    writer_active: bool,
}

struct StatusWriterGuard {
    state: Arc<std::sync::Mutex<StatusSnapshotState>>,
}

impl Drop for StatusWriterGuard {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.writer_active = false;
    }
}

fn apply_custody_to_profile(
    profile: &mut MachineProfile,
    browser_identities_isolated: bool,
    custody: crate::node::custody::Status,
) -> bool {
    let commands_isolated = Some(custody.command == crate::node::custody::Observation::Denied);
    let browser_isolated = browser_identities_isolated
        && custody.browser == crate::node::custody::Observation::Denied
        && custody.developer == crate::node::custody::Observation::Denied;
    let mut changed = profile.commands_isolated != commands_isolated
        || profile.browser_isolated != browser_isolated;
    profile.commands_isolated = commands_isolated;
    profile.browser_isolated = browser_isolated;
    if let Some(evidence) = profile.separation_evidence.as_mut() {
        let verified = Some(custody.all_denied());
        if evidence.credential_custody != verified {
            evidence.credential_custody = verified;
            changed = true;
        }
        let support = Some(evidence.support());
        if profile.separated != support {
            profile.separated = support;
            changed = true;
        }
    }
    changed
}

fn write_latest_status_once(
    directory: &std::path::Path,
    custody: &crate::node::custody::Custody,
    browser_identities_isolated: bool,
    status_state: &std::sync::Mutex<StatusSnapshotState>,
    status_disk_lock: &std::sync::Mutex<()>,
) -> Result<bool> {
    let _disk = status_disk_lock.lock().unwrap_or_else(|e| e.into_inner());
    let (profile, snapshot, key, generation) = {
        let mut state = status_state.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = custody.status_snapshot();
        let key =
            PersistedCustodyKey::new(state.generation, snapshot, state.latest_profile.as_ref());
        if !state.dirty && state.last_persisted.as_ref() == Some(&key) {
            return Ok(false);
        }
        let Some(mut profile) = state.latest_profile.clone() else {
            state.dirty = false;
            return Ok(false);
        };
        state.dirty = false;
        apply_custody_to_profile(&mut profile, browser_identities_isolated, snapshot.status);
        (profile, snapshot, key, state.generation)
    };
    cache_status(
        directory,
        &profile,
        snapshot.status,
        snapshot.diagnostic,
        snapshot.observed_at_ms,
    )?;
    let mut state = status_state.lock().unwrap_or_else(|e| e.into_inner());
    let current_mismatch = state
        .latest_profile
        .as_ref()
        .and_then(|profile| profile.browser_policy_mismatch.as_ref());
    let current_saved_login_ready = state
        .latest_profile
        .as_ref()
        .is_some_and(|profile| profile.saved_login_ready);
    if state.generation == generation
        && current_mismatch == key.browser_policy_mismatch.as_ref()
        && current_saved_login_ready == key.saved_login_ready
    {
        state.last_persisted = Some(key);
    }
    Ok(true)
}

pub struct Runtime {
    update_directory: PathBuf,
    status_directory: PathBuf,
    status_state: Arc<std::sync::Mutex<StatusSnapshotState>>,
    status_disk_lock: Arc<std::sync::Mutex<()>>,
    policy_root: PathBuf,
    upgrading: Arc<std::sync::atomic::AtomicBool>,
    operation_admission: Arc<tokio::sync::RwLock<()>>,
    config: Config,
    node_id: String,
    runtime_id: String,
    excluded: Vec<PathBuf>,
    custody: Arc<crate::node::custody::Custody>,
    roots: files::Roots,
    identity: process::Identity,
    browser_identity: process::Identity,
    dev_identity: Option<process::Identity>,
    #[cfg(target_os = "linux")]
    contexts: Mutex<context_dispatch::Contexts>,
    #[cfg(target_os = "linux")]
    context_resources: Option<context_runtime::BrowserResources>,
    #[cfg(any(target_os = "linux", test))]
    context_binding: Option<nyxid_machine::authority::Authority>,
    jobs: Arc<jobs::Jobs>,
    gateway: tokio::sync::OnceCell<Arc<gateway::Gateway>>,
    driver: Option<cua::Driver>,
    owner_driver: Option<cua::Driver>,
    desktop: desktop::Desktop,
    dev_desktop: desktop::Desktop,
    desktop_secret: Mutex<Option<zeroize::Zeroizing<Vec<u8>>>>,
    browser: Mutex<Option<browser::Browser>>,
    stale_extension_ids: std::sync::Mutex<Vec<String>>,
    browser_policy_reconcile_failed: std::sync::atomic::AtomicBool,
    dev_browser: Mutex<Option<dev_browser::DevBrowser>>,
    clipboard_files: Mutex<Vec<tempfile::NamedTempFile>>,
    operation_receipts: Arc<OperationReceipts>,
    owner_job_deadlines: std::sync::Mutex<
        std::collections::HashMap<
            String,
            (nyxid_machine::authority::OwnerJobAccess, std::time::Instant),
        >,
    >,
    replay: Mutex<ReplayGuard>,
    redactor: Arc<Mutex<Redactor>>,
    owner_control: tokio::sync::watch::Sender<u64>,
    dev_owner_control: tokio::sync::watch::Sender<u64>,
    turns: Arc<cancellation::Turns>,
    authority: authority::Fences,
    external_authority: external_authority::Fences,
    authority_watch: std::sync::atomic::AtomicBool,
}

impl Runtime {
    pub fn new(config: &Config, node_id: &str, config_dir: &Path) -> Result<Arc<Self>> {
        config.validate().map_err(anyhow::Error::msg)?;
        let identity = process::Identity::resolve(config.agent_user.as_deref())?;
        let browser = process::Identity::resolve(config.browser_user.as_deref())?;
        if !config.allow_root
            && ((config.shell && identity.uid == 0)
                || ((config.computer || config.browser_enabled()) && browser.uid == 0))
        {
            bail!("machine shell/computer as root requires --allow-root");
        }
        let excluded = vec![
            config_dir.to_owned(),
            dirs::home_dir()
                .context("home unavailable")?
                .join(".nyxid-node"),
        ];
        let roots = files::Roots::new(&config.roots, &excluded)?;
        let driver = config
            .cua_driver
            .as_ref()
            .filter(|_| config.computer || config.browser_enabled())
            .map(|path| cua::Driver::new(path.clone(), browser.clone(), config.computer_mode));
        let owner_driver = config
            .cua_driver
            .as_ref()
            .filter(|_| config.computer || config.browser_enabled())
            .map(|path| {
                cua::Driver::new(path.clone(), browser.clone(), config.computer_mode).for_human()
            });
        let redactor = Arc::new(Mutex::new(Redactor::default()));
        let runtime = Arc::new(Self {
            update_directory: update::directory(config, config_dir),
            status_directory: config_dir.to_owned(),
            status_state: Arc::new(std::sync::Mutex::new(StatusSnapshotState::default())),
            status_disk_lock: Arc::new(std::sync::Mutex::new(())),
            policy_root: PathBuf::from("/"),
            upgrading: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            operation_admission: Arc::new(tokio::sync::RwLock::new(())),
            config: config.clone(),
            node_id: node_id.into(),
            runtime_id: uuid::Uuid::new_v4().to_string(),
            excluded,
            custody: Arc::new(crate::node::custody::Custody::new(config_dir)),
            roots,
            identity,
            browser_identity: browser,
            dev_identity: process::Identity::resolve(config.effective_dev_browser_user()).ok(),
            #[cfg(target_os = "linux")]
            contexts: Mutex::new(context_dispatch::Contexts::default()),
            #[cfg(target_os = "linux")]
            context_resources: None,
            #[cfg(any(target_os = "linux", test))]
            context_binding: None,
            jobs: Arc::new(jobs::Jobs::new(config, redactor.clone())),
            gateway: tokio::sync::OnceCell::new(),
            driver,
            owner_driver,
            desktop: desktop::Desktop::default(),
            dev_desktop: desktop::Desktop::default(),
            desktop_secret: Mutex::new(None),
            browser: Mutex::new(None),
            stale_extension_ids: std::sync::Mutex::new(Vec::new()),
            browser_policy_reconcile_failed: std::sync::atomic::AtomicBool::new(false),
            dev_browser: Mutex::new(None),
            clipboard_files: Mutex::new(Vec::new()),
            operation_receipts: Arc::new(OperationReceipts::default()),
            replay: Mutex::new(ReplayGuard::default()),
            redactor,
            owner_control: tokio::sync::watch::channel(0).0,
            dev_owner_control: tokio::sync::watch::channel(0).0,
            turns: Arc::new(cancellation::Turns::default()),
            authority: authority::Fences::open(config_dir)?,
            external_authority: external_authority::Fences::open(config_dir)?,
            owner_job_deadlines: std::sync::Mutex::new(Default::default()),
            authority_watch: std::sync::atomic::AtomicBool::new(false),
        });
        Ok(runtime)
    }

    pub async fn connect(
        self: &Arc<Self>,
        sender: tokio::sync::mpsc::Sender<crate::node::ws_client::NodeWsMessage>,
        signing_secret: &[u8],
    ) -> Result<()> {
        self.refresh_custody().await;
        self.custody.monitor(self.custody_identities());
        self.ensure_authority_watch();
        let gateway = self
            .gateway
            .get_or_try_init(|| {
                gateway::Gateway::start(
                    Arc::downgrade(&self.jobs),
                    self.node_id.clone(),
                    self.runtime_id.clone(),
                    zeroize::Zeroizing::new(signing_secret.to_vec()),
                )
            })
            .await?;
        gateway.connect(sender.clone()).await;
        *self.desktop.sender.lock().await = Some(sender.clone());
        *self.dev_desktop.sender.lock().await = Some(sender.clone());
        #[cfg(target_os = "linux")]
        for child in self.context_children().await {
            *child.desktop.sender.lock().await = Some(sender.clone());
            *child.dev_desktop.sender.lock().await = Some(sender.clone());
            *child.desktop_secret.lock().await =
                Some(zeroize::Zeroizing::new(signing_secret.to_vec()));
        }
        *self.desktop_secret.lock().await = Some(zeroize::Zeroizing::new(signing_secret.to_vec()));
        if self.config.computer || self.config.browser_enabled() {
            self.start_capture(nyxid_machine::desktop::Display::Secure);
            self.start_capture(nyxid_machine::desktop::Display::Dev);
        }
        Ok(())
    }
    pub async fn disconnect(&self) {
        #[cfg(target_os = "linux")]
        for child in self.context_children().await {
            *child.desktop.sender.lock().await = None;
            *child.dev_desktop.sender.lock().await = None;
        }
        *self.desktop.sender.lock().await = None;
        *self.dev_desktop.sender.lock().await = None;
        if let Some(gateway) = self.gateway.get() {
            gateway.disconnect().await;
        }
    }
    pub fn negotiate_execution_approval(&self, enabled: bool) {
        if let Some(gateway) = self.gateway.get() {
            gateway.negotiate_execution_approval(enabled);
        }
    }
    pub async fn gateway_response(&self, id: &str, value: Value) {
        if let Some(gateway) = self.gateway.get() {
            gateway.response(id, value).await;
        }
    }
    pub async fn job_finished_ack(&self, request_id: &str) {
        if let Some(gateway) = self.gateway.get() {
            gateway.finished_ack(request_id).await;
        }
    }
    pub async fn binary(self: &Arc<Self>, bytes: &[u8]) {
        if let Ok(frame) = nyxid_machine::binary::Frame::decode(bytes) {
            if frame.kind == nyxid_machine::binary::Kind::Input {
                self.input_frame(frame).await;
            } else if let Some(gateway) = self.gateway.get() {
                gateway.chunk(frame).await;
            }
        }
    }

    fn browser_identities_isolated(&self) -> bool {
        self.identity.uid != 0
            && self.browser_identity.uid != 0
            && self.identity.uid != self.browser_identity.uid
            && self.identity.gid != self.browser_identity.gid
            && unsafe { libc::geteuid() } == 0
    }

    pub async fn profile(&self) -> MachineProfile {
        let tools = if let Some(driver) = &self.driver {
            tokio::time::timeout(std::time::Duration::from_secs(20), driver.tools())
                .await
                .ok()
                .and_then(|result| result.ok())
                .unwrap_or_else(|| driver.advertised_tools())
        } else {
            Vec::new()
        };
        #[cfg(target_os = "macos")]
        let computer_permissions = match &self.driver {
            Some(driver) => driver
                .permissions()
                .await
                .ok()
                .or_else(|| driver.last_permissions()),
            None => None,
        };
        #[cfg(not(target_os = "macos"))]
        let computer_permissions: Option<nyxid_machine::ComputerPermissions> = None;
        let computer_ready = computer_ready(&tools, computer_permissions.as_ref());
        let isolated = self.browser_identities_isolated();
        let browser_policy_mismatch = self.reconcile_or_check_browser_policy().await;
        let saved_login_ready = if browser_policy_mismatch.is_some() {
            false
        } else if self.config.browser_enabled() && self.config.managed_browser.is_some() {
            self.ensure_browser().await.is_ok()
                && match self.browser.lock().await.as_ref() {
                    Some(browser) => browser.ready().await,
                    None => false,
                }
        } else {
            false
        };
        let mut separation_evidence = self.separation_evidence().await;
        // Refresh parent custody here (outside `self.contexts.lock()`) after
        // slower driver/browser/separation probes so cold-start reports carry
        // a fresh observation without blocking context dispatch.
        self.refresh_custody().await;
        let snapshot = self.custody.status_snapshot();
        let custody = snapshot.status;
        separation_evidence.credential_custody = Some(custody.all_denied());
        let profile = MachineProfile {
            authority_timing_v1: true,
            installation: Some(update::installation(&self.config)),
            updater_ready: update::ready(&self.update_directory),
            updater: self.updater_status(),
            version: nyxid_machine::PROTOCOL_VERSION,
            runtime_id: self.runtime_id.clone(),
            shell: self.config.shell,
            files: self.config.files,
            computer: self.config.computer,
            browser: self.config.browser,
            authority_versions: vec![2, 3],
            exact_cancel: true,
            owner_paste_chunks: true,
            separated: Some(separation_evidence.support()),
            separation_evidence: Some(separation_evidence),
            separation_choice: self.config.separation_choice,
            os: std::env::consts::OS.into(),
            arch: std::env::consts::ARCH.into(),
            roots: self
                .config
                .roots
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            computer_mode: self.config.computer_mode,
            cua_version: self.driver.as_ref().map(|_| cua::VERSION.into()),
            computer_ready,
            computer_permissions,
            computer_tools: tools,
            browser_isolated: isolated
                && custody.browser == crate::node::custody::Observation::Denied
                && custody.developer == crate::node::custody::Observation::Denied,
            commands_isolated: Some(custody.command == crate::node::custody::Observation::Denied),
            saved_login_ready,
            browser_tools: self.config.browser_enabled(),
            browser_policy_mismatch,
        };
        {
            let mut state = self.status_state.lock().unwrap_or_else(|e| e.into_inner());
            state.generation = state.generation.wrapping_add(1);
            state.latest_profile = Some(profile.clone());
            state.dirty = true;
        }
        let directory = self.status_directory.clone();
        let custody_ref = self.custody.clone();
        let status_state = self.status_state.clone();
        let status_disk_lock = self.status_disk_lock.clone();
        match tokio::task::spawn_blocking(move || {
            write_latest_status_once(
                &directory,
                &custody_ref,
                isolated,
                &status_state,
                &status_disk_lock,
            )
        })
        .await
        {
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => tracing::warn!("machine_status_snapshot_unavailable"),
        }
        profile
    }

    /// Reconcile live custody state into the advertised machine capability payload
    /// without blocking the WebSocket reader. Never suppresses downgrades for
    /// expired or non-verified observations, schedules `machine-status.json`
    /// writes off-thread only when custody or its observation timestamp changed,
    /// and never overwrites a newer `profile()` snapshot with an older payload.
    pub fn reconcile_live_custody(&self, machine_json: &mut Value) -> bool {
        let (changed, _handle) = self.reconcile_live_custody_inner(machine_json);
        changed
    }

    fn reconcile_live_custody_inner(
        &self,
        machine_json: &mut Value,
    ) -> (bool, Option<tokio::task::JoinHandle<()>>) {
        let snapshot = self.custody.status_snapshot();
        let Ok(mut profile) = serde_json::from_value::<MachineProfile>(machine_json.clone()) else {
            return (false, None);
        };
        let isolated = self.browser_identities_isolated();
        let mut changed = apply_custody_to_profile(&mut profile, isolated, snapshot.status);
        if changed && let Some(object) = machine_json.as_object_mut() {
            object.insert("commands_isolated".into(), json!(profile.commands_isolated));
            object.insert("browser_isolated".into(), json!(profile.browser_isolated));
            if let Some(evidence) = &profile.separation_evidence {
                object.insert("separation_evidence".into(), json!(evidence));
            }
            if let Some(separated) = &profile.separated {
                object.insert("separated".into(), json!(separated));
            }
        }
        let (should_spawn, latest_mismatch) = {
            let mut state = self.status_state.lock().unwrap_or_else(|e| e.into_inner());
            if state.latest_profile.is_none() {
                state.latest_profile = Some(profile.clone());
            }
            let latest_mismatch = state
                .latest_profile
                .as_ref()
                .and_then(|latest| latest.browser_policy_mismatch.clone());
            let key =
                PersistedCustodyKey::new(state.generation, snapshot, state.latest_profile.as_ref());
            let should_spawn = if state.last_persisted.as_ref() == Some(&key) && !state.dirty {
                false
            } else {
                state.dirty = true;
                if state.writer_active {
                    false
                } else {
                    state.writer_active = true;
                    true
                }
            };
            (should_spawn, latest_mismatch)
        };
        if profile.browser_policy_mismatch != latest_mismatch {
            changed = true;
            if let Some(object) = machine_json.as_object_mut() {
                match &latest_mismatch {
                    Some(mismatch) => {
                        object.insert("browser_policy_mismatch".into(), json!(mismatch));
                        object.insert("saved_login_ready".into(), json!(false));
                    }
                    None => {
                        object.remove("browser_policy_mismatch");
                    }
                }
            }
        }
        if !should_spawn {
            return (changed, None);
        }
        (changed, self.spawn_status_writer(isolated))
    }

    fn update_status_browser_policy_mismatch(
        &self,
        mismatch: Option<nyxid_machine::BrowserPolicyMismatch>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let should_spawn = {
            let mut state = self.status_state.lock().unwrap_or_else(|e| e.into_inner());
            let latest = state.latest_profile.as_mut()?;
            let saved_login_changed = mismatch.is_some() && latest.saved_login_ready;
            if latest.browser_policy_mismatch == mismatch && !saved_login_changed {
                return None;
            }
            latest.browser_policy_mismatch = mismatch;
            if latest.browser_policy_mismatch.is_some() {
                latest.saved_login_ready = false;
            }
            state.generation = state.generation.wrapping_add(1);
            state.dirty = true;
            if state.writer_active {
                false
            } else {
                state.writer_active = true;
                true
            }
        };
        if !should_spawn {
            return None;
        }
        self.spawn_status_writer(self.browser_identities_isolated())
    }

    fn spawn_status_writer(&self, isolated: bool) -> Option<tokio::task::JoinHandle<()>> {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            let mut state = self.status_state.lock().unwrap_or_else(|e| e.into_inner());
            state.writer_active = false;
            return None;
        };
        let directory = self.status_directory.clone();
        let custody = self.custody.clone();
        let status_state = self.status_state.clone();
        let status_disk_lock = self.status_disk_lock.clone();
        Some(runtime.spawn_blocking(move || {
            let _guard = StatusWriterGuard {
                state: status_state.clone(),
            };
            loop {
                match write_latest_status_once(
                    &directory,
                    &custody,
                    isolated,
                    &status_state,
                    &status_disk_lock,
                ) {
                    Ok(wrote) => {
                        let mut state = status_state.lock().unwrap_or_else(|e| e.into_inner());
                        let current_key = PersistedCustodyKey::new(
                            state.generation,
                            custody.status_snapshot(),
                            state.latest_profile.as_ref(),
                        );
                        // Without a profile there is nothing to write; never spin.
                        if (!state.dirty && state.last_persisted.as_ref() == Some(&current_key))
                            || (!wrote && state.latest_profile.is_none())
                        {
                            state.writer_active = false;
                            break;
                        }
                    }
                    Err(_) => {
                        tracing::warn!("machine_status_snapshot_unavailable");
                        let mut state = status_state.lock().unwrap_or_else(|e| e.into_inner());
                        state.writer_active = false;
                        break;
                    }
                }
            }
        }))
    }

    fn custody_identities(&self) -> [Option<process::Identity>; 3] {
        [
            Some(self.identity.clone()),
            Some(self.browser_identity.clone()),
            self.developer_identity().ok().map(|i| i.into_owned()),
        ]
    }

    async fn refresh_custody(&self) {
        self.custody.observe(&self.custody_identities()).await;
    }

    async fn require_custody(&self) -> Result<()> {
        #[cfg(any(target_os = "linux", test))]
        let separated = self.context_binding.is_some();
        #[cfg(not(any(target_os = "linux", test)))]
        let separated = false;
        self.custody.require_ready(separated).await
    }

    fn developer_identity(&self) -> Result<std::borrow::Cow<'_, process::Identity>> {
        if let Some(identity) = &self.dev_identity {
            return Ok(std::borrow::Cow::Borrowed(identity));
        }
        // Shared installations may create the developer user after the daemon
        // starts. Retry that lookup at launch, retaining its typed diagnostic.
        // A separated context must use its supervisor-provisioned identity.
        #[cfg(target_os = "linux")]
        anyhow::ensure!(
            self.context_binding.is_none(),
            dev_browser::Failure::Identity
        );
        anyhow::ensure!(
            self.browser_identity.desktop.is_none(),
            dev_browser::Failure::Identity
        );
        process::Identity::resolve(self.config.effective_dev_browser_user())
            .map(std::borrow::Cow::Owned)
            .context(dev_browser::Failure::Identity)
    }

    fn dev_directory(&self, config: &nyxid_machine::config::ManagedBrowserConfig) -> PathBuf {
        if self.browser_identity.desktop.is_some() {
            self.dev_identity
                .as_ref()
                .and_then(|i| i.home.parent())
                .unwrap_or(&config.data_dir)
                .to_owned()
        } else {
            config.data_dir.clone()
        }
    }
    #[cfg(target_os = "linux")]
    fn display_endpoint(
        &self,
        display: nyxid_machine::desktop::Display,
    ) -> Option<(String, PathBuf)> {
        let identity = match display {
            nyxid_machine::desktop::Display::Secure => Some(&self.browser_identity),
            nyxid_machine::desktop::Display::Dev => self.dev_identity.as_ref(),
        };
        identity
            .and_then(|i| i.desktop.as_ref())
            .map(|d| (d.display.clone(), d.authority.clone()))
    }
    async fn separation_evidence(&self) -> nyxid_machine::context::Evidence {
        let mut evidence = separation::observe(
            &self.config,
            &self.identity,
            &self.browser_identity,
            self.dev_identity.as_ref(),
        )
        .await;
        evidence.credential_custody = Some(self.custody.status().all_denied());
        evidence
    }

    #[cfg(target_os = "linux")]
    async fn context_support(&self) -> nyxid_machine::context::Support {
        self.separation_evidence().await.support()
    }

    fn desktop_for(&self, display: nyxid_machine::desktop::Display) -> &desktop::Desktop {
        match display {
            nyxid_machine::desktop::Display::Secure => &self.desktop,
            nyxid_machine::desktop::Display::Dev => &self.dev_desktop,
        }
    }
    fn control_for(
        &self,
        display: nyxid_machine::desktop::Display,
    ) -> &tokio::sync::watch::Sender<u64> {
        #[cfg(target_os = "macos")]
        {
            let _ = display;
            &self.owner_control
        }
        #[cfg(target_os = "linux")]
        match display {
            nyxid_machine::desktop::Display::Secure => &self.owner_control,
            nyxid_machine::desktop::Display::Dev => &self.dev_owner_control,
        }
    }
    async fn cancel_exact_local(&self, scope: &cancellation::Scope, ids: &[String]) {
        if !scope.turn_id.is_empty() {
            self.turns.stop(Some(scope));
        }
        self.jobs.preempt_ids(ids).await;
        if let Some(gateway) = self.gateway.get() {
            gateway.cancel_jobs(ids).await;
        }
    }

    fn control_channels(
        &self,
        operation: Operation,
        parameters: &Value,
    ) -> (
        &tokio::sync::watch::Sender<u64>,
        &tokio::sync::watch::Sender<u64>,
    ) {
        #[cfg(target_os = "macos")]
        {
            let _ = (operation, parameters);
            (&self.owner_control, &self.owner_control)
        }
        #[cfg(target_os = "linux")]
        match operation {
            Operation::Browser if parameters["browser"] == "dev" => {
                (&self.dev_owner_control, &self.dev_owner_control)
            }
            Operation::Browser | Operation::Computer | Operation::FillLogin => {
                (&self.owner_control, &self.owner_control)
            }
            _ => (&self.owner_control, &self.dev_owner_control),
        }
    }
    pub async fn control_revision(&self, operation: Operation, parameters: &Value) -> u64 {
        #[cfg(target_os = "linux")]
        let child = self.result_context(operation, parameters).await;
        #[cfg(target_os = "linux")]
        if child.is_none() && parameters["_signed_authority"]["mode"] == "separated" {
            // An unprovisioned context starts with its own revision zero. The
            // legacy display's history is unrelated to its first operation.
            return 0;
        }
        #[cfg(target_os = "linux")]
        let runtime = child.as_deref().unwrap_or(self);
        #[cfg(not(target_os = "linux"))]
        let runtime = self;
        let (a, b) = runtime.control_channels(operation, parameters);
        (*a.borrow() << 32) | *b.borrow()
    }

    pub async fn send_result(
        &self,
        sender: &tokio::sync::mpsc::Sender<crate::node::ws_client::NodeWsMessage>,
        request_id: &str,
        operation: Operation,
        revision: u64,
        parameters: &Value,
        mut result: Value,
    ) {
        let receipt_replay = if receipt_operation(operation) {
            self.operation_receipts.take_replay(request_id).await
        } else {
            false
        };
        let Ok(permit) = sender.reserve().await else {
            return;
        };
        // Reserve first: a full socket queue must not let an old result escape
        // after takeover. This short read guard spans only serialization and
        // nonblocking enqueue, never socket I/O.
        #[cfg(target_os = "linux")]
        let child = self.result_context(operation, parameters).await;
        #[cfg(target_os = "linux")]
        let unprovisioned =
            child.is_none() && parameters["_signed_authority"]["mode"] == "separated";
        #[cfg(not(target_os = "linux"))]
        let unprovisioned = false;
        #[cfg(target_os = "linux")]
        let runtime = child.as_deref().unwrap_or(self);
        #[cfg(not(target_os = "linux"))]
        let runtime = self;
        let external = parameters["_signed_external_authority"].is_object();
        let owner_job = parameters["owner_job_access"].is_object();
        if owner_job && result.get("error").is_none() {
            let access = serde_json::from_value::<nyxid_machine::authority::OwnerJobAccess>(
                parameters["owner_job_access"].clone(),
            );
            let timing = {
                let mut deadlines = self
                    .owner_job_deadlines
                    .lock()
                    .expect("owner job deadlines");
                deadlines.retain(|_, (_, deadline)| *deadline > std::time::Instant::now());
                if operation == Operation::JobCancel {
                    // Receipt replays bypass handle_owner_job. Keep the original
                    // verified deadline; replay must neither extend it nor cancel again.
                    deadlines.get(request_id).cloned()
                } else {
                    deadlines.remove(request_id)
                }
            };
            if !access.is_ok_and(|access| {
                timing.is_some_and(|(expected, deadline)| {
                    expected == access && deadline > std::time::Instant::now()
                }) && access.valid(
                    &self.node_id,
                    &self.runtime_id,
                    parameters["job_id"].as_str().unwrap_or_default(),
                    chrono::Utc::now()
                        .timestamp_millis()
                        .saturating_add(nyxid_machine::authority::CLOCK_SKEW_MS),
                )
            }) {
                result = json!({"error":{"code":12421,"message":"machine_authority_stale: owner job authority expired"}});
            }
        }
        let stopped = if external || owner_job {
            None
        } else {
            let scope = serde_json::from_value(parameters.clone()).unwrap_or_default();
            Some(self.turns.subscribe(&scope))
        };
        let cancelled = stopped.as_ref().map(|receiver| receiver.borrow());
        let is_cancelled = cancelled.as_ref().is_some_and(|value| **value);
        let (a, b) = runtime.control_channels(operation, parameters);
        let a = a.borrow();
        let b = b.borrow();
        let current = if unprovisioned { 0 } else { (*a << 32) | *b };
        if !matches!(
            operation,
            Operation::AuthorityRenew
                | Operation::AuthorityRevoke
                | Operation::Cancel
                | Operation::CancelExact
                | Operation::Upgrade
                | Operation::UpgradeStatus
                | Operation::DesktopControl
                | Operation::DesktopClose
                | Operation::DesktopOpen
                | Operation::DesktopInput
        ) && !owner_job
            && (current != revision || is_cancelled)
        {
            let error = if is_cancelled {
                MachineError::TurnStopped
            } else {
                MachineError::OwnerInControl
            };
            let (code, message) = error.public();
            result = json!({"error":{"code":code,"message":message}});
        }
        if let Ok(Some(authority)) = serde_json::from_value::<
            Option<Box<nyxid_machine::authority::ExternalAuthority>>,
        >(parameters["_signed_external_authority"].clone())
        {
            if result.get("error").is_none()
                && !receipt_replay
                && !self.external_authority.live(&authority.lease_id)
                && !matches!(
                    operation,
                    Operation::AuthorityRenew | Operation::AuthorityRevoke | Operation::JobCancel
                )
            {
                result = json!({"error":{"code":12421,"message":"machine_authority_stale: external lease expired"}});
            }
            if !receipt_replay
                && !matches!(
                    operation,
                    Operation::AuthorityRenew | Operation::AuthorityRevoke | Operation::JobCancel
                )
                && !matches!(
                    result["error"]["code"].as_u64(),
                    Some(12401 | 12420 | 12421)
                )
            {
                self.external_authority.finish(&authority.lease_id);
            }
        }
        if let Ok(Some(authority)) = serde_json::from_value::<
            Option<Box<nyxid_machine::authority::Authority>>,
        >(parameters["_signed_authority"].clone())
        {
            if result.get("error").is_none()
                && !receipt_replay
                && !self.authority.live(&authority.lease_id)
                && !matches!(
                    operation,
                    Operation::AuthorityRenew | Operation::AuthorityRevoke
                )
            {
                result = json!({"error":{"code":12421,"message":"machine_authority_stale: acquire fresh authority"}});
            }
            // A renewal's acknowledgement is not the operation's completion.
            // Rejected signatures/envelopes may not mutate an existing lease.
            if !receipt_replay
                && !matches!(
                    operation,
                    Operation::AuthorityRenew | Operation::AuthorityRevoke
                )
                && !matches!(
                    result["error"]["code"].as_u64(),
                    Some(12401 | 12420 | 12421)
                )
            {
                self.authority.finish(&authority.lease_id);
            }
        }
        permit.send(crate::node::ws_client::NodeWsMessage::Text(
            json!({
                "type": "machine_result", "request_id": request_id, "result": result,
            })
            .to_string(),
        ));
    }

    pub fn updater_ready(&self) -> bool {
        update::ready(&self.update_directory)
    }

    pub fn updater_status(&self) -> Option<nyxid_machine::update::CompanionStatus> {
        update::reported_companion(&self.update_directory, update::installation(&self.config))
    }

    pub fn report_connected(&self) {
        if update::connected(&self.update_directory).is_err() {
            tracing::warn!("Machine updater reconnect marker could not be written");
        }
    }

    fn ensure_authority_watch(self: &Arc<Self>) {
        if !self
            .authority_watch
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            let weak = Arc::downgrade(self);
            tokio::spawn(async move {
                let mut interval = tokio::time::interval(std::time::Duration::from_millis(50));
                let mut last_output_sweep = std::time::Instant::now();
                loop {
                    interval.tick().await;
                    let Some(runtime) = weak.upgrade() else { break };
                    let mut jobs = runtime.authority.expired_jobs();
                    jobs.extend(runtime.external_authority.expired_jobs());
                    runtime.jobs.preempt_ids(&jobs).await;
                    if let Some(gateway) = runtime.gateway.get() {
                        gateway.cancel_jobs(&jobs).await;
                    }
                    if last_output_sweep.elapsed() >= std::time::Duration::from_secs(30) {
                        runtime.jobs.sweep_output().await;
                        last_output_sweep = std::time::Instant::now();
                    }
                }
            });
        }
    }
    pub async fn handle(self: &Arc<Self>, request: Request, signing_secret: &[u8]) -> Value {
        self.handle_with_input_sequence(request, signing_secret, None)
            .await
    }

    pub(super) async fn handle_desktop_input_frame(
        self: &Arc<Self>,
        request: Request,
        signing_secret: &[u8],
        sequence: u64,
    ) -> Value {
        self.handle_with_input_sequence(request, signing_secret, Some(sequence))
            .await
    }

    async fn handle_with_input_sequence(
        self: &Arc<Self>,
        request: Request,
        signing_secret: &[u8],
        input_sequence: Option<u64>,
    ) -> Value {
        if request.parameters.get("owner_job_access").is_some()
            && self.owner_job_access(&request).is_none()
        {
            return json!({"error":{"code":12421,"message":"machine_authority_stale: owner job authority expired or invalid"}});
        }
        // Replayed external results must still satisfy the signed live lease.
        // Cached receipts cannot turn revoked/expired authority into reads.
        if request.version == nyxid_machine::authority::EXTERNAL_VERSION
            && !self.external_envelope_valid(&request, false)
        {
            return json!({"error":{"code":12421,"message":"machine_authority_stale: acquire fresh external authority"}});
        }
        if receipt_operation(request.operation) {
            let request_id = request.request_id.clone();
            let fingerprint = receipt_fingerprint(&request);
            // Validate the signed identity and timestamp before consulting the
            // receipt cache. Duplicate nonce consumption is deliberately left
            // to the full replay check below; a cached result still requires a
            // valid HMAC and a fresh request.
            if self
                .replay
                .lock()
                .await
                .verify_signature_and_freshness(
                    &request,
                    &self.node_id,
                    signing_secret,
                    chrono::Utc::now().timestamp(),
                )
                .is_err()
            {
                return json!({"error":{"code":12401,"message":"machine signature or replay check failed"}});
            }
            match self
                .operation_receipts
                .begin(&request_id, fingerprint)
                .await
            {
                ReceiptDecision::Complete(result) => {
                    self.operation_receipts.mark_replay(&request_id).await;
                    tracing::info!(
                        request_id = %request_id,
                        operation = ?request.operation,
                        "machine operation receipt replayed"
                    );
                    return result;
                }
                ReceiptDecision::Conflict => {
                    tracing::warn!(
                        request_id = %request_id,
                        operation = ?request.operation,
                        "machine operation request identity conflict"
                    );
                    return json!({"error":{"code":12401,"message":"machine request identity conflict; retry with a new request"}});
                }
                ReceiptDecision::Capacity => {
                    self.operation_receipts.mark_replay(&request_id).await;
                    return json!({"error":{"code":12407,"message":"machine operation receipt capacity reached; retry later"}});
                }
                ReceiptDecision::Wait(notify) => {
                    tracing::info!(
                        request_id = %request_id,
                        operation = ?request.operation,
                        "machine operation receipt awaiting original result"
                    );
                    return match self
                        .operation_receipts
                        .wait(&request_id, fingerprint, notify)
                        .await
                    {
                        ReceiptWaitOutcome::Complete(result) => {
                            self.operation_receipts.mark_replay(&request_id).await;
                            result
                        }
                        ReceiptWaitOutcome::Conflict => {
                            json!({"error":{"code":12401,"message":"machine request identity conflict; retry with a new request"}})
                        }
                        ReceiptWaitOutcome::Pending => {
                            self.operation_receipts.mark_replay(&request_id).await;
                            unknown_receipt_result()
                        }
                    };
                }
                ReceiptDecision::Execute => {}
            }
            let verification = self.replay.lock().await.verify(
                &request,
                &self.node_id,
                signing_secret,
                chrono::Utc::now().timestamp(),
            );
            if verification.is_err() {
                let result = json!({"error":{"code":12401,"message":"machine signature or replay check failed"}});
                self.operation_receipts
                    .complete(&request_id, result.clone())
                    .await;
                return result;
            }
            let receipt_guard =
                ReceiptExecutionGuard::new(self.operation_receipts.clone(), request_id.clone());
            let metadata_receipt = request.operation == Operation::Exec
                && request.version == nyxid_machine::authority::EXTERNAL_VERSION;
            let result = self
                .handle_uncached(request, signing_secret, true, input_sequence)
                .await;
            let mut receipt = result.clone();
            if metadata_receipt && let Some(fields) = receipt.as_object_mut() {
                fields.remove("stdout");
                fields.remove("stderr");
                fields.insert("output_omitted_on_replay".into(), json!(true));
            }
            receipt_guard.finish(receipt).await;
            return result;
        }
        self.handle_uncached(request, signing_secret, false, input_sequence)
            .await
    }

    async fn handle_uncached(
        self: &Arc<Self>,
        mut request: Request,
        signing_secret: &[u8],
        already_verified: bool,
        input_sequence: Option<u64>,
    ) -> Value {
        if request.version == 2 {
            self.ensure_authority_watch();
        }
        if !already_verified
            && self
                .replay
                .lock()
                .await
                .verify(
                    &request,
                    &self.node_id,
                    signing_secret,
                    chrono::Utc::now().timestamp(),
                )
                .is_err()
        {
            return json!({"error":{"code":12401,"message":"machine signature or replay check failed"}});
        }
        if request.version == nyxid_machine::authority::EXTERNAL_VERSION {
            self.ensure_authority_watch();
            return self.handle_external(request).await;
        }
        if request.parameters.get("owner_job_access").is_some() {
            return self.handle_owner_job(request).await;
        }
        let mut authority_stop = None;
        if let Some(authority) = request.authority.as_ref() {
            let clock = match nyxid_machine::authority::LeaseClock::signed(
                request.timestamp,
                authority.expires_at_ms,
                chrono::Utc::now().timestamp_millis(),
            ) {
                Ok(clock) => clock,
                Err(error) => {
                    tracing::warn!(reason = error.reason(), request_id = %request.request_id, node_id = %self.node_id, "Machine authority timing rejected; check server and node UTC synchronization");
                    return json!({"error":{"code":12421,"message":"machine_authority_stale: check machine authority diagnostics","reason":error.reason()},"request_id":request.request_id});
                }
            };
            let result = match request.operation {
                Operation::AuthorityRenew => {
                    self.authority.renew_at(authority, &self.runtime_id, clock)
                }
                Operation::AuthorityRevoke => {
                    self.authority.revoke_at(authority, &self.runtime_id, clock)
                }
                _ => {
                    if !authority
                        .capabilities
                        .allows(request.operation, &request.parameters)
                        || request.parameters["conversation_id"] != authority.conversation_id
                        || request.parameters["turn_id"] != authority.turn_id
                    {
                        return json!({"error":{"code":12420,"message":"machine_permission_revoked: capability or task not authorized"}});
                    }
                    self.authority
                        .admit_at(
                            authority,
                            &self.runtime_id,
                            (request.operation == Operation::Exec)
                                .then(|| request.parameters["job_id"].as_str().map(str::to_owned))
                                .flatten(),
                            clock,
                        )
                        .map(|stop| authority_stop = Some(stop))
                }
            };
            if let Err(error) = result {
                let reason = if authority.runtime_id != self.runtime_id {
                    "authority_runtime_mismatch"
                } else {
                    authority::rejection_reason(&error)
                };
                tracing::warn!(reason, request_id = %request.request_id, node_id = %self.node_id, "Machine authority rejected");
                return json!({"error":{"code":12421,"message":"machine_authority_stale: check machine authority diagnostics","reason":reason},"request_id":request.request_id});
            }
            if matches!(
                request.operation,
                Operation::AuthorityRenew | Operation::AuthorityRevoke
            ) {
                #[cfg(target_os = "linux")]
                if request.operation == Operation::AuthorityRevoke
                    && request.parameters["quarantine_profiles"] == true
                    && self
                        .quarantine_profiles(&authority.agent_id, authority.revision)
                        .await
                        .is_err()
                {
                    return json!({"error":{"code":12421,"message":"context_quarantine_pending: retry revocation","reason":"context_quarantine_pending"}});
                }
                return json!({"accepted":true});
            }
        } else if self.authority.enrolled()
            && !matches!(
                request.operation,
                Operation::Cancel
                    | Operation::CancelExact
                    | Operation::Upgrade
                    | Operation::UpgradeStatus
                    | Operation::ContainerInspect
                    | Operation::ContainerMigrate
                    | Operation::DesktopOpen
                    | Operation::DesktopClose
                    | Operation::DesktopControl
                    | Operation::DesktopInput
            )
        {
            return json!({"error":{"code":12419,"message":"machine_authority_unsupported: v2 required for agent work"}});
        }
        #[cfg(target_os = "linux")]
        let context_runtime = if let Some(authority) =
            request.authority.as_ref().filter(|a| a.mode == "separated")
        {
            match Box::pin(self.context_instance(authority)).await {
                Ok(runtime) => Some(runtime),
                Err(error) => {
                    if let Some(unverified) =
                        error.downcast_ref::<crate::node::custody::Unverified>()
                    {
                        return custody_refusal(unverified.diagnostic);
                    }
                    let stage = context_dispatch::failure_stage(&error);
                    tracing::warn!(
                        stage,
                        reason = "context_preparation_failed",
                        "separated context unavailable"
                    );
                    return json!({"error":{"code":12419,"stage":stage,"message":"separated_context_unavailable: verify Linux Landlock ABI 6, separate users, private legacy roots and browser setup; shared fallback is disabled"}});
                }
            }
        } else if let Some(id) = request.parameters["context_id"].as_str().filter(|_| {
            matches!(
                request.operation,
                Operation::DesktopOpen
                    | Operation::DesktopClose
                    | Operation::DesktopControl
                    | Operation::DesktopInput
            )
        }) {
            match self.contexts.lock().await.runtimes.get(id).cloned() {
                Some(runtime) => Some(runtime),
                None => {
                    return json!({"error":{"code":12419,"message":"separated_context_unavailable: context is not running"}});
                }
            }
        } else {
            None
        };
        #[cfg(target_os = "linux")]
        let executor = context_runtime.as_deref().unwrap_or(self);
        #[cfg(not(target_os = "linux"))]
        let executor = {
            if request
                .authority
                .as_ref()
                .is_some_and(|a| a.mode == "separated")
                || (request.parameters["context_id"].as_str().is_some()
                    && matches!(
                        request.operation,
                        Operation::DesktopOpen
                            | Operation::DesktopClose
                            | Operation::DesktopControl
                            | Operation::DesktopInput
                    ))
            {
                return json!({"error":{"code":12419,"message":"separated_requires_linux: use a separate machine container or VM"}});
            }
            self.as_ref()
        };
        request.parameters["_machine_authority"] =
            serde_json::to_value(&request.authority).unwrap_or(Value::Null);
        request.parameters["_machine_request_id"] = json!(request.request_id);
        if let Some(object) = request.parameters.as_object_mut() {
            match input_sequence {
                Some(sequence) => {
                    object.insert("_desktop_input_sequence".into(), json!(sequence));
                }
                None => {
                    object.remove("_desktop_input_sequence");
                }
            }
        }
        let agent_operation = !matches!(
            request.operation,
            Operation::Cancel
                | Operation::CancelExact
                | Operation::Upgrade
                | Operation::UpgradeStatus
                | Operation::DesktopControl
                | Operation::DesktopClose
                | Operation::DesktopOpen
                | Operation::DesktopInput
        );
        let (first, second) = executor.control_channels(request.operation, &request.parameters);
        let revision = (*first.borrow(), *second.borrow());
        let result = if let Some(mut stopped) = authority_stop {
            if *stopped.borrow_and_update() {
                return json!({"error":{"code":12421,"message":"machine_authority_stale: acquire fresh authority"}});
            }
            tokio::select! {
                biased;
                _=stopped.changed()=>Err(MachineError::AuthorityStale),
                value=executor.execute(request.operation,request.parameters)=>value,
            }
        } else {
            executor
                .execute(request.operation, request.parameters)
                .await
        };
        if let Some(authority) = &request.authority
            && !self.authority.live(&authority.lease_id)
        {
            return json!({"error":{"code":12421,"message":"machine_authority_stale: acquire fresh authority"}});
        }
        match result {
            Ok(mut value) => {
                scrub_value(&mut value, &*self.redactor.lock().await);
                if agent_operation && (*first.borrow(), *second.borrow()) != revision {
                    let (code, message) = MachineError::OwnerInControl.public();
                    return json!({"error":{"code":code,"message":message}});
                }
                value
            }
            Err(error) => {
                if let MachineError::Custody(diagnostic) = &error {
                    return custody_refusal(*diagnostic);
                }
                let (code, message) = error.public();
                let mut result = json!({"error":{"code":code,"message":message}});
                if let MachineError::BrowserPolicyMismatch { setup_command } = &error {
                    result["error"]["reason"] = json!(browser::POLICY_MISMATCH_REASON);
                    result["error"]["setup_command"] = json!(setup_command);
                }
                if let MachineError::DesktopInput(failure) = &error {
                    result["error"]["reason"] = json!(failure.reason());
                    if let Some(limit_bytes) = failure.limit_bytes() {
                        result["error"]["limit_bytes"] = json!(limit_bytes);
                    }
                }
                if let MachineError::File(failure) = &error {
                    result["error"]["reason"] = json!(failure.reason);
                    if let Some(exit_code) = failure.exit_code {
                        result["error"]["exit_code"] = json!(exit_code);
                    }
                    if let Some(signal) = failure.signal {
                        result["error"]["signal"] = json!(signal);
                    }
                }
                if matches!(
                    error,
                    MachineError::Driver(cua::DriverError::ToolUnsupported)
                ) {
                    result["error"]["computer_tools"] = json!(
                        self.driver
                            .as_ref()
                            .map(|d| d
                                .advertised_tools()
                                .into_iter()
                                .take(64)
                                .collect::<Vec<_>>())
                            .unwrap_or_default()
                    );
                    result["error"]["browser_hint"] = json!(
                        "Use nyx__machine_browser action=snapshot for page content; browser=dev action=screenshot attaches an owner screenshot."
                    );
                }
                if let MachineError::Driver(cua::DriverError::Restarting { retry_after_ms }) = error
                {
                    result["error"]["retry_after_ms"] = json!(retry_after_ms);
                }
                result
            }
        }
    }

    async fn execute(
        &self,
        operation: Operation,
        parameters: Value,
    ) -> std::result::Result<Value, MachineError> {
        let human = matches!(
            operation,
            Operation::Cancel
                | Operation::CancelExact
                | Operation::Upgrade
                | Operation::UpgradeStatus
                | Operation::DesktopControl
                | Operation::DesktopClose
                | Operation::DesktopOpen
                | Operation::DesktopInput
        );
        if human {
            return self
                .execute_inner(operation, parameters)
                .await
                .map_err(MachineError::from);
        }
        let _admission = self.operation_admission.read().await;
        if self.upgrading.load(std::sync::atomic::Ordering::Acquire) {
            return Err(MachineError::TurnStopped);
        }
        let scope: cancellation::Scope =
            serde_json::from_value(parameters.clone()).map_err(|_| MachineError::Operation)?;
        let mut stopped = self.turns.subscribe(&scope);
        if *stopped.borrow_and_update() {
            return Err(MachineError::TurnStopped);
        }
        let (first, second) = self.control_channels(operation, &parameters);
        let mut control = first.subscribe();
        let mut other_control = second.subscribe();
        let other_revision = *other_control.borrow_and_update();
        let revision = *control.borrow_and_update();
        if revision & 1 != 0 || other_revision & 1 != 0 {
            return Err(MachineError::OwnerInControl);
        }
        let result = tokio::select! {
            biased;
            _ = stopped.changed() => Err(MachineError::TurnStopped),
            _ = control.changed() => Err(MachineError::OwnerInControl),
            _ = other_control.changed() => Err(MachineError::OwnerInControl),
            result = self.execute_inner(operation, parameters) => result.map_err(MachineError::from),
        };
        if *stopped.borrow() {
            return Err(MachineError::TurnStopped);
        }
        // A completed operation may race takeover. Never deliver its late result.
        if *control.borrow() != revision || *other_control.borrow() != other_revision {
            return Err(MachineError::OwnerInControl);
        }
        result
    }

    async fn execute_inner(&self, operation: Operation, mut parameters: Value) -> Result<Value> {
        // Loss of custody closes effectful admission, never a signed stop.
        // Signature, authority, job and display checks still run as usual.
        if !matches!(
            operation,
            Operation::JobCancel
                | Operation::Cancel
                | Operation::CancelExact
                | Operation::DesktopClose
        ) {
            self.require_custody().await?;
        }
        let profile = MachineProfile {
            version: nyxid_machine::PROTOCOL_VERSION,
            shell: self.config.shell,
            files: self.config.files,
            computer: self.config.computer,
            browser: self.config.browser,
            authority_versions: vec![2],
            exact_cancel: true,
            ..Default::default()
        };
        if !operation.allowed(&profile) {
            bail!("machine capability disabled locally");
        }
        match operation {
            Operation::AuthorityRenew | Operation::AuthorityRevoke => {
                bail!("authority command requires v2")
            }
            Operation::ContainerInspect | Operation::ContainerMigrate => {
                update::container_operation(
                    &self.identity,
                    &self.config,
                    &parameters,
                    operation == Operation::ContainerMigrate,
                )
                .await
            }
            Operation::UpgradeStatus => {
                let progress = update::progress(&self.update_directory);
                if progress.as_ref().is_some_and(|p| p.phase.terminal()) {
                    self.upgrading
                        .store(false, std::sync::atomic::Ordering::Release);
                }
                Ok(
                    json!({"progress":progress,"updater_ready":update::ready(&self.update_directory), "updater": self.updater_status()}),
                )
            }
            Operation::Upgrade => {
                let target = string(&parameters, "version")?;
                if self
                    .upgrading
                    .swap(true, std::sync::atomic::Ordering::AcqRel)
                {
                    return Ok(json!({"accepted":false,"reason":"update_in_progress"}));
                }
                let automatic = parameters["automatic"] == true;
                if automatic
                    && (self.contexts_busy().await
                        || self.owner_in_control()
                        || self.desktop.session.lock().await.is_some()
                        || self.dev_desktop.session.lock().await.is_some()
                        || self.jobs.any_running().await
                        || self.operation_admission.try_write().is_err())
                {
                    self.upgrading
                        .store(false, std::sync::atomic::Ordering::Release);
                    return Ok(json!({"accepted":false,"reason":"machine_busy"}));
                }
                if !automatic {
                    self.turns.stop(None);
                    if let Some(driver) = &self.driver {
                        driver.stop().await;
                    }
                    let ids = self.jobs.preempt_scope(None).await;
                    if let Some(gateway) = self.gateway.get() {
                        gateway.cancel_jobs(&ids).await;
                    }
                }
                let result = update::request(
                    &self.update_directory,
                    target,
                    parameters["owner_rollback"] == true,
                );
                if result.is_err() {
                    self.upgrading
                        .store(false, std::sync::atomic::Ordering::Release);
                    return Ok(
                        json!({"accepted":false,"reason":"updater_unavailable","note":"Open Assistant → Machines to install or repair the updater. No update was started."}),
                    );
                }
                Ok(json!({"accepted":true,"progress":update::progress(&self.update_directory)}))
            }
            Operation::Exec => {
                if string(&parameters, "runtime_id")? != self.runtime_id {
                    bail!("machine runtime changed; refresh machine list");
                }
                let gateway = self.gateway.get().context("machine gateway unavailable")?;
                let environment_spec: nyxid_machine::gateway::Environment = serde_json::from_value(
                    parameters.get("environment").cloned().unwrap_or(json!({})),
                )?;
                let environment = gateway
                    .environment(
                        string(&parameters, "job_id")?,
                        string(&parameters, "conversation_id")?,
                        &environment_spec,
                    )
                    .await?;
                gateway
                    .bind_authority(
                        string(&parameters, "job_id")?,
                        &parameters["_machine_authority"],
                    )
                    .await;

                let mut request: jobs::Exec = serde_json::from_value(parameters)?;
                let background = request.background;
                let id = request.job_id.clone();
                let timeout = request.timeout_secs.unwrap_or(120);
                request.background = true;
                let result = self
                    .jobs
                    .start(request, &self.identity, &self.roots, &environment)
                    .await;
                if result.is_err() {
                    gateway.remove_job(&id).await;
                }
                let result = result?;
                if background {
                    Ok(result)
                } else {
                    let result = self.jobs.foreground_result(&id, timeout + 5).await?;
                    if self.owner_in_control() {
                        return Err(MachineError::OwnerInControl.into());
                    }
                    Ok(result)
                }
            }
            Operation::ProxyUpload | Operation::ServiceCall | Operation::JobFinished => {
                bail!("service events are node initiated only")
            }
            Operation::Job => {
                self.jobs
                    .authorize_assistant(string(&parameters, "job_id")?)
                    .await?;
                let result = self
                    .jobs
                    .result(
                        string(&parameters, "job_id")?,
                        parameters["wait_secs"].as_u64().unwrap_or(0).min(60),
                        parameters["output_offset"].as_u64().unwrap_or(0),
                        parameters["stderr_offset"].as_u64().unwrap_or(0),
                    )
                    .await?;
                if self.owner_in_control() {
                    return Err(MachineError::OwnerInControl.into());
                }
                Ok(result)
            }
            Operation::JobCancel => {
                let id = string(&parameters, "job_id")?;
                self.jobs.authorize_assistant(id).await?;
                self.jobs.cancel(id).await
            }
            Operation::ListFiles
            | Operation::ReadFile
            | Operation::WriteFile
            | Operation::EditFile => self.file_operation(operation, parameters).await,
            Operation::Computer => {
                self.ensure_browser().await?;
                let clipboard = parameters["tool"] == "clipboard_write";
                let window_state = parameters["tool"] == "get_window_state";
                let mut staged = Vec::new();
                // cua's output-file option bypasses NyxID's memory-only output path.
                if let Some(args) = parameters
                    .get_mut("arguments")
                    .and_then(Value::as_object_mut)
                {
                    args.remove("screenshot_out_file");
                    if window_state {
                        args.entry("include_screenshot").or_insert(json!(false));
                        args.entry("max_elements").or_insert(json!(800));
                        args.entry("timeout_ms").or_insert(json!(1200));
                    }
                    args.insert("session".into(), json!("nyxid-agent"));
                    if clipboard {
                        for key in ["file_path", "image_path"] {
                            if let Some(path) = args.get(key).and_then(Value::as_str) {
                                let file = self.stage_clipboard_file(path).await?;
                                args.insert(key.into(), json!(file.path()));
                                staged.push(file);
                            }
                        }
                    }
                }
                let result = self
                    .driver
                    .as_ref()
                    .context(MachineError::Computer)?
                    .call(
                        string(&parameters, "tool")?,
                        parameters.get("arguments").cloned().unwrap_or(json!({})),
                    )
                    .await?;
                if clipboard && result["isError"] != true {
                    // File clipboards may reference the path until the next copy.
                    *self.clipboard_files.lock().await = staged;
                }
                self.desktop_activity(
                    string(&parameters, "tool")?,
                    nyxid_machine::desktop::Display::Secure,
                )
                .await;
                Ok(if window_state {
                    cua::compact_window_state(result)
                } else {
                    result
                })
            }
            Operation::Browser if nyxid_machine::is_secure_browser_screenshot(&parameters) => {
                Err(MachineError::SecureBrowserScreenshotRefused.into())
            }
            Operation::Browser => {
                let result = match parameters["browser"].as_str().unwrap_or("secure") {
                    "secure" => {
                        if matches!(
                            parameters["action"].as_str(),
                            Some("evaluate" | "console" | "network")
                        ) {
                            bail!(
                                "This action requires browser=dev; secure never exposes DevTools"
                            );
                        }
                        self.ensure_browser().await.context(MachineError::Browser)?;
                        self.secure_browser_action(&parameters).await?
                    }
                    "dev" => {
                        let config = self
                            .config
                            .managed_browser
                            .as_ref()
                            .context(MachineError::Browser)?;
                        let mut guard = self.dev_browser.lock().await;
                        // Cancellation drops the pipe and process. A following turn
                        // starts a fresh session, never consumes a stale CDP reply.
                        let mut browser = match guard.take() {
                            Some(browser) => browser,
                            None => {
                                let identity = self.developer_identity()?;
                                dev_browser::DevBrowser::launch(
                                    &self.dev_directory(config),
                                    identity.as_ref(),
                                    &config.binary,
                                    config.container,
                                )
                                .await?
                            }
                        };
                        let result = async {
                            let result = if matches!(
                                parameters["action"].as_str(),
                                Some("click" | "type" | "select" | "press")
                            ) && parameters["input_mode"] != "dom_fallback"
                            {
                                let mut probe = parameters.clone();
                                probe["input_action"] = parameters["action"].clone();
                                probe["action"] = json!("_prepare");
                                let prepared = browser.action(&probe).await?;
                                if prepared["status"] == "refused" {
                                    return Ok::<_, anyhow::Error>(prepared);
                                }
                                if parameters["action"] == "select" {
                                    let Some(select_token) = prepared["snapshot"]["select_token"]
                                        .as_str()
                                        .map(str::to_owned)
                                    else {
                                        return Ok::<_, anyhow::Error>(json!({
                                            "status": "refused",
                                            "reason": "select_not_applied: browser actions script is out of date and could not verify selection; restart the node to refresh the developer browser",
                                        }));
                                    };
                                    let already_selected =
                                        prepared["snapshot"]["already_selected"] == true;
                                    if !already_selected {
                                        self.browser_native_input(
                                            &parameters,
                                            &prepared["snapshot"],
                                            nyxid_machine::desktop::Display::Dev,
                                        )
                                        .await?;
                                    }
                                    let mut verify = parameters.clone();
                                    if let Some(object) = verify.as_object_mut() {
                                        object.remove("text");
                                        object.remove("key");
                                        object.remove("value");
                                    }
                                    verify["action"] = json!("_verify_select");
                                    verify["tab_id"] = prepared["snapshot"]["tab_id"].clone();
                                    verify["select_token"] = json!(select_token);
                                    let max_attempts = if already_selected {
                                        1
                                    } else {
                                        browser_input::SELECT_VERIFY_ATTEMPTS
                                    };
                                    for attempt in 0..max_attempts {
                                        if !already_selected {
                                            tokio::time::sleep(std::time::Duration::from_millis(
                                                35,
                                            ))
                                            .await;
                                        }
                                        let last = attempt + 1 == max_attempts;
                                        verify["finish"] = json!(last);
                                        let verified = browser.action(&verify).await?;
                                        if verified["status"] != "ok" {
                                            return Ok::<_, anyhow::Error>(verified);
                                        }
                                        if verified["snapshot"]["matched"] == true {
                                            break;
                                        }
                                        if last {
                                            return Ok::<_, anyhow::Error>(json!({
                                                "status": "refused",
                                                "reason": browser_input::select_refusal_reason(
                                                    &verified["snapshot"],
                                                ),
                                            }));
                                        }
                                    }
                                } else {
                                    self.browser_native_input(
                                        &parameters,
                                        &prepared["snapshot"],
                                        nyxid_machine::desktop::Display::Dev,
                                    )
                                    .await?;
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(35)).await;
                                let mut observe = parameters.clone();
                                if let Some(object) = observe.as_object_mut() {
                                    object.remove("text");
                                    object.remove("key");
                                    object.remove("value");
                                }
                                observe["action"] = json!("snapshot");
                                let mut result = browser.action(&observe).await?;
                                result["input_mode"] = json!("trusted");
                                result
                            } else {
                                browser.action(&parameters).await?
                            };
                            Ok::<_, anyhow::Error>(result)
                        }
                        .await;
                        if result.is_ok() {
                            *guard = Some(browser);
                        }
                        result?
                    }
                    _ => bail!("Choose secure or dev browser"),
                };
                self.desktop_activity(
                    parameters["action"].as_str().unwrap_or("browser"),
                    if parameters["browser"] == "dev" {
                        nyxid_machine::desktop::Display::Dev
                    } else {
                        nyxid_machine::desktop::Display::Secure
                    },
                )
                .await;
                Ok(result)
            }
            Operation::CancelExact => {
                let scope: cancellation::Scope = serde_json::from_value(parameters.clone())?;
                anyhow::ensure!(
                    !scope.conversation_id.is_empty(),
                    "exact_cancel_conversation_required"
                );
                let ids: Vec<String> = serde_json::from_value(parameters["job_ids"].clone())?;
                anyhow::ensure!(ids.len() <= 1024, "exact_cancel_job_limit");
                self.cancel_exact_local(&scope, &ids).await;
                #[cfg(target_os = "linux")]
                {
                    let runtimes: Vec<_> = self
                        .contexts
                        .lock()
                        .await
                        .runtimes
                        .values()
                        .cloned()
                        .collect();
                    for runtime in runtimes {
                        runtime.cancel_exact_local(&scope, &ids).await;
                    }
                }
                Ok(json!({"stopped": true}))
            }
            Operation::Cancel => {
                let scope = if parameters["all"] == true {
                    None
                } else {
                    Some(serde_json::from_value::<cancellation::Scope>(
                        parameters.clone(),
                    )?)
                };
                if scope.is_none() {
                    // Include turns admitted by the server whose first signed
                    // operation is still in transit when the owner presses Stop.
                    if let Some(scopes) = parameters.get("scopes").and_then(Value::as_array) {
                        for value in scopes.iter().take(1024) {
                            let late: cancellation::Scope = serde_json::from_value(value.clone())?;
                            self.turns.stop(Some(&late));
                        }
                    }
                }
                self.turns.stop(scope.as_ref());
                // Driver stop is lock-free; jobs receive SIGKILL immediately.
                if scope.is_none()
                    && let Some(driver) = &self.driver
                {
                    driver.stop().await;
                }
                let jobs_scope = scope.as_ref().map(|s| cancellation::Scope {
                    conversation_id: s.conversation_id.clone(),
                    turn_id: String::new(),
                });
                let ids = self.jobs.preempt_scope(jobs_scope.as_ref()).await;
                if let Some(gateway) = self.gateway.get() {
                    gateway.cancel_jobs(&ids).await;
                }
                Ok(json!({"stopped":true}))
            }
            Operation::DesktopControl => {
                let display = nyxid_machine::desktop::Display::from_parameters(&parameters)
                    .map_err(anyhow::Error::msg)?;
                let desktop = self.desktop_for(display);
                let control = self.control_for(display);
                let owner = parameters["owner"]
                    .as_bool()
                    .context("invalid controller")?;
                #[cfg(target_os = "macos")]
                if owner {
                    let other =
                        self.desktop_for(if display == nyxid_machine::desktop::Display::Secure {
                            nyxid_machine::desktop::Display::Dev
                        } else {
                            nyxid_machine::desktop::Display::Secure
                        });
                    if other
                        .session
                        .lock()
                        .await
                        .as_ref()
                        .is_some_and(|s| s.controller.is_some())
                    {
                        return Err(MachineError::OwnerInControl.into());
                    }
                }
                let mut session_guard = desktop.session.lock().await;
                let session = session_guard.as_mut().context("desktop session closed")?;
                if parameters["session_id"] != session.id.to_string() {
                    bail!("desktop session mismatch");
                }
                let revision = parameters["revision"]
                    .as_u64()
                    .context("controller revision missing")?;
                if revision <= session.control_revision {
                    bail!("stale desktop controller");
                }
                if !owner && session.controller.as_deref() != parameters["viewer_id"].as_str() {
                    bail!("desktop controller changed");
                }
                let viewer = if owner {
                    Some(string(&parameters, "viewer_id")?.to_owned())
                } else {
                    None
                };
                // Flip admission and cancellation before any work that can wait.
                control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2 + 1);
                session.controller = viewer;
                session.control_revision = revision;
                session.last_input_sequence = 0;
                session.budget.reset();
                session.frame_revision += 1;
                let text = std::mem::take(&mut session.owner_text);
                drop(session_guard);
                if owner {
                    if (cfg!(target_os = "macos")
                        || display == nyxid_machine::desktop::Display::Secure)
                        && let Some(driver) = &self.driver
                    {
                        driver.stop().await;
                    }
                    self.jobs.preempt_identity(self.identity.uid).await;
                }
                if !text.is_empty() {
                    self.redactor
                        .lock()
                        .await
                        .register(&text)
                        .map_err(anyhow::Error::msg)?;
                }
                if !owner {
                    if (cfg!(target_os = "macos")
                        || display == nyxid_machine::desktop::Display::Secure)
                        && let Some(driver) = &self.owner_driver
                    {
                        driver.stop().await;
                    }
                    let session = desktop.session.lock().await;
                    if session.as_ref().is_none_or(|active| {
                        active.control_revision != revision || active.controller.is_some()
                    }) {
                        bail!("desktop controller changed during hand-back");
                    }
                    control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2);
                }
                Ok(json!({"controller":if owner{"owner"}else{"agent"}}))
            }
            Operation::DesktopClose => {
                let display = nyxid_machine::desktop::Display::from_parameters(&parameters)
                    .map_err(anyhow::Error::msg)?;
                let desktop = self.desktop_for(display);
                if *self.control_for(display).borrow() & 1 != 0 {
                    return Err(MachineError::OwnerInControl.into());
                }
                *desktop.session.lock().await = None;
                Ok(json!({"closed":true}))
            }
            Operation::DesktopOpen => self.desktop_open(&parameters).await,
            Operation::DesktopInput => self.desktop_input(&parameters).await,
            Operation::SaveAttachment => {
                self.file_operation(Operation::WriteFile, parameters).await
            }
            Operation::ShareFile => self.file_operation(Operation::ReadFile, parameters).await,
            Operation::FillLogin => {
                if parameters.get("browser").is_some_and(|v| v != "secure") {
                    return Err(MachineError::SecureBrowserRequired.into());
                }
                let value = match parameters["value"].take() {
                    Value::String(value) => zeroize::Zeroizing::new(value),
                    _ => bail!("missing saved-login value"),
                };
                let origins: Vec<String> =
                    serde_json::from_value(parameters["allowed_origins"].clone())?;
                let field = string(&parameters, "field")?;
                self.ensure_browser().await.context(MachineError::Browser)?;
                let browser = self.browser.lock().await;
                self.redactor
                    .lock()
                    .await
                    .register_credential(&value)
                    .map_err(anyhow::Error::msg)?;
                browser
                    .as_ref()
                    .context(MachineError::Browser)?
                    .fill(field, &origins, &value)
                    .await
                    .context(MachineError::Browser)
            }
        }
    }

    fn owner_in_control(&self) -> bool {
        *self.owner_control.borrow() & 1 != 0 || *self.dev_owner_control.borrow() & 1 != 0
    }

    async fn ensure_dev_browser(&self) -> Result<()> {
        self.require_custody().await?;
        let config = self
            .config
            .managed_browser
            .as_ref()
            .context(MachineError::Browser)?;
        let mut browser = self.dev_browser.lock().await;
        if browser.is_none() {
            let identity = self.developer_identity()?;
            *browser = Some(
                dev_browser::DevBrowser::launch(
                    &self.dev_directory(config),
                    identity.as_ref(),
                    &config.binary,
                    config.container,
                )
                .await?,
            );
        }
        Ok(())
    }

    fn can_reconcile_browser_policy(
        &self,
        managed: &nyxid_machine::config::ManagedBrowserConfig,
    ) -> bool {
        #[cfg(any(target_os = "linux", test))]
        let is_parent = self.context_binding.is_none();
        #[cfg(not(any(target_os = "linux", test)))]
        let is_parent = true;
        is_parent
            && !managed.container
            && self.policy_root == Path::new("/")
            && unsafe { libc::geteuid() } == 0
            && self.config.browser_user.is_some()
    }

    async fn reconcile_or_check_browser_policy(
        &self,
    ) -> Option<nyxid_machine::BrowserPolicyMismatch> {
        if !self.config.browser_enabled() {
            return None;
        }
        let managed = self.config.managed_browser.as_ref()?;
        if managed.container {
            return None;
        }
        let pin = browser::extension_pin();
        let mut status = browser::inspect_policy_in(&self.policy_root, managed, &pin)?;
        if matches!(
            status,
            browser::PolicyStatus::ExtensionIdMismatch { .. }
                | browser::PolicyStatus::PackageHashMismatch { .. }
        ) && self.can_reconcile_browser_policy(managed)
            && !self
                .browser_policy_reconcile_failed
                .load(std::sync::atomic::Ordering::Relaxed)
        {
            let old_ids = match &status {
                browser::PolicyStatus::ExtensionIdMismatch {
                    policy, manifest, ..
                } => [policy.clone(), manifest.clone()]
                    .into_iter()
                    .flatten()
                    .filter(|id| browser::is_extension_id(id) && id != &pin.extension_id)
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            };
            let mut browser_guard = self.browser.lock().await;
            if let Some(active) = browser_guard.take() {
                active.stop().await;
            }
            match browser::install_system_browser_for(&managed.binary, managed.update_port) {
                Ok(()) => {
                    if !old_ids.is_empty()
                        && let Ok(mut pending) = self.stale_extension_ids.lock()
                    {
                        for id in old_ids {
                            if !pending.contains(&id) {
                                pending.push(id);
                            }
                        }
                    }
                    tracing::info!(
                        reason = "privileged_browser_policy_reconciled",
                        expected_extension_id = %pin.extension_id,
                        "reconciled managed browser policies for updated extension"
                    );
                    if let Some(refreshed) =
                        browser::inspect_policy_in(&self.policy_root, managed, &pin)
                    {
                        status = refreshed;
                    }
                }
                Err(_) => {
                    // A failed root repair stays failed until the supervisor restarts,
                    // so later calls do not stop a running browser to retry it.
                    self.browser_policy_reconcile_failed
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    tracing::warn!(
                        reason = "privileged_browser_policy_reconcile_failed",
                        expected_extension_id = %pin.extension_id,
                        "failed to reconcile managed browser policies for updated extension"
                    );
                }
            }
        }
        if let browser::PolicyStatus::ExtensionIdMismatch {
            expected,
            policy,
            manifest,
        } = status
        {
            let setup_command =
                browser::recovery_setup_command(&self.config, &self.status_directory);
            tracing::warn!(
                reason = browser::POLICY_MISMATCH_REASON,
                expected_extension_id = %expected,
                policy_extension_id = policy.as_deref().unwrap_or("missing"),
                manifest_extension_id = manifest.as_deref().unwrap_or("missing"),
                setup_command = %setup_command,
                "managed browser policy extension ID mismatch; rerun setup to update managed browser policies"
            );
            return Some(nyxid_machine::BrowserPolicyMismatch {
                reason: browser::POLICY_MISMATCH_REASON.into(),
                setup_command,
            });
        }
        None
    }

    async fn ensure_browser(&self) -> Result<()> {
        self.require_custody().await?;
        let Some(config) = self.config.managed_browser.as_ref() else {
            return Ok(());
        };
        if let Some(mismatch) = self.reconcile_or_check_browser_policy().await {
            let _ = self.update_status_browser_policy_mismatch(Some(mismatch.clone()));
            if let Some(active) = self.browser.lock().await.take() {
                active.stop().await;
            }
            return Err(browser::PolicyMismatchError {
                setup_command: mismatch.setup_command,
            }
            .into());
        }
        let _ = self.update_status_browser_policy_mismatch(None);
        let mut browser = self.browser.lock().await;
        for attempt in 0..2 {
            if let Some(active) = browser.as_ref()
                && !active.alive().await
            {
                active.stop().await;
                *browser = None;
            }
            if browser.is_none() {
                let clear_ids = self
                    .stale_extension_ids
                    .lock()
                    .map(|mut pending| std::mem::take(&mut *pending))
                    .unwrap_or_default();
                let launched = browser::Browser::launch(
                    &config.data_dir,
                    &self.browser_identity,
                    &config.binary,
                    config.update_port,
                    config.container,
                    attempt > 0,
                    &clear_ids,
                )
                .await;
                if launched.is_err()
                    && !clear_ids.is_empty()
                    && let Ok(mut pending) = self.stale_extension_ids.lock()
                {
                    pending.extend(clear_ids);
                }
                *browser = Some(launched?);
            }
            let active = browser.as_ref().expect("launched");
            // Each separated browser process owns its cold-start deadline
            // (45 s from spawn), including a repair launch. After its first
            // exchange, these 12 + 4 s waits apply only to reconnection.
            // Shared legacy browsers retain their alive-first check and timing.
            let startup_ready = if active.is_context_browser() {
                active
                    .wait_startup(std::time::Duration::from_secs(12))
                    .await
            } else {
                active.ready().await
            };
            if startup_ready {
                return Ok(());
            }
            // A live browser may be reconnecting its native host. Preserve its
            // tabs for another full (at most 4 s) extension retry before repair.
            // Check liveness first: a dead browser is repaired immediately.
            if active.alive().await
                && if active.is_context_browser() {
                    active.wait_startup(std::time::Duration::from_secs(4)).await
                } else {
                    active.wait_ready(std::time::Duration::from_secs(5)).await
                }
            {
                return Ok(());
            }
            active.stop().await;
            *browser = None;
            tracing::warn!("secure_browser_restarting_extension_handshake");
        }
        if let Some(active) = browser.take() {
            active.stop().await;
        }
        tracing::warn!("secure_browser_extension_recovery_failed");
        Err(browser::Failure::ExtensionUnavailable.into())
    }

    async fn file_operation(&self, operation: Operation, parameters: Value) -> Result<Value> {
        self.file_operation_with_roots(operation, parameters, self.config.roots.clone())
            .await
    }

    async fn file_operation_with_roots(
        &self,
        operation: Operation,
        parameters: Value,
        roots: Vec<PathBuf>,
    ) -> Result<Value> {
        if operation == Operation::ReadFile {
            let encoding = parameters["encoding"].as_str().unwrap_or("text").to_owned();
            if !matches!(encoding.as_str(), "text" | "base64") {
                bail!("invalid encoding");
            }
            let mut parameters = parameters;
            parameters["scrub_context"] =
                serde_json::json!(self.redactor.lock().await.max_pattern_bytes());
            let request = FileRequest {
                roots: roots.clone(),
                excluded: self.excluded.clone(),
                operation,
                parameters: parameters.clone(),
            };
            let page = self.execute_file_worker(request).await?;
            let bytes = zeroize::Zeroizing::new(
                STANDARD.decode(
                    page["context"]
                        .as_str()
                        .context("file context unavailable")?,
                )?,
            );
            let skip = page["skip"].as_u64().unwrap_or(0) as usize;
            let count = page["count"].as_u64().unwrap_or(0) as usize;
            let clean = self
                .redactor
                .lock()
                .await
                .redact_window(&bytes, skip, skip + count);
            let content = match encoding.as_str() {
                "base64" => STANDARD.encode(&clean),
                "text" => String::from_utf8_lossy(&clean).into_owned(),
                _ => bail!("invalid encoding"),
            };
            return Ok(
                json!({"content":content,"encoding":encoding,"offset":page["offset"],"size":page["size"],"has_more":page["has_more"]}),
            );
        }
        let request = FileRequest {
            roots,
            excluded: self.excluded.clone(),
            operation,
            parameters,
        };
        self.execute_file_worker(request).await
    }

    async fn execute_file_worker(&self, request: FileRequest) -> Result<Value> {
        let request_id = request
            .parameters
            .get("_machine_request_id")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned();
        let operation = request.operation;
        let failure = |failure: FileFailure| {
            tracing::warn!(
                request_id,
                operation = ?operation,
                reason = failure.reason,
                exit_code = failure.exit_code,
                signal = failure.signal,
                "machine file worker failed"
            );
            anyhow::Error::new(MachineError::File(failure))
        };
        // CLI unit tests and the backend transport library run inside a test
        // harness, not the CLI executable. Production always uses a cancellable
        // child, even when the command user is the supervisor's own user.
        #[cfg(any(test, feature = "node-proxy-test"))]
        if self.identity.uid == unsafe { libc::geteuid() } {
            return tokio::task::spawn_blocking(move || execute_file(request))
                .await
                .map_err(|_| failure(FileFailure::new("worker_exit_nonzero")))?
                .map_err(|error| failure(FileFailure::new(file_error_reason(&error))));
        }
        let mut command = tokio::process::Command::new(
            std::env::current_exe()
                .map_err(|_| failure(FileFailure::new("worker_spawn_failed")))?,
        );
        self.identity
            .prepare_agent(&mut command)
            .map_err(|_| failure(FileFailure::new("worker_spawn_failed")))?;
        command
            .args(["node", "machine-worker"])
            .kill_on_drop(true)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|_| failure(FileFailure::new("worker_spawn_failed")))?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| failure(FileFailure::new("worker_stdin_failed")))?;
        let bytes = zeroize::Zeroizing::new(
            serde_json::to_vec(&request)
                .map_err(|_| failure(FileFailure::new("worker_stdin_failed")))?,
        );
        input
            .write_all(&bytes)
            .await
            .map_err(|_| failure(FileFailure::new("worker_stdin_failed")))?;
        input
            .shutdown()
            .await
            .map_err(|_| failure(FileFailure::new("worker_stdin_failed")))?;
        drop(input);
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| failure(FileFailure::new("worker_output_invalid")))?;
        let (output, status) = collect_file_worker(&mut child, stdout)
            .await
            .map_err(failure)?;
        if let Some(result) = worker_exit_outcome(&output, &status).map_err(failure)? {
            // A successful response proves that execute_file reached its
            // commit and serialized the result. Preserve that result even
            // if teardown returned a non-zero status (for example, a
            // post-write stdout/close failure).
            tracing::warn!(
                request_id,
                operation = ?operation,
                reason = "worker_exit_nonzero_after_result",
                exit_code = status.code(),
                signal = worker_status_failure(&status).signal,
                "machine file worker committed before non-zero exit"
            );
            return Ok(result);
        }
        let response: Value = serde_json::from_slice(&output)
            .map_err(|_| failure(FileFailure::new("worker_output_invalid")))?;
        if response["reason"] == "path_outside_roots" {
            tracing::warn!(
                request_id,
                operation = ?operation,
                reason = "path_outside_roots",
                "machine file worker refused path"
            );
            return Err(MachineError::PathOutsideRoots.into());
        }
        if response.get("error").is_some() {
            let reason =
                worker_reason(response["reason"].as_str()).unwrap_or("worker_output_invalid");
            return Err(failure(FileFailure::new(reason)));
        }
        response
            .get("result")
            .cloned()
            .ok_or_else(|| failure(FileFailure::new("worker_output_invalid")))
    }

    pub async fn shutdown(&self) {
        self.shutdown_with_grace(BROWSER_SHUTDOWN_GRACE).await;
    }

    async fn shutdown_with_grace(&self, browser_grace: std::time::Duration) {
        self.turns.stop(None);
        #[cfg(target_os = "linux")]
        let children = self.context_children().await;
        #[cfg(not(target_os = "linux"))]
        let children: Vec<Arc<Runtime>> = Vec::new();
        for child in &children {
            child.release_local_control_and_drivers().await;
        }
        self.release_local_control_and_drivers().await;
        self.jobs.cancel_all().await;
        // Close all managed browsers concurrently under one shared grace budget
        // so profiles flush cleanly within Docker's default 10-second stop window.
        let deadline = tokio::time::Instant::now() + browser_grace;
        let mut closers = Vec::with_capacity(children.len() + 1);
        for child in &children {
            closers.push(child.close_local_browsers(deadline));
        }
        closers.push(self.close_local_browsers(deadline));
        futures::future::join_all(closers).await;
    }

    async fn contexts_busy(&self) -> bool {
        #[cfg(target_os = "linux")]
        for child in self.context_children().await {
            if child.owner_in_control()
                || child.desktop.session.lock().await.is_some()
                || child.dev_desktop.session.lock().await.is_some()
            {
                return true;
            }
        }
        false
    }

    async fn release_owner_control(&self) {
        for (desktop, control) in [
            (&self.desktop, &self.owner_control),
            (&self.dev_desktop, &self.dev_owner_control),
        ] {
            let text = {
                let mut session = desktop.session.lock().await;
                session
                    .take()
                    .map(|mut active| std::mem::take(&mut active.owner_text))
            };
            // Advance to an even epoch so owner_in_control() becomes false and
            // any active owner input or drag observing this watch cancels.
            control.send_modify(|epoch| *epoch = ((*epoch >> 1) + 1) * 2);
            drop(text);
        }
    }

    async fn release_local_control_and_drivers(&self) {
        self.release_owner_control().await;
        if let Some(task) = self.dev_desktop.capture.get() {
            task.abort();
        }
        if let Some((_, task)) = self.dev_desktop.input_queue.get() {
            task.abort();
        }
        if let Some(task) = self.desktop.capture.get() {
            task.abort();
        }
        if let Some((_, task)) = self.desktop.input_queue.get() {
            task.abort();
        }
        if let Some(driver) = &self.driver {
            driver.stop().await;
        }
        if let Some(driver) = &self.owner_driver {
            driver.stop().await;
        }
    }

    async fn close_local_browsers(&self, deadline: tokio::time::Instant) {
        let close_secure = async {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let browser = match tokio::time::timeout(remaining, self.browser.lock()).await {
                Ok(mut guard) => guard.take(),
                Err(_) => {
                    tracing::warn!("secure browser lock contended during shutdown");
                    None
                }
            };
            if let Some(browser) = browser {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                browser.shutdown_gracefully(remaining).await;
            }
        };
        let close_dev = async {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            let dev_browser = match tokio::time::timeout(remaining, self.dev_browser.lock()).await {
                Ok(mut guard) => guard.take(),
                Err(_) => {
                    tracing::warn!("developer browser lock contended during shutdown");
                    None
                }
            };
            if let Some(mut dev_browser) = dev_browser {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                dev_browser.shutdown_gracefully(remaining).await;
            }
        };
        tokio::join!(close_secure, close_dev);
    }
}

/// Shared graceful-exit budget across all managed browsers during node shutdown.
/// Together with the 2-second job cancellation grace, worst-case machine
/// shutdown fits comfortably inside Docker's default 10-second stop timeout.
const BROWSER_SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

fn computer_ready(
    tools: &[String],
    permissions: Option<&nyxid_machine::ComputerPermissions>,
) -> bool {
    !tools.is_empty()
        && permissions
            .is_none_or(|p| p.screen_recording == Some(true) && p.accessibility == Some(true))
}

fn scrub_value(value: &mut Value, redactor: &Redactor) {
    match value {
        Value::String(text) => *text = redactor.redact(text),
        Value::Array(values) => values.iter_mut().for_each(|v| scrub_value(v, redactor)),
        Value::Object(values) => values.values_mut().for_each(|v| scrub_value(v, redactor)),
        _ => {}
    }
}

fn string<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value[key].as_str().context("missing string argument")
}

const EXTERNAL_FILE_WRITE_BYTES: usize = 1024 * 1024;

fn enforce_external_write_limit(parameters: &Value) -> Result<()> {
    let content = string(parameters, "content")?;
    let limit = EXTERNAL_FILE_WRITE_BYTES;
    if parameters["encoding"] == "base64" {
        anyhow::ensure!(
            content.len() <= limit.div_ceil(3) * 4 + 4,
            "external file write exceeds 1 MiB; write bounded chunks"
        );
        anyhow::ensure!(
            STANDARD.decode(content)?.len() <= limit,
            "external file write exceeds 1 MiB; write bounded chunks"
        );
    } else {
        anyhow::ensure!(
            content.len() <= limit,
            "external file write exceeds 1 MiB; write bounded chunks"
        );
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct FileRequest {
    roots: Vec<PathBuf>,
    excluded: Vec<PathBuf>,
    operation: Operation,
    parameters: Value,
}

#[derive(Debug, Clone)]
struct FileFailure {
    reason: &'static str,
    exit_code: Option<i32>,
    signal: Option<i32>,
}

impl FileFailure {
    fn new(reason: &'static str) -> Self {
        Self {
            reason,
            exit_code: None,
            signal: None,
        }
    }
}

fn file_error_reason(error: &anyhow::Error) -> &'static str {
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| matches!(io.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)))
    }) {
        return "disk_full";
    }
    if error
        .downcast_ref::<MachineError>()
        .is_some_and(|error| matches!(error, MachineError::PathOutsideRoots))
    {
        return "path_outside_roots";
    }
    if error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists)
    }) || error.to_string() == "file already exists"
    {
        return "file_exists";
    }
    match error.to_string().as_str() {
        "sha256 mismatch" | "file transfer checksum mismatch" => "sha256_mismatch",
        "file transfer length mismatch" => "length_mismatch",
        _ => "operation_refused",
    }
}

fn worker_reason(value: Option<&str>) -> Option<&'static str> {
    match value {
        Some("disk_full") => Some("disk_full"),
        Some("path_outside_roots") => Some("path_outside_roots"),
        Some("file_exists") => Some("file_exists"),
        Some("sha256_mismatch") => Some("sha256_mismatch"),
        Some("length_mismatch") => Some("length_mismatch"),
        Some("operation_refused") => Some("operation_refused"),
        Some("worker_output_invalid") => Some("worker_output_invalid"),
        Some("worker_timeout") => Some("worker_timeout"),
        _ => None,
    }
}

/// One deadline for reading and reaping. A broken/partial reply cannot prove
/// that a changing operation did not commit: callers must observe before retry.
async fn collect_file_worker(
    child: &mut tokio::process::Child,
    stdout: impl tokio::io::AsyncRead + Unpin,
) -> std::result::Result<(zeroize::Zeroizing<Vec<u8>>, std::process::ExitStatus), FileFailure> {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        let mut output = zeroize::Zeroizing::new(Vec::new());
        stdout
            .take(256 * 1024 + 1)
            .read_to_end(&mut output)
            .await
            .map_err(|_| FileFailure::new("worker_output_invalid"))?;
        if output.len() > 256 * 1024 {
            return Err(FileFailure::new("worker_output_invalid"));
        }
        let status = child
            .wait()
            .await
            .map_err(|_| FileFailure::new("worker_wait_failed"))?;
        Ok((output, status))
    })
    .await
    .map_err(|_| FileFailure::new("worker_timeout"))?
}

fn worker_status_failure(status: &std::process::ExitStatus) -> FileFailure {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(status);
    #[cfg(not(unix))]
    let signal = None;
    FileFailure {
        reason: "worker_exit_nonzero",
        exit_code: status.code(),
        signal,
    }
}

fn committed_worker_result(output: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(output)
        .ok()
        .and_then(|response| {
            (response.as_object()?.len() == 1)
                .then(|| response.get("result").cloned())
                .flatten()
        })
}

fn worker_exit_outcome(
    output: &[u8],
    status: &std::process::ExitStatus,
) -> std::result::Result<Option<Value>, FileFailure> {
    if status.success() {
        return Ok(None);
    }
    committed_worker_result(output)
        .map(Some)
        .ok_or_else(|| worker_status_failure(status))
}

fn execute_file(request: FileRequest) -> Result<Value> {
    let roots = files::Roots::new(&request.roots, &request.excluded)?;
    let p = &request.parameters;
    let path = string(p, "path")?;
    match request.operation {
        Operation::ListFiles => roots.list(
            path,
            p["depth"].as_u64().unwrap_or(0) as usize,
            p["offset"].as_u64().unwrap_or(0) as usize,
            p["glob"].as_str(),
        ),
        Operation::ReadFile => roots.read_context(
            path,
            p["offset"].as_u64().unwrap_or(0),
            p["limit"].as_u64().unwrap_or(4096) as usize,
            p["scrub_context"].as_u64().unwrap_or(0) as usize,
            p["encoding"].as_str().unwrap_or("text"),
        ),
        Operation::WriteFile => {
            let content = string(p, "content")?;
            if content.len() > 8 * 1024 * 1024 {
                bail!("file transfer size limit exceeded");
            }
            let bytes = if p["encoding"].as_str() == Some("base64") {
                STANDARD.decode(content)?
            } else {
                content.as_bytes().to_vec()
            };
            let hash = roots.write(
                path,
                &bytes,
                p["mode"].as_str().unwrap_or("create"),
                p["expected_sha256"].as_str(),
            )?;
            Ok(json!({"sha256":hash,"bytes":bytes.len()}))
        }
        Operation::EditFile => Ok(
            json!({"sha256":roots.edit(path,string(p,"old_string")?,string(p,"new_string")?,p["replace_all"].as_bool().unwrap_or(false),p["expected_sha256"].as_str())?}),
        ),
        _ => bail!("invalid file worker operation"),
    }
}

pub async fn worker() -> Result<()> {
    let mut bytes = zeroize::Zeroizing::new(Vec::new());
    tokio::io::stdin()
        .take(9 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > 9 * 1024 * 1024 {
        bail!("file worker request limit exceeded");
    }
    let result = match execute_file(serde_json::from_slice(&bytes)?) {
        Ok(value) => json!({"result":value}),
        Err(error) => {
            let reason = file_error_reason(&error);
            json!({"error":"operation_refused","reason":reason})
        }
    };
    // This dedicated child already performs synchronous file operations. Finish
    // its bounded reply with an explicit write and flush so an EPIPE or other
    // output failure reaches the supervisor as a non-zero worker exit.
    use std::io::Write;
    let output = zeroize::Zeroizing::new(serde_json::to_vec(&result)?);
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(&output)?;
    stdout.flush()?;
    Ok(())
}

#[cfg(test)]
mod file_worker_tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    #[test]
    fn committed_write_survives_nonzero_worker_teardown() {
        let root = tempfile::tempdir().unwrap();
        let roots = files::Roots::new(&[root.path().to_owned()], &[]).unwrap();
        let hash = roots
            .write("private.txt", b"committed", "create", None)
            .unwrap();
        let output = serde_json::to_vec(&json!({
            "result": {"sha256": hash, "bytes": 9}
        }))
        .unwrap();
        let status = std::process::ExitStatus::from_raw(17 << 8);
        let result = worker_exit_outcome(&output, &status).unwrap().unwrap();
        assert_eq!(result["bytes"], 9);
        assert_eq!(
            std::fs::read(root.path().join("private.txt")).unwrap(),
            b"committed"
        );
    }

    #[test]
    fn nonzero_worker_without_result_has_fixed_status_reason() {
        let status = std::process::ExitStatus::from_raw(23 << 8);
        let failure = worker_exit_outcome(b"", &status).unwrap_err();
        assert_eq!(failure.reason, "worker_exit_nonzero");
        assert_eq!(failure.exit_code, Some(23));
        assert_eq!(failure.signal, None);
    }
}

#[cfg(test)]
mod readiness_tests {
    use super::*;

    #[tokio::test]
    async fn developer_identity_retries_shared_lookup_but_never_replaces_context_identity() {
        let root = tempfile::tempdir().unwrap();
        let mut runtime = Runtime::new(
            &Config {
                roots: vec![root.path().into()],
                ..Default::default()
            },
            "node",
            &root.path().join("node"),
        )
        .unwrap();
        let runtime = Arc::get_mut(&mut runtime).unwrap();
        let expected = runtime.dev_identity.take().unwrap();
        let resolved = runtime.developer_identity().unwrap();
        assert_eq!(resolved.uid, expected.uid);
        assert!(matches!(resolved, std::borrow::Cow::Owned(_)));
        drop(resolved);
        runtime.config.dev_browser_user = Some("nyxid-no-such-developer-user".into());
        assert!(
            runtime
                .developer_identity()
                .err()
                .unwrap()
                .is::<dev_browser::Failure>()
        );
        runtime.dev_identity = Some(expected.clone());
        assert!(matches!(
            runtime.developer_identity().unwrap(),
            std::borrow::Cow::Borrowed(_)
        ));
        runtime.dev_identity = None;
        runtime.config.dev_browser_user = None;
        runtime.browser_identity.desktop = Some(process::DesktopEnvironment {
            display: ":123".into(),
            authority: root.path().join("authority"),
            bus: "private".into(),
            runtime: root.path().into(),
        });
        assert!(
            runtime
                .developer_identity()
                .err()
                .unwrap()
                .is::<dev_browser::Failure>()
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn context_shared_developer_user_created_after_daemon_start_is_resolved() {
        if unsafe { libc::geteuid() } != 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let user = format!(
            "nyxlate{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        );
        let runtime = Runtime::new(
            &Config {
                roots: vec![root.path().into()],
                dev_browser_user: Some(user.clone()),
                ..Default::default()
            },
            "node",
            &root.path().join("node"),
        )
        .unwrap();
        assert!(runtime.dev_identity.is_none());
        assert!(runtime.developer_identity().is_err());
        assert!(
            std::process::Command::new("useradd")
                .args([
                    "--system",
                    "--user-group",
                    "--no-create-home",
                    "--no-log-init",
                    &user
                ])
                .status()
                .unwrap()
                .success()
        );
        struct RemoveUser(String);
        impl Drop for RemoveUser {
            fn drop(&mut self) {
                let _ = std::process::Command::new("userdel").arg(&self.0).status();
            }
        }
        let _cleanup = RemoveUser(user.clone());
        let resolved = runtime.developer_identity().unwrap();
        assert_eq!(resolved.name, user);
        assert_ne!(resolved.uid, 0);
        assert!(matches!(resolved, std::borrow::Cow::Owned(_)));
        assert!(
            runtime.dev_identity.is_none(),
            "no daemon restart or cached identity was needed"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn new_context_ignores_legacy_control_history_but_fences_its_own_takeover() {
        let root = tempfile::tempdir().unwrap();
        let config = Config {
            roots: vec![root.path().into()],
            ..Default::default()
        };
        let runtime = Runtime::new(&config, "node", &root.path().join("node")).unwrap();
        runtime.owner_control.send_replace(4);
        let context = uuid::Uuid::new_v4().to_string();
        let parameters = json!({"_signed_authority":{"mode":"separated","context_id":context}});
        let revision = runtime
            .control_revision(Operation::ReadFile, &parameters)
            .await;
        assert_eq!(revision, 0);
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        // A preparation refusal must also retain its real error code.
        runtime
            .send_result(
                &sender,
                "request",
                Operation::ReadFile,
                revision,
                &parameters,
                json!({"error":{"code":12419}}),
            )
            .await;
        let crate::node::ws_client::NodeWsMessage::Text(message) = receiver.recv().await.unwrap()
        else {
            panic!("result")
        };
        assert_eq!(
            serde_json::from_str::<Value>(&message).unwrap()["result"]["error"]["code"],
            12419
        );
        let child = Runtime::new(&config, "node", &root.path().join("child")).unwrap();
        runtime
            .contexts
            .lock()
            .await
            .runtimes
            .insert(context.clone(), child.clone());
        runtime.owner_control.send_replace(7);
        let shared = json!({"_signed_authority":{"mode":"shared_legacy","context_id":context}});
        assert_eq!(
            runtime.control_revision(Operation::ReadFile, &shared).await,
            7 << 32
        );
        let untrusted = json!({"context_id":context});
        assert_eq!(
            runtime
                .control_revision(Operation::ReadFile, &untrusted)
                .await,
            7 << 32
        );
        assert_eq!(
            runtime
                .control_revision(Operation::DesktopOpen, &untrusted)
                .await,
            0
        );
        for takeover in [false, true] {
            if takeover {
                child.owner_control.send_replace(1);
            }
            runtime
                .send_result(
                    &sender,
                    "request",
                    Operation::ReadFile,
                    revision,
                    &parameters,
                    json!({"content":"context result"}),
                )
                .await;
            let crate::node::ws_client::NodeWsMessage::Text(message) =
                receiver.recv().await.unwrap()
            else {
                panic!("result")
            };
            let result: Value = serde_json::from_str(&message).unwrap();
            if takeover {
                assert_eq!(result["result"]["error"]["code"], 12408);
                assert!(!message.contains("context result"));
            } else {
                assert_eq!(result["result"]["content"], "context result");
            }
        }
    }

    #[tokio::test]
    async fn queued_agent_results_are_fenced_at_enqueue_after_takeover() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(
            &Config {
                roots: vec![root.path().into()],
                ..Default::default()
            },
            &uuid::Uuid::new_v4().to_string(),
            &root.path().join("node"),
        )
        .unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
        sender
            .send(crate::node::ws_client::NodeWsMessage::Text(
                "occupied".into(),
            ))
            .await
            .unwrap();
        let active = runtime.clone();
        let result = tokio::spawn(async move {
            active
                .send_result(
                    &sender,
                    "request",
                    Operation::ReadFile,
                    0,
                    &json!({}),
                    json!({"content":"late result"}),
                )
                .await;
        });
        tokio::task::yield_now().await;
        runtime.owner_control.send_replace(3);
        receiver.recv().await.unwrap();
        result.await.unwrap();
        let crate::node::ws_client::NodeWsMessage::Text(message) = receiver.recv().await.unwrap()
        else {
            panic!("expected result");
        };
        let value: Value = serde_json::from_str(&message).unwrap();
        assert_eq!(value["result"]["error"]["code"], 12408);
        assert!(!message.contains("late result"));
    }

    #[test]
    fn runtime_errors_use_types_never_incidental_words() {
        for message in [
            "cua in a filename",
            "managed browser data",
            "owner_in_control",
            "job_not_found",
        ] {
            assert_eq!(
                MachineError::from(anyhow::anyhow!(message.to_owned()))
                    .public()
                    .0,
                12407
            );
        }
        assert_eq!(
            MachineError::from(
                anyhow::anyhow!("private diagnostic").context(MachineError::Computer)
            )
            .public()
            .0,
            12406
        );
    }

    #[tokio::test]
    async fn automatic_update_waits_for_owner_control_and_inflight_operations() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(
            &Config {
                shell: true,
                allow_root: true,
                roots: vec![root.path().into()],
                ..Default::default()
            },
            "node",
            root.path(),
        )
        .unwrap();
        std::fs::create_dir_all(&runtime.update_directory).unwrap();
        std::fs::set_permissions(
            &runtime.update_directory,
            std::fs::Permissions::from_mode(0o700),
        )
        .unwrap();
        std::fs::write(runtime.update_directory.join("heartbeat"), []).unwrap();
        let params = json!({"version":"99.0.0","automatic":true});
        runtime.owner_control.send_replace(1);
        assert_eq!(
            runtime
                .execute(Operation::Upgrade, params.clone())
                .await
                .unwrap()["reason"],
            "machine_busy"
        );
        runtime.owner_control.send_replace(2);
        let operation = runtime.operation_admission.read().await;
        assert_eq!(
            runtime
                .execute(Operation::Upgrade, params.clone())
                .await
                .unwrap()["reason"],
            "machine_busy"
        );
        assert!(!runtime.update_directory.join("request").exists());
        drop(operation);
        assert_eq!(
            runtime.execute(Operation::Upgrade, params).await.unwrap()["accepted"],
            true
        );
        assert_eq!(
            std::fs::read(runtime.update_directory.join("request")).unwrap(),
            b"99.0.0"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn takeover_cancels_a_thirty_second_cua_action_and_discards_its_result() {
        use std::{
            os::unix::fs::PermissionsExt,
            time::{Duration, Instant},
        };
        let root = tempfile::tempdir().unwrap();
        let driver = root.path().join("driver");
        let marker = root.path().join("started");
        std::fs::write(
            &driver,
            r#"#!/usr/bin/env python3
import sys,json,time,os
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r:continue
 if r['method']=='tools/list':result={'tools':[{'name':'click'}]}
 elif r['method']=='tools/call':
  open(r['params']['arguments']['marker'],'w').write(str(os.getpid()))
  time.sleep(30)
  result={'content':[{'type':'text','text':'late agent result'}]}
 else:result={}
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':result}),flush=True)
"#,
        )
        .unwrap();
        std::fs::set_permissions(&driver, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut runtime = Runtime::new(
            &Config {
                computer: true,
                allow_root: true,
                cua_driver: Some(driver),
                roots: vec![root.path().into()],
                ..Default::default()
            },
            "node",
            &root.path().join("config"),
        )
        .unwrap();
        Arc::get_mut(&mut runtime)
            .unwrap()
            .driver
            .as_mut()
            .unwrap()
            .without_capture_for_test();
        let id = uuid::Uuid::new_v4().to_string();
        runtime
            .execute(Operation::DesktopOpen, json!({"session_id":id}))
            .await
            .unwrap();
        let task_runtime = runtime.clone();
        let marker_arg = marker.clone();
        let action = tokio::spawn(async move {
            task_runtime
                .execute(
                    Operation::Computer,
                    json!({"tool":"click","arguments":{"marker":marker_arg}}),
                )
                .await
        });
        let pid = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(pid) = std::fs::read_to_string(&marker)
                    .and_then(|contents| contents.parse::<i32>().map_err(std::io::Error::other))
                {
                    break pid;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let start = Instant::now();
        runtime
            .execute(
                Operation::DesktopControl,
                json!({"session_id":id,"viewer_id":"owner","owner":true,"revision":1}),
            )
            .await
            .unwrap();
        let elapsed = start.elapsed();
        let takeover_budget = Duration::from_millis(
            if std::env::var("NYXID_MACHINE_STRICT_BENCHMARK").as_deref() == Ok("1") {
                150
            } else {
                2000
            },
        );
        assert!(elapsed <= takeover_budget, "takeover: {elapsed:?}");
        assert!(matches!(
            tokio::time::timeout(takeover_budget, action)
                .await
                .unwrap()
                .unwrap(),
            Err(MachineError::OwnerInControl)
        ));

        tokio::time::timeout(Duration::from_secs(5), async {
            while unsafe { libc::kill(pid, 0) } == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        runtime.shutdown().await;
        println!(
            "takeover while cua sleeps 30 s: {:.3} ms",
            elapsed.as_secs_f64() * 1000.
        );
    }

    #[test]
    fn computer_requires_advertised_tools_and_both_known_macos_permissions() {
        let tools = vec!["get_desktop_state".into()];
        assert!(computer_ready(&tools, None));
        assert!(!computer_ready(&[], None));
        for screen_recording in [None, Some(false), Some(true)] {
            for accessibility in [None, Some(false), Some(true)] {
                assert_eq!(
                    computer_ready(
                        &tools,
                        Some(&nyxid_machine::ComputerPermissions {
                            screen_recording,
                            accessibility,
                        })
                    ),
                    screen_recording == Some(true) && accessibility == Some(true)
                );
            }
        }
    }

    #[tokio::test]
    async fn saved_login_without_managed_browser_returns_specific_error_without_value() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(
            &Config {
                computer: true,
                allow_root: true,
                roots: vec![root.path().into()],
                ..Default::default()
            },
            "node",
            &root.path().join("identity"),
        )
        .unwrap();
        let mut request = Request {
            version: 1,
            authority: None,
            external_authority: None,
            request_id: uuid::Uuid::new_v4().to_string(),
            node_id: "node".into(),
            operation: Operation::FillLogin,
            parameters: json!({"value":"must-not-escape","field":"password","allowed_origins":["https://example.test"]}),
            timestamp: chrono::Utc::now().timestamp(),
            nonce: uuid::Uuid::new_v4().to_string(),
            signature: String::new(),
        };
        request.signature = nyxid_machine::signing::sign(&request, &[7; 32]);
        let result = runtime.handle(request, &[7; 32]).await;
        assert_eq!(result["error"]["code"], 12413);
        assert!(!result.to_string().contains("must-not-escape"));

        let result = runtime
            .execute(
                Operation::FillLogin,
                json!({"browser":"dev","value":"must-not-escape","field":"password"}),
            )
            .await
            .unwrap_err();
        assert_eq!(result.public().0, 12413);
        assert!(result.public().1.contains("browser=secure"));
        assert!(!result.to_string().contains("must-not-escape"));
    }
}

#[cfg(test)]
mod authority_runtime_tests {
    use super::*;
    fn signed(
        runtime: &Runtime,
        operation: Operation,
        parameters: Value,
        authority: Option<nyxid_machine::authority::Authority>,
    ) -> Request {
        let mut request = Request {
            version: if authority.is_some() { 2 } else { 1 },
            authority: authority.map(Box::new),
            external_authority: None,
            request_id: uuid::Uuid::new_v4().to_string(),
            node_id: runtime.node_id.clone(),
            operation,
            parameters,
            timestamp: chrono::Utc::now().timestamp(),
            nonce: uuid::Uuid::new_v4().to_string(),
            signature: String::new(),
        };
        request.signature = nyxid_machine::signing::sign(&request, b"authority test");
        request
    }
    #[tokio::test]
    async fn secure_browser_screenshot_returns_retry_guidance_before_browser_startup() {
        let root = tempfile::tempdir().unwrap();
        let runtime = Runtime::new(
            &Config {
                browser: Some(true),
                allow_root: true,
                roots: vec![root.path().into()],
                ..Default::default()
            },
            "node",
            &root.path().join("identity"),
        )
        .unwrap();
        for parameters in [
            json!({"action":"screenshot"}),
            json!({"browser":"secure","action":"screenshot"}),
        ] {
            let request = signed(&runtime, Operation::Browser, parameters, None);
            let result = runtime.handle(request, b"authority test").await;
            assert_eq!(result["error"]["code"], 12424, "{result}");
            let message = result["error"]["message"].as_str().unwrap();
            for hint in [
                "passwords",
                "private account data",
                "nyx__machine_browser",
                "browser=dev",
                "action=navigate",
                "action=screenshot",
                "tab_id",
                "no saved logins",
                "nyx__machine_computer",
            ] {
                assert!(message.contains(hint), "missing {hint} in {message}");
            }
            assert!(result.get("content").is_none());
        }
    }

    async fn fixture() -> (
        tempfile::TempDir,
        Arc<Runtime>,
        nyxid_machine::authority::Authority,
        tokio::sync::mpsc::Receiver<crate::node::ws_client::NodeWsMessage>,
    ) {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("node");
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&config).unwrap();
        std::fs::create_dir(&workspace).unwrap();
        let runtime = Runtime::new(
            &Config {
                shell: true,
                files: true,
                allow_root: true,
                roots: vec![workspace],
                ..Default::default()
            },
            &uuid::Uuid::new_v4().to_string(),
            &config,
        )
        .unwrap();
        let (sender, receiver) = tokio::sync::mpsc::channel(100);
        runtime.connect(sender, b"authority test").await.unwrap();
        let id = || uuid::Uuid::new_v4().to_string();
        let a = nyxid_machine::authority::Authority {
            require_v2: true,
            context_id: id(),
            generation: 1,
            mode: "shared_legacy".into(),
            agent_id: id(),
            owner_id: id(),
            actor_id: id(),
            group_id: None,
            runtime_id: runtime.runtime_id.clone(),
            conversation_id: format!("nyxa-{}", uuid::Uuid::new_v4().simple()),
            turn_id: id(),
            lease_id: id(),
            revision: 1,
            expires_at_ms: chrono::Utc::now().timestamp_millis() + 9_000,
            capabilities: nyxid_machine::authority::Capabilities {
                shell: true,
                files: true,
                ..Default::default()
            },
        };
        (root, runtime, a, receiver)
    }
    #[tokio::test]
    async fn issue_1844_signed_browserless_skew_restart_keeps_fences_and_no_duplicate_effects() {
        let (root, runtime, mut a, _receiver) = fixture().await;
        assert!(!runtime.config.browser_enabled());
        let marker = root.path().join("workspace/once");
        a.expires_at_ms =
            chrono::Utc::now().timestamp_millis() + nyxid_machine::authority::LEASE_MS + 3_000;
        assert!(
            !a.valid(&runtime.runtime_id, chrono::Utc::now().timestamp_millis()),
            "reproduces the old skew rejection"
        );
        let job = uuid::Uuid::new_v4().to_string();
        let mut parameters = exec(&a, &job, false);
        parameters["command"] = json!("printf x >> once; printf done");
        let mut request = signed(&runtime, Operation::Exec, parameters, Some(a.clone()));
        request.timestamp += 3;
        request.signature = nyxid_machine::signing::sign(&request, b"authority test");
        let result = runtime.handle(request.clone(), b"authority test").await;
        assert!(result.get("error").is_none(), "{result}");
        assert_eq!(std::fs::read(&marker).unwrap(), b"x");
        let duplicate = runtime.handle(request, b"authority test").await;
        assert!(duplicate.get("error").is_none(), "{duplicate}");
        assert_eq!(
            std::fs::read(&marker).unwrap(),
            b"x",
            "no repeated side effect"
        );
        let mut revoke = a.clone();
        revoke.revision = 2;
        let mut request = signed(
            &runtime,
            Operation::AuthorityRevoke,
            json!({}),
            Some(revoke),
        );
        request.timestamp += 3;
        request.signature = nyxid_machine::signing::sign(&request, b"authority test");
        assert_eq!(
            runtime.handle(request, b"authority test").await["accepted"],
            true
        );
        runtime.shutdown().await;
        let restarted =
            Runtime::new(&runtime.config, &runtime.node_id, &root.path().join("node")).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(100);
        restarted.connect(tx, b"authority test").await.unwrap();
        assert_ne!(restarted.runtime_id, a.runtime_id);
        a.expires_at_ms = chrono::Utc::now().timestamp_millis() + 30_000;
        let old = signed(
            &restarted,
            Operation::AuthorityRenew,
            json!({}),
            Some(a.clone()),
        );
        let stale_runtime = restarted.handle(old, b"authority test").await;
        assert_eq!(stale_runtime["error"]["code"], 12421);
        assert_eq!(
            stale_runtime["error"]["reason"],
            "authority_runtime_mismatch"
        );
        a.runtime_id = restarted.runtime_id.clone();
        a.expires_at_ms = chrono::Utc::now().timestamp_millis() + 30_000;
        a.lease_id = uuid::Uuid::new_v4().to_string();
        let denied = signed(
            &restarted,
            Operation::ReadFile,
            json!({"path":marker,"conversation_id":a.conversation_id,"turn_id":a.turn_id}),
            Some(a.clone()),
        );
        assert_eq!(
            restarted.handle(denied, b"authority test").await["error"]["reason"],
            "authority_revision_stale"
        );
        a.revision = 2;
        a.lease_id = uuid::Uuid::new_v4().to_string();
        let fresh = signed(
            &restarted,
            Operation::ReadFile,
            json!({"path":marker,"conversation_id":a.conversation_id,"turn_id":a.turn_id}),
            Some(a.clone()),
        );
        let result = restarted.handle(fresh, b"authority test").await;
        assert!(result.get("error").is_none(), "{result}");
        // A new command uses a fresh job and lease; restarting never renews
        // the old command or retries its side effects.
        a.lease_id = uuid::Uuid::new_v4().to_string();
        let mut parameters = exec(&a, &uuid::Uuid::new_v4().to_string(), false);
        parameters["command"] = json!("printf recovered");
        let result = restarted
            .handle(
                signed(&restarted, Operation::Exec, parameters, Some(a)),
                b"authority test",
            )
            .await;
        assert!(result.get("error").is_none(), "{result}");
        assert_eq!(std::fs::read(marker).unwrap(), b"x");
        restarted.shutdown().await;
    }

    fn exec(a: &nyxid_machine::authority::Authority, job: &str, background: bool) -> Value {
        json!({"conversation_id":a.conversation_id,"turn_id":a.turn_id,"runtime_id":a.runtime_id,"job_id":job,"command":"sleep 30","background":background})
    }

    #[tokio::test]
    async fn current_profile_advertises_owner_paste_chunks() {
        let (_root, runtime, _authority, _receiver) = fixture().await;
        assert!(runtime.profile().await.owner_paste_chunks);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn shared_legacy_exec_runs_with_unknown_custody_and_a_false_claim() {
        let (root, runtime, authority, _receiver) = fixture().await;
        assert!(!runtime.custody.status().all_denied());
        assert!(!runtime.profile().await.commands_isolated.unwrap());
        let mut parameters = exec(&authority, &uuid::Uuid::new_v4().to_string(), false);
        parameters["command"] = json!("printf custody-shared-legacy > custody-result");
        let result = runtime
            .handle(
                signed(&runtime, Operation::Exec, parameters, Some(authority)),
                b"authority test",
            )
            .await;
        assert!(result.get("error").is_none(), "{result}");
        assert_eq!(
            std::fs::read(root.path().join("workspace/custody-result")).unwrap(),
            b"custody-shared-legacy"
        );
        runtime.shutdown().await;
    }

    // Exercise the platform-independent custody gate on every host. Production
    // separated context construction remains Linux-only.
    fn unverified_separated_fixture() -> (
        tempfile::TempDir,
        Arc<Runtime>,
        nyxid_machine::authority::Authority,
    ) {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("node");
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&directory).unwrap();
        std::fs::create_dir(&workspace).unwrap();
        let mut runtime = Runtime::new(
            &Config {
                shell: true,
                files: true,
                browser: Some(true),
                computer: true,
                allow_root: true,
                roots: vec![workspace],
                ..Default::default()
            },
            &uuid::Uuid::new_v4().to_string(),
            &directory,
        )
        .unwrap();
        let id = || uuid::Uuid::new_v4().to_string();
        let authority = nyxid_machine::authority::Authority {
            require_v2: true,
            context_id: id(),
            generation: 1,
            mode: "separated".into(),
            agent_id: id(),
            owner_id: id(),
            actor_id: id(),
            group_id: None,
            runtime_id: runtime.runtime_id.clone(),
            conversation_id: format!("nyxa-{}", uuid::Uuid::new_v4().simple()),
            turn_id: id(),
            lease_id: id(),
            revision: 1,
            expires_at_ms: chrono::Utc::now().timestamp_millis() + 9_000,
            capabilities: nyxid_machine::authority::Capabilities {
                shell: true,
                files: true,
                ..Default::default()
            },
        };
        Arc::get_mut(&mut runtime).unwrap().context_binding = Some(authority.clone());
        assert!(!runtime.custody.status().all_denied());
        (root, runtime, authority)
    }

    #[tokio::test]
    async fn separated_context_refuses_unknown_custody_before_any_job_effect() {
        let (root, runtime, _) = unverified_separated_fixture();
        for operation in [
            Operation::Exec,
            Operation::ReadFile,
            Operation::WriteFile,
            Operation::EditFile,
            Operation::Computer,
            Operation::Browser,
            Operation::DesktopOpen,
            Operation::DesktopInput,
        ] {
            let error = runtime
                .execute_inner(operation, json!({"command":"touch must-not-exist"}))
                .await
                .unwrap_err();
            assert_eq!(
                error.to_string(),
                "node_custody_unverified",
                "{operation:?}"
            );
            assert_eq!(MachineError::from(error).public().0, 12419);
        }
        assert!(!root.path().join("workspace/must-not-exist").exists());
        assert!(runtime.desktop.session.lock().await.is_none());
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn separated_context_waits_for_in_flight_custody_probe_on_write_and_job_status() {
        let (root, runtime, authority) = unverified_separated_fixture();
        // Start a real job and cancel it so we can query Operation::Job right after cancel,
        // matching issue #3403's exact write + post-cancel job status flow.
        let job_id = uuid::Uuid::new_v4().to_string();
        runtime
            .jobs
            .start(
                serde_json::from_value(exec(&authority, &job_id, true)).unwrap(),
                &runtime.identity,
                &runtime.roots,
                &Default::default(),
            )
            .await
            .unwrap();
        let cancelled = runtime
            .execute_inner(Operation::JobCancel, json!({"job_id": job_id}))
            .await
            .unwrap();
        assert!(cancelled.get("error").is_none(), "{cancelled}");

        // Hold an initial custody probe in flight (simulating restart / probe in flight).
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        runtime
            .custody
            .install_test_probe_gate(true, None, started.clone(), release.clone());
        let probe_runtime = runtime.clone();
        let probe = tokio::spawn(async move {
            probe_runtime.refresh_custody().await;
        });
        started.notified().await;
        assert!(runtime.custody.in_flight());

        // Dispatch WriteFile and Job status concurrently while custody probe is in flight.
        let write_rt = runtime.clone();
        let write_task = tokio::spawn(async move {
            write_rt
                .execute_inner(
                    Operation::WriteFile,
                    json!({
                        "path": "handoff.txt",
                        "content": "delivered",
                        "mode": "create",
                    }),
                )
                .await
        });
        let status_rt = runtime.clone();
        let job_for_status = job_id.clone();
        let status_task = tokio::spawn(async move {
            status_rt
                .execute_inner(
                    Operation::Job,
                    json!({"job_id": job_for_status, "wait_secs": 5}),
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
        release.notify_one();
        probe.await.unwrap();

        let written = write_task.await.unwrap().unwrap();
        assert!(written.get("error").is_none(), "{written}");
        assert_eq!(
            std::fs::read(root.path().join("workspace/handoff.txt")).unwrap(),
            b"delivered"
        );
        let status = status_task.await.unwrap().unwrap();
        assert_eq!(status["status"], "finished", "{status}");

        // Now verify a real custody failure returns 12419 with structured check & role diagnostics
        // without leaking any secret path.
        let diag = crate::node::custody::Diagnostic {
            check: crate::node::custody::FailureKind::FileAccessible,
            role: Some(crate::node::custody::Role::Command),
        };
        runtime.custody.seed_status_for_test(
            crate::node::custody::Status {
                command: crate::node::custody::Observation::Accessible,
                browser: crate::node::custody::Observation::Denied,
                developer: crate::node::custody::Observation::Denied,
            },
            Some(diag),
        );
        let error = runtime
            .execute_inner(Operation::Job, json!({"job_id": job_id}))
            .await
            .unwrap_err();
        let machine_error = MachineError::from(error);
        let payload = match machine_error {
            MachineError::Custody(found) => MachineError::custody_error_json(found),
            other => panic!("expected custody error, got {other:?}"),
        };
        assert_eq!(payload["error"]["code"], 12419);
        assert_eq!(payload["error"]["reason"], "node_custody_unverified");
        assert_eq!(payload["error"]["check"], "file_accessible");
        assert_eq!(payload["error"]["role"], "command");
        let message = payload["error"]["message"].as_str().unwrap();
        assert!(message.contains("check=file_accessible"));
        assert!(message.contains("role=command"));
        assert!(message.contains("nyxid node machine status"));
        assert!(!message.contains(&root.path().display().to_string()));
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn reconcile_live_custody_publishes_downgrades_skips_unchanged_writes_and_preserves_latest_profile()
     {
        let (root, runtime, _) = unverified_separated_fixture();
        let evidence = nyxid_machine::context::Evidence {
            version: nyxid_machine::context::EVIDENCE_VERSION,
            os: "linux".into(),
            landlock_abi: Some(nyxid_machine::context::MIN_LANDLOCK_ABI),
            separate_users: Some(true),
            credential_custody: Some(false),
            managed_browser_configured: Some(true),
            command_seccomp: Some(true),
            landlock_enforced: Some(true),
            managed_browser_sandbox: Some(true),
            managed_browser_policy: Some(true),
            apparmor_userns_restricted: None,
            probe_timed_out: false,
            browser_sandbox_unobservable_in_container: false,
        };
        let mut advertised = json!(MachineProfile {
            version: nyxid_machine::PROTOCOL_VERSION,
            shell: true,
            files: true,
            computer_ready: false,
            authority_versions: vec![2, 3],
            commands_isolated: Some(false),
            browser_isolated: false,
            separated: Some(evidence.support()),
            separation_evidence: Some(evidence),
            ..Default::default()
        });

        // Establish a newer published profile (computer_ready = true) before
        // reconciling an older connect-time payload (computer_ready = false).
        {
            let mut newer = serde_json::from_value::<MachineProfile>(advertised.clone()).unwrap();
            newer.computer_ready = true;
            let mut state = runtime.status_state.lock().unwrap();
            state.generation = 1;
            state.latest_profile = Some(newer);
        }

        // Complete an initial verified probe and reconcile: heals advertised profile
        // and writes machine-status.json off-thread without clobbering newer profile().
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        runtime
            .custody
            .install_test_probe_gate(true, None, started.clone(), release.clone());
        let probe_rt = runtime.clone();
        let probe = tokio::spawn(async move {
            probe_rt.refresh_custody().await;
        });
        started.notified().await;
        release.notify_one();
        probe.await.unwrap();

        let (changed, handle) = runtime.reconcile_live_custody_inner(&mut advertised);
        assert!(changed);
        handle
            .expect("first persist must spawn off-thread")
            .await
            .unwrap();
        assert_eq!(advertised["commands_isolated"], json!(true));
        assert_eq!(
            advertised["separation_evidence"]["credential_custody"],
            json!(true)
        );
        assert_eq!(advertised["separated"]["available"], json!(true));
        let status_path = root.path().join("node/machine-status.json");
        let first_doc: Value =
            serde_json::from_slice(&std::fs::read(&status_path).unwrap()).unwrap();
        assert_eq!(
            first_doc["computer_ready"],
            json!(true),
            "reconcile must never overwrite a newer profile() snapshot with an older connect payload"
        );
        let first_observed = first_doc["observed_at_ms"].as_i64().unwrap();

        // Removing the file and reconciling again with unchanged custody must NOT
        // spawn any disk write or advance observed_at_ms.
        std::fs::remove_file(&status_path).unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let (changed_again, handle_again) = runtime.reconcile_live_custody_inner(&mut advertised);
        assert!(!changed_again);
        assert!(
            handle_again.is_none(),
            "unchanged custody must not trigger disk writes on heartbeats"
        );
        assert!(!status_path.exists());
        assert_eq!(
            runtime.custody.status_snapshot().observed_at_ms,
            first_observed
        );

        // An expired cache MUST immediately publish a downgrade even while a
        // refresh probe is in flight (server must never retain stale verified).
        let started_exp = Arc::new(tokio::sync::Notify::new());
        let release_exp = Arc::new(tokio::sync::Notify::new());
        runtime.custody.install_test_probe_gate(
            true,
            None,
            started_exp.clone(),
            release_exp.clone(),
        );
        runtime.custody.seed_expired_verified_for_test();
        let exp_rt = runtime.clone();
        let exp_probe = tokio::spawn(async move {
            exp_rt.refresh_custody().await;
        });
        started_exp.notified().await;
        assert!(runtime.custody.in_flight());
        let (downgraded_exp, handle_exp) = runtime.reconcile_live_custody_inner(&mut advertised);
        assert!(downgraded_exp);
        handle_exp
            .expect("expiry downgrade must persist")
            .await
            .unwrap();
        assert_eq!(
            advertised["separation_evidence"]["credential_custody"],
            json!(false)
        );
        assert_eq!(advertised["separated"]["available"], json!(false));
        assert_eq!(
            advertised["separated"]["reason"],
            json!("node_custody_unverified")
        );
        release_exp.notify_one();
        exp_probe.await.unwrap();

        // Reconcile heals once the in-flight probe verifies custody again.
        let (healed, handle_healed) = runtime.reconcile_live_custody_inner(&mut advertised);
        assert!(healed);
        handle_healed.expect("recovery must persist").await.unwrap();
        assert_eq!(advertised["separated"]["available"], json!(true));

        // A fresh Accessible failure MUST immediately publish a downgrade even if
        // another probe is already in flight.
        let diag = crate::node::custody::Diagnostic {
            check: crate::node::custody::FailureKind::FileAccessible,
            role: Some(crate::node::custody::Role::Command),
        };
        runtime.custody.seed_status_for_test(
            crate::node::custody::Status {
                command: crate::node::custody::Observation::Accessible,
                browser: crate::node::custody::Observation::Denied,
                developer: crate::node::custody::Observation::Denied,
            },
            Some(diag),
        );
        let started_fail = Arc::new(tokio::sync::Notify::new());
        let release_fail = Arc::new(tokio::sync::Notify::new());
        runtime.custody.install_test_probe_gate(
            false,
            Some(diag),
            started_fail.clone(),
            release_fail.clone(),
        );
        let fail_rt = runtime.clone();
        let fail_probe = tokio::spawn(async move {
            fail_rt.refresh_custody().await;
        });
        started_fail.notified().await;
        assert!(runtime.custody.in_flight());
        let (downgraded_fail, handle_fail) = runtime.reconcile_live_custody_inner(&mut advertised);
        assert!(downgraded_fail);
        handle_fail
            .expect("accessible downgrade must persist")
            .await
            .unwrap();
        assert_eq!(
            advertised["separation_evidence"]["credential_custody"],
            json!(false)
        );
        assert_eq!(advertised["separated"]["available"], json!(false));
        let cached_status: Value =
            serde_json::from_slice(&std::fs::read(&status_path).unwrap()).unwrap();
        assert_eq!(
            cached_status["credential_custody_diagnostic"]["check"],
            json!("file_accessible")
        );
        assert_eq!(
            cached_status["credential_custody_diagnostic"]["role"],
            json!("command")
        );
        assert_eq!(cached_status["computer_ready"], json!(true));
        release_fail.notify_one();
        fail_probe.await.unwrap();
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn separation_evidence_reads_cache_without_running_custody_probe() {
        let (_root, runtime, _) = unverified_separated_fixture();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        runtime
            .custody
            .install_probe_counter_for_test(calls.clone());

        let unverified = runtime.separation_evidence().await;
        assert_eq!(unverified.credential_custody, Some(false));
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "separation_evidence must not run a custody probe under contexts.lock()"
        );

        runtime.custody.seed_status_for_test(
            crate::node::custody::Status {
                command: crate::node::custody::Observation::Denied,
                browser: crate::node::custody::Observation::Denied,
                developer: crate::node::custody::Observation::Denied,
            },
            None,
        );
        let verified = runtime.separation_evidence().await;
        assert_eq!(verified.credential_custody, Some(true));
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn unverified_separated_custody_preserves_scoped_signed_stops() {
        for operation in [
            Operation::JobCancel,
            Operation::Cancel,
            Operation::CancelExact,
        ] {
            let (_root, runtime, authority) = unverified_separated_fixture();
            let target = uuid::Uuid::new_v4().to_string();
            let other = uuid::Uuid::new_v4().to_string();
            for (job, conversation) in [
                (&target, authority.conversation_id.clone()),
                (&other, uuid::Uuid::new_v4().to_string()),
            ] {
                let mut parameters = exec(&authority, job, true);
                parameters["conversation_id"] = json!(conversation);
                runtime
                    .jobs
                    .start(
                        serde_json::from_value(parameters).unwrap(),
                        &runtime.identity,
                        &runtime.roots,
                        &Default::default(),
                    )
                    .await
                    .unwrap();
            }
            let parameters = json!({
                "conversation_id":authority.conversation_id,
                "turn_id":authority.turn_id,
                "job_id":target,
                "job_ids":[target],
            });
            let mut tampered = signed(&runtime, operation, parameters.clone(), None);
            tampered.parameters["job_id"] = json!(other);
            let denied = runtime.handle(tampered, b"authority test").await;
            assert_eq!(denied["error"]["code"], 12401, "{operation:?}: {denied}");
            assert!(runtime.jobs.running(&target).await);
            assert!(runtime.jobs.running(&other).await);
            if operation == Operation::JobCancel {
                let mut wrong_scope = parameters.clone();
                wrong_scope["conversation_id"] = json!("outside-authorized-conversation");
                let denied = runtime
                    .handle(
                        signed(&runtime, operation, wrong_scope, Some(authority.clone())),
                        b"authority test",
                    )
                    .await;
                assert_eq!(denied["error"]["code"], 12420, "{denied}");
                assert!(runtime.jobs.running(&target).await);
                assert!(runtime.jobs.running(&other).await);
            }
            let stopped = runtime
                .handle(
                    signed(&runtime, operation, parameters, None),
                    b"authority test",
                )
                .await;
            assert!(stopped.get("error").is_none(), "{operation:?}: {stopped}");
            let result = runtime.jobs.result(&target, 5, 0, 0).await.unwrap();
            assert_eq!(result["status"], "finished", "{operation:?}: {result}");
            assert!(
                runtime.jobs.running(&other).await,
                "outside scope: {operation:?}"
            );
            runtime.shutdown().await;
        }
    }

    #[tokio::test]
    async fn unverified_separated_custody_allows_signed_desktop_close_only() {
        let (_root, runtime, _) = unverified_separated_fixture();
        *runtime.desktop.session.lock().await = Some(desktop::custody_test_session());
        let parameters = json!({"display":"secure"});
        let mut tampered = signed(&runtime, Operation::DesktopClose, parameters.clone(), None);
        tampered.parameters["display"] = json!("dev");
        let denied = runtime.handle(tampered, b"authority test").await;
        assert_eq!(denied["error"]["code"], 12401, "{denied}");
        assert!(runtime.desktop.session.lock().await.is_some());
        let closed = runtime
            .handle(
                signed(&runtime, Operation::DesktopClose, parameters, None),
                b"authority test",
            )
            .await;
        assert_eq!(closed, json!({"closed":true}));
        assert!(runtime.desktop.session.lock().await.is_none());
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn exact_cancel_keeps_job_and_turn_targets_bounded() {
        let (_directory, runtime, a, _receiver) = fixture().await;
        let scopes = [
            cancellation::Scope {
                conversation_id: a.conversation_id.clone(),
                turn_id: a.turn_id.clone(),
            },
            cancellation::Scope {
                conversation_id: a.conversation_id.clone(),
                turn_id: uuid::Uuid::new_v4().to_string(),
            },
            cancellation::Scope {
                conversation_id: uuid::Uuid::new_v4().to_string(),
                turn_id: a.turn_id.clone(),
            },
        ];
        let jobs: Vec<_> = scopes
            .iter()
            .map(|_| uuid::Uuid::new_v4().to_string())
            .collect();
        for (scope, job) in scopes.iter().zip(&jobs) {
            let started = runtime
                .handle(
                    signed(
                        &runtime,
                        Operation::Exec,
                        json!({"conversation_id":scope.conversation_id,"turn_id":scope.turn_id,
                            "runtime_id":runtime.runtime_id,"job_id":job,"command":"sleep 30","background":true}),
                        None,
                    ),
                    b"authority test",
                )
                .await;
            assert!(started.get("error").is_none(), "{started}");
        }
        for parameters in [
            json!({"conversation_id":a.conversation_id,"turn_id":a.turn_id,"job_ids":vec![jobs[0].clone();1025]}),
            json!({"conversation_id":"","turn_id":a.turn_id,"job_ids":[jobs[0]]}),
        ] {
            let denied = runtime
                .handle(
                    signed(&runtime, Operation::CancelExact, parameters, None),
                    b"authority test",
                )
                .await;
            assert!(denied.get("error").is_some(), "{denied}");
            for job in &jobs {
                assert!(runtime.jobs.running(job).await);
            }
            for scope in &scopes {
                assert!(!*runtime.turns.subscribe(scope).borrow());
            }
        }
        let cancelled = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::CancelExact,
                    json!({"conversation_id":a.conversation_id,"turn_id":a.turn_id,"job_ids":[jobs[0]]}),
                    None,
                ),
                b"authority test",
            )
            .await;
        assert_eq!(cancelled, json!({"stopped":true}));
        let stopped = runtime.jobs.result(&jobs[0], 5, 0, 0).await.unwrap();
        assert_eq!(stopped["status"], "finished");
        assert!(*runtime.turns.subscribe(&scopes[0]).borrow());
        for (scope, job) in scopes[1..].iter().zip(&jobs[1..]) {
            assert!(runtime.jobs.running(job).await);
            assert!(!*runtime.turns.subscribe(scope).borrow());
        }
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn renewal_result_does_not_finish_foreground_lease_and_denials_keep_their_code() {
        let (_directory, runtime, a, _receiver) = fixture().await;
        runtime.authority.admit(&a, &a.runtime_id, None).unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
        runtime
            .send_result(
                &sender,
                "renew",
                Operation::AuthorityRenew,
                0,
                &json!({"_signed_authority":a}),
                json!({"accepted":true}),
            )
            .await;
        assert!(runtime.authority.live(&a.lease_id));
        receiver.recv().await.unwrap();
        let mut denied = a.clone();
        denied.lease_id = uuid::Uuid::new_v4().to_string();
        runtime
            .send_result(
                &sender,
                "denied",
                Operation::ReadFile,
                0,
                &json!({"_signed_authority":denied}),
                json!({"error":{"code":12420}}),
            )
            .await;
        let crate::node::ws_client::NodeWsMessage::Text(message) = receiver.recv().await.unwrap()
        else {
            panic!("text result");
        };
        assert_eq!(
            serde_json::from_str::<Value>(&message).unwrap()["result"]["error"]["code"],
            12420
        );
        runtime
            .send_result(
                &sender,
                "forged",
                Operation::ReadFile,
                0,
                &json!({"_signed_authority":a}),
                json!({"error":{"code":12401}}),
            )
            .await;
        assert!(runtime.authority.live(&a.lease_id));
    }
    #[tokio::test]
    async fn authority_revocation_cancels_foreground_and_background_work_and_next_revision_works() {
        for background in [false, true] {
            let (_directory, runtime, a, _receiver) = fixture().await;
            let job = uuid::Uuid::new_v4().to_string();
            let request = signed(
                &runtime,
                Operation::Exec,
                exec(&a, &job, background),
                Some(a.clone()),
            );
            let copy = runtime.clone();
            let task = tokio::spawn(async move { copy.handle(request, b"authority test").await });
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while !runtime.jobs.running(&job).await {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let mut revoked = a.clone();
            revoked.revision = 2;
            assert_eq!(
                runtime
                    .handle(
                        signed(
                            &runtime,
                            Operation::AuthorityRevoke,
                            json!({}),
                            Some(revoked.clone())
                        ),
                        b"authority test"
                    )
                    .await["accepted"],
                true
            );
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                while runtime.jobs.running(&job).await {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            let result = task.await.unwrap();
            if !background {
                assert_eq!(result["error"]["code"], 12421);
            }
            assert_eq!(
                runtime
                    .handle(
                        signed(&runtime, Operation::Exec, exec(&a, &job, true), None),
                        b"authority test"
                    )
                    .await["error"]["code"],
                12419
            );
            revoked.lease_id = uuid::Uuid::new_v4().to_string();
            revoked.expires_at_ms = chrono::Utc::now().timestamp_millis() + 9_000;
            let mut params = exec(&revoked, &uuid::Uuid::new_v4().to_string(), false);
            params["command"] = json!("true");
            let result = runtime
                .handle(
                    signed(&runtime, Operation::Exec, params, Some(revoked)),
                    b"authority test",
                )
                .await;
            assert!(result.get("error").is_none(), "{result}");
        }
    }
    #[tokio::test]
    async fn authority_grace_keeps_a_job_alive_through_a_seven_second_disconnect() {
        let (_directory, runtime, mut a, _receiver) = fixture().await;
        a.expires_at_ms =
            chrono::Utc::now().timestamp_millis() + nyxid_machine::authority::LEASE_MS;
        let job = uuid::Uuid::new_v4().to_string();
        let result = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::Exec,
                    exec(&a, &job, true),
                    Some(a.clone()),
                ),
                b"authority test",
            )
            .await;
        assert_eq!(result["job_id"], job, "{result}");
        runtime.disconnect().await;
        tokio::time::sleep(std::time::Duration::from_secs(7)).await;
        assert!(runtime.jobs.running(&job).await);
        assert!(runtime.authority.live(&a.lease_id));
        let (sender, _receiver) = tokio::sync::mpsc::channel(100);
        runtime.connect(sender, b"authority test").await.unwrap();
        a.expires_at_ms =
            chrono::Utc::now().timestamp_millis() + nyxid_machine::authority::LEASE_MS;
        assert_eq!(
            runtime
                .handle(
                    signed(
                        &runtime,
                        Operation::AuthorityRenew,
                        json!({}),
                        Some(a.clone())
                    ),
                    b"authority test"
                )
                .await["accepted"],
            true
        );
        assert!(runtime.jobs.running(&job).await);
        a.revision += 1;
        assert_eq!(
            runtime
                .handle(
                    signed(&runtime, Operation::AuthorityRevoke, json!({}), Some(a)),
                    b"authority test"
                )
                .await["accepted"],
            true
        );
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while runtime.jobs.running(&job).await {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        runtime.shutdown().await;
    }
    #[tokio::test]
    async fn authority_expiry_stops_background_work_without_a_socket_or_renewal() {
        let (_directory, runtime, mut a, _receiver) = fixture().await;
        let job = uuid::Uuid::new_v4().to_string();
        let result = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::Exec,
                    exec(&a, &job, true),
                    Some(a.clone()),
                ),
                b"authority test",
            )
            .await;
        assert!(result.get("error").is_none(), "{result}");
        runtime.disconnect().await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while runtime.jobs.running(&job).await {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        a.expires_at_ms = chrono::Utc::now().timestamp_millis() + 9_000;
        assert_eq!(
            runtime
                .handle(
                    signed(&runtime, Operation::AuthorityRenew, json!({}), Some(a)),
                    b"authority test"
                )
                .await["error"]["code"],
            12421
        );
    }

    #[tokio::test]
    async fn read_file_text_paging_preserves_multibyte_utf8_across_page_boundary_and_base64_stays_exact()
     {
        let (root, runtime, mut authority, _receiver) = fixture().await;
        let expected = format!("{}中tail", "a".repeat(4095));
        assert_eq!(expected.len(), 4102);
        std::fs::write(root.path().join("workspace/shift.txt"), expected.as_bytes()).unwrap();

        let mut offset = 0u64;
        let mut pages = Vec::new();
        let mut offsets = Vec::new();
        loop {
            authority.lease_id = uuid::Uuid::new_v4().to_string();
            let page = runtime
                .handle(
                    signed(
                        &runtime,
                        Operation::ReadFile,
                        json!({
                            "path": "shift.txt",
                            "encoding": "text",
                            "limit": 4096,
                            "offset": offset,
                            "conversation_id": authority.conversation_id,
                            "turn_id": authority.turn_id,
                        }),
                        Some(authority.clone()),
                    ),
                    b"authority test",
                )
                .await;
            assert!(page.get("error").is_none(), "{page}");
            assert_eq!(page["encoding"], "text");
            assert_eq!(page["size"], expected.len() as u64);
            let next = page["offset"].as_u64().unwrap();
            assert!(next > offset, "paging must advance: {page}");
            offsets.push(next);
            pages.push(page["content"].as_str().unwrap().to_owned());
            offset = next;
            if page["has_more"] != true {
                break;
            }
            assert!(pages.len() < 10);
        }
        assert_eq!(offsets, vec![4095, 4102]);
        assert_eq!(pages.concat(), expected);
        assert_eq!(offset, expected.len() as u64);

        let mut b64_offset = 0u64;
        let mut b64_offsets = Vec::new();
        let mut raw = Vec::new();
        loop {
            authority.lease_id = uuid::Uuid::new_v4().to_string();
            let page = runtime
                .handle(
                    signed(
                        &runtime,
                        Operation::ReadFile,
                        json!({
                            "path": "shift.txt",
                            "encoding": "base64",
                            "limit": 4096,
                            "offset": b64_offset,
                            "conversation_id": authority.conversation_id,
                            "turn_id": authority.turn_id,
                        }),
                        Some(authority.clone()),
                    ),
                    b"authority test",
                )
                .await;
            assert!(page.get("error").is_none(), "{page}");
            assert_eq!(page["encoding"], "base64");
            let chunk = STANDARD.decode(page["content"].as_str().unwrap()).unwrap();
            raw.extend_from_slice(&chunk);
            let next = page["offset"].as_u64().unwrap();
            b64_offsets.push(next);
            b64_offset = next;
            if page["has_more"] != true {
                break;
            }
            assert!(b64_offsets.len() < 10);
        }
        assert_eq!(b64_offsets, vec![4096, 4102]);
        assert_eq!(raw, expected.as_bytes());
        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn read_file_text_paging_handles_small_limits_invalid_utf8_and_redaction() {
        let (root, runtime, mut authority, _receiver) = fixture().await;
        let read_all = |runtime: Arc<Runtime>,
                        mut auth: nyxid_machine::authority::Authority,
                        path: &'static str,
                        limit: usize| async move {
            let mut offset = 0u64;
            let mut content = String::new();
            let mut offsets = Vec::new();
            loop {
                auth.lease_id = uuid::Uuid::new_v4().to_string();
                let page = runtime
                    .handle(
                        signed(
                            &runtime,
                            Operation::ReadFile,
                            json!({
                                "path": path,
                                "encoding": "text",
                                "limit": limit,
                                "offset": offset,
                                "conversation_id": auth.conversation_id,
                                "turn_id": auth.turn_id,
                            }),
                            Some(auth.clone()),
                        ),
                        b"authority test",
                    )
                    .await;
                assert!(page.get("error").is_none(), "{page}");
                let next = page["offset"].as_u64().unwrap();
                assert!(next > offset, "stalled on {path} limit={limit}: {page}");
                offsets.push(next);
                content.push_str(page["content"].as_str().unwrap());
                offset = next;
                if page["has_more"] != true {
                    break;
                }
                assert!(offsets.len() < 64, "too many pages on {path}");
            }
            (content, offsets)
        };

        // 1. Small limits (1, 2, 3) smaller than multi-byte chars advance one complete char.
        let small = "é中🌿a";
        std::fs::write(root.path().join("workspace/small.txt"), small.as_bytes()).unwrap();
        for limit in [1usize, 2, 3] {
            let (content, offsets) =
                read_all(runtime.clone(), authority.clone(), "small.txt", limit).await;
            assert_eq!(content, small, "limit={limit}");
            assert_eq!(
                *offsets.last().unwrap(),
                small.len() as u64,
                "limit={limit}"
            );
        }

        // 2. Multi-page CJK log reproduces source identically.
        let big_log = "交接日志条目-中🌿\n".repeat(450);
        assert!(big_log.len() > 10_000);
        std::fs::write(root.path().join("workspace/log.txt"), big_log.as_bytes()).unwrap();
        let (content, offsets) =
            read_all(runtime.clone(), authority.clone(), "log.txt", 4096).await;
        assert_eq!(content, big_log);
        assert_eq!(*offsets.last().unwrap(), big_log.len() as u64);

        // 3. Genuinely invalid UTF-8 bytes keep lossy decoding without corrupting valid splits.
        let mut invalid = vec![0xFF];
        invalid.extend(std::iter::repeat_n(b'a', 4094));
        invalid.extend_from_slice("中".as_bytes());
        invalid.extend_from_slice(&[0xC3, b'x', 0xE4, 0xB8, b'y', 0xED, 0xA0, 0x80]);
        std::fs::write(root.path().join("workspace/invalid.bin"), &invalid).unwrap();
        let (content, offsets) =
            read_all(runtime.clone(), authority.clone(), "invalid.bin", 4096).await;
        assert_eq!(offsets, vec![4095, invalid.len() as u64]);
        assert_eq!(content, String::from_utf8_lossy(&invalid));

        // 4. Redaction still scrubs secrets immediately after a limit=1 expanded emoji
        //    and multibyte secrets straddling a page boundary.
        runtime
            .redactor
            .lock()
            .await
            .register("TOP_SECRET_VALUE")
            .unwrap();
        runtime.redactor.lock().await.register("秘密密码").unwrap();
        std::fs::write(
            root.path().join("workspace/secret_small.txt"),
            "🌿TOP_SECRET_VALUE".as_bytes(),
        )
        .unwrap();
        authority.lease_id = uuid::Uuid::new_v4().to_string();
        let p1 = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::ReadFile,
                    json!({
                        "path": "secret_small.txt",
                        "encoding": "text",
                        "limit": 1,
                        "offset": 0,
                        "conversation_id": authority.conversation_id,
                        "turn_id": authority.turn_id,
                    }),
                    Some(authority.clone()),
                ),
                b"authority test",
            )
            .await;
        assert_eq!(p1["content"], "🌿");
        assert_eq!(p1["offset"], 4);
        authority.lease_id = uuid::Uuid::new_v4().to_string();
        let p2 = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::ReadFile,
                    json!({
                        "path": "secret_small.txt",
                        "encoding": "text",
                        "limit": 1,
                        "offset": 4,
                        "conversation_id": authority.conversation_id,
                        "turn_id": authority.turn_id,
                    }),
                    Some(authority.clone()),
                ),
                b"authority test",
            )
            .await;
        assert_eq!(p2["content"], "[redacted]");
        assert!(!p2.to_string().contains("TOP_SECRET"));

        let boundary_secret = format!("{}秘密密码tail", "a".repeat(4095));
        std::fs::write(
            root.path().join("workspace/secret_boundary.txt"),
            boundary_secret.as_bytes(),
        )
        .unwrap();
        let (redacted_content, redacted_offsets) = read_all(
            runtime.clone(),
            authority.clone(),
            "secret_boundary.txt",
            4096,
        )
        .await;
        assert_eq!(redacted_offsets, vec![4095, boundary_secret.len() as u64]);
        assert_eq!(
            redacted_content,
            format!("{}[redacted]tail", "a".repeat(4095))
        );

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn mismatched_browser_policy_refuses_secure_browser_fast_with_reason_and_command() {
        use nyxid_machine::config::ManagedBrowserConfig;
        let root = tempfile::tempdir().unwrap();
        let policy_root = tempfile::tempdir().unwrap();
        let node_dir = root.path().join(".nyxid-node");
        std::fs::create_dir_all(&node_dir).unwrap();
        std::fs::create_dir_all(root.path().join("workspace")).unwrap();

        // Install a stale policy naming a different extension ID than this binary's pin.
        let old_id = "a".repeat(32);
        let browser_bin = if cfg!(target_os = "macos") {
            let p_dir = policy_root.path().join("Library/Managed Preferences");
            let m_dir = policy_root
                .path()
                .join("Library/Google/Chrome/NativeMessagingHosts");
            std::fs::create_dir_all(&p_dir).unwrap();
            std::fs::create_dir_all(&m_dir).unwrap();
            let plist_val: plist::Value = serde_json::from_value(json!({
                "ExtensionInstallForcelist": [format!("{old_id};http://127.0.0.1:32248/update.xml")],
                "ExtensionSettings": {
                    "*": {"installation_mode": "blocked"},
                    &old_id: {"installation_mode": "force_installed", "update_url": "http://127.0.0.1:32248/update.xml"}
                }
            }))
            .unwrap();
            let mut bytes = Vec::new();
            plist_val.to_writer_xml(&mut bytes).unwrap();
            std::fs::write(p_dir.join("com.google.Chrome.plist"), bytes).unwrap();
            std::fs::write(
                m_dir.join("dev.nyxid.machine_filler.json"),
                serde_json::to_vec(&json!({
                    "name": browser::NATIVE_HOST,
                    "path": "/opt/nyxid/machine-browser/native-host",
                    "type": "stdio",
                    "allowed_origins": [format!("chrome-extension://{old_id}/")]
                }))
                .unwrap(),
            )
            .unwrap();
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
        } else {
            let p_dir = policy_root.path().join("etc/chromium/policies/managed");
            let m_dir = policy_root
                .path()
                .join("etc/chromium/native-messaging-hosts");
            let dpkg = policy_root.path().join("var/lib/dpkg/info");
            let bin_dir = policy_root.path().join("usr/lib/chromium");
            std::fs::create_dir_all(&p_dir).unwrap();
            std::fs::create_dir_all(&m_dir).unwrap();
            std::fs::create_dir_all(&dpkg).unwrap();
            std::fs::create_dir_all(&bin_dir).unwrap();
            let fake_browser = bin_dir.join("chromium");
            std::fs::write(&fake_browser, b"fake").unwrap();
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&fake_browser, std::fs::Permissions::from_mode(0o755))
                    .unwrap();
                let list = dpkg.join("chromium.list");
                std::fs::write(&list, "/usr/lib/chromium/chromium\n").unwrap();
                std::fs::set_permissions(&list, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
            std::fs::write(
                p_dir.join("nyxid.json"),
                serde_json::to_vec(&json!({
                    "ExtensionInstallForcelist": [format!("{old_id};http://127.0.0.1:32248/update.xml")],
                    "ExtensionSettings": {
                        "*": {"installation_mode": "blocked"},
                        &old_id: {"installation_mode": "force_installed", "update_url": "http://127.0.0.1:32248/update.xml"}
                    }
                }))
                .unwrap(),
            )
            .unwrap();
            std::fs::write(
                m_dir.join("dev.nyxid.machine_filler.json"),
                serde_json::to_vec(&json!({
                    "name": browser::NATIVE_HOST,
                    "path": "/opt/nyxid/machine-browser/native-host",
                    "type": "stdio",
                    "allowed_origins": [format!("chrome-extension://{old_id}/")]
                }))
                .unwrap(),
            )
            .unwrap();
            PathBuf::from("/usr/lib/chromium/chromium")
        };

        let config = Config {
            shell: true,
            files: true,
            browser: Some(true),
            allow_root: true,
            roots: vec![root.path().join("workspace")],
            managed_browser: Some(ManagedBrowserConfig {
                binary: browser_bin,
                data_dir: node_dir.join("managed-desktop"),
                update_port: 32248,
                container: false,
            }),
            ..Default::default()
        };
        let mut runtime = Runtime::new(&config, "node", &node_dir).unwrap();
        Arc::get_mut(&mut runtime).unwrap().policy_root = policy_root.path().to_path_buf();

        let profile = runtime.profile().await;
        assert!(!profile.saved_login_ready);
        let mismatch = profile
            .browser_policy_mismatch
            .as_ref()
            .expect("profile must report browser_policy_mismatch");
        assert_eq!(mismatch.reason, browser::POLICY_MISMATCH_REASON);
        assert!(
            mismatch
                .setup_command
                .contains("node setup --machine --browser"),
            "{}",
            mismatch.setup_command
        );

        let started = std::time::Instant::now();
        let result = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::Browser,
                    json!({
                        "browser": "secure",
                        "action": "snapshot",
                        "conversation_id": "conv",
                        "turn_id": "turn",
                    }),
                    None,
                ),
                b"authority test",
            )
            .await;
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "mismatch refusal must fail fast without waiting for Chromium"
        );
        assert_eq!(result["error"]["code"], 12413);
        assert_eq!(result["error"]["reason"], browser::POLICY_MISMATCH_REASON);
        assert_eq!(result["error"]["setup_command"], mismatch.setup_command);
        assert!(
            result["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .contains(&mismatch.setup_command)
        );
        let fill = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::FillLogin,
                    json!({
                        "browser": "secure",
                        "field": "password",
                        "allowed_origins": ["https://example.com"],
                        "value": "never-echoed-secret",
                        "conversation_id": "conv",
                        "turn_id": "turn",
                    }),
                    None,
                ),
                b"authority test",
            )
            .await;
        assert_eq!(fill["error"]["code"], 12413);
        assert_eq!(fill["error"]["reason"], browser::POLICY_MISMATCH_REASON);
        assert_eq!(fill["error"]["setup_command"], mismatch.setup_command);
        assert!(!fill.to_string().contains("never-echoed-secret"));

        // Verify the single status writer persisted browser_policy_mismatch to machine-status.json
        // and preserves/updates it when custody or policy mismatch changes.
        let status_path = node_dir.join("machine-status.json");
        let cached_doc: Value =
            serde_json::from_slice(&std::fs::read(&status_path).unwrap()).unwrap();
        assert_eq!(
            cached_doc["browser_policy_mismatch"]["reason"],
            json!(browser::POLICY_MISMATCH_REASON)
        );
        assert_eq!(
            cached_doc["browser_policy_mismatch"]["setup_command"],
            json!(mismatch.setup_command)
        );
        assert_eq!(cached_doc["saved_login_ready"], json!(false));

        // Unchanged custody + unchanged browser_policy_mismatch must not rewrite machine-status.json.
        let mut advertised = serde_json::to_value(&profile).unwrap();
        std::fs::remove_file(&status_path).unwrap();
        let (changed, handle) = runtime.reconcile_live_custody_inner(&mut advertised);
        assert!(!changed);
        assert!(handle.is_none());
        assert!(!status_path.exists());

        // Clearing browser_policy_mismatch must mark the persisted key dirty, write through the
        // single writer, and reconcile into the advertised capabilities payload.
        let clear_handle = runtime.update_status_browser_policy_mismatch(None);
        clear_handle
            .expect("clearing browser_policy_mismatch must persist via single writer")
            .await
            .unwrap();
        let cleared_doc: Value =
            serde_json::from_slice(&std::fs::read(&status_path).unwrap()).unwrap();
        assert!(cleared_doc.get("browser_policy_mismatch").is_none());
        let (reconciled, second_handle) = runtime.reconcile_live_custody_inner(&mut advertised);
        assert!(reconciled);
        assert!(second_handle.is_none());
        assert!(advertised.get("browser_policy_mismatch").is_none());

        // Setting a new mismatch after clearing must rewrite machine-status.json and reconcile.
        let set_handle = runtime.update_status_browser_policy_mismatch(Some(mismatch.clone()));
        set_handle
            .expect("setting browser_policy_mismatch must persist via single writer")
            .await
            .unwrap();
        let updated_doc: Value =
            serde_json::from_slice(&std::fs::read(&status_path).unwrap()).unwrap();
        assert_eq!(
            updated_doc["browser_policy_mismatch"]["setup_command"],
            json!(mismatch.setup_command)
        );
        let (reconciled_again, third_handle) =
            runtime.reconcile_live_custody_inner(&mut advertised);
        assert!(reconciled_again);
        assert!(third_handle.is_none());
        assert_eq!(
            advertised["browser_policy_mismatch"]["setup_command"],
            json!(mismatch.setup_command)
        );
        assert_eq!(advertised["saved_login_ready"], json!(false));

        runtime.shutdown().await;
    }

    #[tokio::test]
    async fn env_redaction_is_job_scoped_while_credentials_and_long_owner_text_stay_process_wide() {
        let root = tempfile::tempdir().unwrap();
        let config_dir = root.path().join("node");
        let workspace = root.path().join("workspace");
        std::fs::create_dir(&config_dir).unwrap();
        std::fs::create_dir(&workspace).unwrap();
        let runtime = Runtime::new(
            &Config {
                shell: true,
                files: true,
                computer: true,
                allow_root: true,
                roots: vec![workspace],
                ..Default::default()
            },
            &uuid::Uuid::new_v4().to_string(),
            &config_dir,
        )
        .unwrap();
        let (sender, _receiver) = tokio::sync::mpsc::channel(100);
        runtime.connect(sender, b"authority test").await.unwrap();
        let id = || uuid::Uuid::new_v4().to_string();
        let mut authority = nyxid_machine::authority::Authority {
            require_v2: true,
            context_id: id(),
            generation: 1,
            mode: "shared_legacy".into(),
            agent_id: id(),
            owner_id: id(),
            actor_id: id(),
            group_id: None,
            runtime_id: runtime.runtime_id.clone(),
            conversation_id: format!("nyxa-{}", uuid::Uuid::new_v4().simple()),
            turn_id: id(),
            lease_id: id(),
            revision: 1,
            expires_at_ms: chrono::Utc::now().timestamp_millis() + 9_000,
            capabilities: nyxid_machine::authority::Capabilities {
                shell: true,
                files: true,
                ..Default::default()
            },
        };
        let probe = "2026-12-11 total 1100 item 31";
        let env_secret = "synthetic-runtime-env-secret-12345";
        let totp_code = "287082";
        let owner_secret = "owner-desktop-secret-98765";
        std::fs::write(
            root.path().join("workspace/notes.txt"),
            format!("{probe}|{env_secret}|{totp_code}|{owner_secret}"),
        )
        .unwrap();

        // 1. Short env value ("1") never poisons job_id, stdout, or later operations;
        //    long env value is redacted inside this job's own output only.
        let job_id = "11111111-1111-4111-8111-111111111111";
        authority.lease_id = uuid::Uuid::new_v4().to_string();
        let exec = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::Exec,
                    json!({
                        "job_id": job_id,
                        "runtime_id": authority.runtime_id,
                        "command": format!("printf '%s|%s' \"$API_TOKEN\" '{probe}'"),
                        "env": {"ANY_FLAG": "1", "API_TOKEN": env_secret},
                        "timeout_secs": 10,
                        "conversation_id": authority.conversation_id,
                        "turn_id": authority.turn_id,
                    }),
                    Some(authority.clone()),
                ),
                b"authority test",
            )
            .await;
        assert_eq!(exec["exit_code"], 0, "{exec}");
        assert_eq!(exec["job_id"], job_id);
        assert_eq!(exec["stdout"], format!("[redacted]|{probe}"));

        // 2. ReadFile after that job still sees both the probe and the job-only env value.
        authority.lease_id = uuid::Uuid::new_v4().to_string();
        let file = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::ReadFile,
                    json!({
                        "path": "notes.txt",
                        "encoding": "text",
                        "limit": 4096,
                        "offset": 0,
                        "conversation_id": authority.conversation_id,
                        "turn_id": authority.turn_id,
                    }),
                    Some(authority.clone()),
                ),
                b"authority test",
            )
            .await;
        assert_eq!(
            file["content"],
            format!("{probe}|{env_secret}|{totp_code}|{owner_secret}")
        );

        // 3. Node-injected saved-login credential (6-digit TOTP) and >= 8-byte
        //    owner desktop input redact process-wide, while short owner input ("1")
        //    never registers.
        runtime
            .redactor
            .lock()
            .await
            .register_credential(totp_code)
            .unwrap();
        let mut session = super::desktop::custody_test_session();
        let session_id = session.id;
        session.controller = Some("owner".into());
        session.control_revision = 1;
        session.owner_text = zeroize::Zeroizing::new("1".into());
        *runtime
            .desktop_for(nyxid_machine::desktop::Display::Secure)
            .session
            .lock()
            .await = Some(session);
        runtime
            .execute(
                Operation::DesktopControl,
                json!({"session_id": session_id, "viewer_id": "owner", "owner": false, "revision": 2}),
            )
            .await
            .unwrap();
        {
            let desktop = runtime.desktop_for(nyxid_machine::desktop::Display::Secure);
            let mut guard = desktop.session.lock().await;
            let active = guard.as_mut().unwrap();
            active.controller = Some("owner".into());
            active.owner_text = zeroize::Zeroizing::new(owner_secret.into());
        }
        runtime
            .execute(
                Operation::DesktopControl,
                json!({"session_id": session_id, "viewer_id": "owner", "owner": false, "revision": 3}),
            )
            .await
            .unwrap();

        authority.lease_id = uuid::Uuid::new_v4().to_string();
        let file_after = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::ReadFile,
                    json!({
                        "path": "notes.txt",
                        "encoding": "text",
                        "limit": 4096,
                        "offset": 0,
                        "conversation_id": authority.conversation_id,
                        "turn_id": authority.turn_id,
                    }),
                    Some(authority.clone()),
                ),
                b"authority test",
            )
            .await;
        assert_eq!(
            file_after["content"],
            format!("{probe}|{env_secret}|[redacted]|[redacted]")
        );

        authority.lease_id = uuid::Uuid::new_v4().to_string();
        let exec_after = runtime
            .handle(
                signed(
                    &runtime,
                    Operation::Exec,
                    json!({
                        "job_id": uuid::Uuid::new_v4().to_string(),
                        "runtime_id": authority.runtime_id,
                        "command": "cat notes.txt",
                        "timeout_secs": 10,
                        "conversation_id": authority.conversation_id,
                        "turn_id": authority.turn_id,
                    }),
                    Some(authority.clone()),
                ),
                b"authority test",
            )
            .await;
        assert_eq!(exec_after["exit_code"], 0, "{exec_after}");
        assert_eq!(
            exec_after["stdout"],
            format!("{probe}|{env_secret}|[redacted]|[redacted]")
        );

        runtime.shutdown().await;
    }
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[tokio::test]
    async fn shutdown_releases_owner_control_cancels_jobs_flushes_browsers_concurrently_and_preserves_update_journal()
     {
        let root = tempfile::tempdir().unwrap();
        let node_dir = root.path().join("node");
        std::fs::create_dir_all(&node_dir).unwrap();
        let runtime = Runtime::new(
            &Config {
                shell: true,
                allow_root: true,
                roots: vec![root.path().to_owned()],
                ..Default::default()
            },
            &uuid::Uuid::new_v4().to_string(),
            &node_dir,
        )
        .unwrap();

        // Populate a durable update journal that shutdown must never disturb.
        std::fs::create_dir_all(&runtime.update_directory).unwrap();
        let journal_path = runtime.update_directory.join("native-journal.json");
        let journal_bytes = br#"{"previous":"/opt/nyxid/prev","progress":{"phase":"restarting"}}"#;
        std::fs::write(&journal_path, journal_bytes).unwrap();

        // Activate owner control on both displays.
        runtime.owner_control.send_replace(1);
        runtime.dev_owner_control.send_replace(3);
        *runtime.desktop.session.lock().await = Some(desktop::custody_test_session());
        *runtime.dev_desktop.session.lock().await = Some(desktop::custody_test_session());
        let secure_control_rx = runtime.owner_control.subscribe();
        let dev_control_rx = runtime.dev_owner_control.subscribe();
        assert!(runtime.owner_in_control());

        // Start a real background job that records when SIGTERM cancels it.
        let events = root.path().join("events.log");
        let job_ready = root.path().join("job.ready");
        let job_script = root.path().join("job.py");
        std::fs::write(
            &job_script,
            r#"import signal, sys, time
def on_term(_s, _f):
    with open(sys.argv[2], "a") as f:
        f.write("job-cancelled\n")
    sys.exit(0)
signal.signal(signal.SIGTERM, on_term)
with open(sys.argv[1], "w") as f:
    f.write("ready")
while True:
    time.sleep(0.05)
"#,
        )
        .unwrap();
        let job_id = uuid::Uuid::new_v4().to_string();
        let started_job = runtime
            .jobs
            .start(
                jobs::Exec {
                    scope: cancellation::Scope::default(),
                    job_id: job_id.clone(),
                    // Keep /bin/sh alive as the group leader on every POSIX
                    // shell (macOS bash exec-optimizes a single command, while
                    // Linux dash always forks) so shutdown exercises process-
                    // group SIGTERM grace rather than only a direct child PID.
                    command: format!(
                        "python3 '{}' '{}' '{}'; true",
                        job_script.display(),
                        job_ready.display(),
                        events.display(),
                    ),
                    cwd: Some(root.path().to_string_lossy().into_owned()),
                    env: Default::default(),
                    stdin: None,
                    timeout_secs: Some(30),
                    background: true,
                },
                &runtime.identity,
                &runtime.roots,
                &Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(started_job["job_id"], job_id);
        for _ in 0..100 {
            if job_ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(job_ready.exists(), "background job did not start");

        // Attach a fake Secure browser that flushes on SIGINT (takes 250ms).
        let secure_ready = root.path().join("secure.ready");
        let secure_script = root.path().join("secure.py");
        std::fs::write(
            &secure_script,
            r#"import signal, sys, time
def on_int(_s, _f):
    time.sleep(0.25)
    with open(sys.argv[2], "a") as f:
        f.write("secure-flushed\n")
    sys.exit(0)
signal.signal(signal.SIGINT, on_int)
with open(sys.argv[1], "w") as f:
    f.write("ready")
while True:
    time.sleep(0.05)
"#,
        )
        .unwrap();
        let mut secure_cmd = tokio::process::Command::new("python3");
        runtime.identity.prepare(&mut secure_cmd).unwrap();
        secure_cmd
            .arg(&secure_script)
            .arg(&secure_ready)
            .arg(&events);
        let secure_browser =
            browser::Browser::from_child_for_test(root.path(), secure_cmd.spawn().unwrap()).await;
        for _ in 0..100 {
            if secure_ready.exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(secure_ready.exists(), "fake secure browser did not start");
        *runtime.browser.lock().await = Some(secure_browser);

        // Attach a fake Dev browser that flushes on CDP Browser.close (takes 250ms).
        let dev_done = root.path().join("dev.done");
        let (parent_pipe, mut peer_pipe) = tokio::net::UnixStream::pair().unwrap();
        let mut dev_cmd = tokio::process::Command::new("/bin/sh");
        runtime.identity.prepare(&mut dev_cmd).unwrap();
        dev_cmd
            .arg("-c")
            .arg("while [ ! -f \"$1\" ]; do sleep 0.02; done; exit 0")
            .arg("fake-dev")
            .arg(&dev_done);
        let dev_browser =
            dev_browser::DevBrowser::from_child_for_test(dev_cmd.spawn().unwrap(), parent_pipe);
        *runtime.dev_browser.lock().await = Some(dev_browser);

        let events_dev = events.clone();
        let dev_done_clone = dev_done.clone();
        let peer_task = tokio::spawn(async move {
            let mut reader = BufReader::new(&mut peer_pipe);
            loop {
                let mut raw = Vec::new();
                reader.read_until(0, &mut raw).await.unwrap();
                assert_eq!(raw.pop(), Some(0));
                let msg: Value = serde_json::from_slice(&raw).unwrap();
                if msg["method"] == "Target.getTargets" {
                    let mut reply = serde_json::to_vec(&json!({
                        "id": msg["id"],
                        "result": {"targetInfos": []}
                    }))
                    .unwrap();
                    reply.push(0);
                    reader.get_mut().write_all(&reply).await.unwrap();
                    continue;
                }
                assert_eq!(msg["method"], "Browser.close");
                let mut reply =
                    serde_json::to_vec(&json!({"id": msg["id"], "result": {}})).unwrap();
                reply.push(0);
                reader.get_mut().write_all(&reply).await.unwrap();
                tokio::time::sleep(Duration::from_millis(250)).await;
                use std::io::Write;
                let mut file = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&events_dev)
                    .unwrap();
                writeln!(file, "dev-flushed").unwrap();
                std::fs::write(&dev_done_clone, "done").unwrap();
                break;
            }
        });

        let started = tokio::time::Instant::now();
        runtime.shutdown_with_grace(Duration::from_secs(3)).await;
        let elapsed = started.elapsed();
        peer_task.await.unwrap();

        // Owner control released and desktop sessions cleared.
        assert!(!runtime.owner_in_control());
        assert!(secure_control_rx.has_changed().unwrap());
        assert!(dev_control_rx.has_changed().unwrap());
        assert!(runtime.desktop.session.lock().await.is_none());
        assert!(runtime.dev_desktop.session.lock().await.is_none());

        // Job cancelled before browsers flushed, and both browsers flushed concurrently.
        let job_state = runtime.jobs.result(&job_id, 0, 0, 0).await.unwrap();
        assert_eq!(job_state["status"], "finished");
        let lines: Vec<String> = std::fs::read_to_string(&events)
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect();
        assert_eq!(lines.len(), 3, "unexpected shutdown events: {lines:?}");
        assert_eq!(
            lines[0], "job-cancelled",
            "jobs must cancel before browsers flush: {lines:?}"
        );
        assert!(lines.contains(&"secure-flushed".to_owned()));
        assert!(lines.contains(&"dev-flushed".to_owned()));
        assert!(
            elapsed < Duration::from_secs(2),
            "concurrent shutdown should stay well under budget; took {elapsed:?}"
        );

        // Browsers taken and update journal preserved untouched.
        assert!(runtime.browser.lock().await.is_none());
        assert!(runtime.dev_browser.lock().await.is_none());
        assert_eq!(std::fs::read(&journal_path).unwrap(), journal_bytes);
    }
}

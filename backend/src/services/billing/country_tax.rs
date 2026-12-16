//! Default-off prospective country-tax readiness. Stored tax snapshots settle
//! admitted work; this module gates only new wallet-funded work and quotes.
pub(crate) mod claim;
mod policy;
mod reconcile;
mod state;
pub use policy::CountryTaxPolicy;
pub use reconcile::ReverifyCountryTax;
pub(crate) use reconcile::{ReverifyContext, reconcile_due, reconcile_owner, reverify};
pub(crate) use state::{
    before_credit, profile_changed_in_session, require_ready_in_session, require_ready_profile,
    terminal_capture_in_session,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaxAssignmentError {
    Unsupported,
    Definite,
    Uncertain,
}

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TestPhase {
    AfterEnsureFresh,
    AfterTaxCachePublished,
    DuringAcquire,
    DuringRecovery,
}
#[cfg(test)]
pub(crate) struct TestGate {
    pub(crate) phase: TestPhase,
    pub(crate) owner: Option<String>,
    pub(crate) entered: std::sync::Arc<tokio::sync::Notify>,
    pub(crate) resume: std::sync::Arc<tokio::sync::Notify>,
}
#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_GATE: TestGate; }
#[cfg(test)]
pub(crate) async fn test_point(phase: TestPhase) {
    if let Ok(Some((entered, resume))) = TEST_GATE
        .try_with(|gate| (gate.phase == phase).then(|| (gate.entered.clone(), gate.resume.clone())))
    {
        entered.notify_one();
        resume.notified().await;
    }
}

#[cfg(test)]
pub(crate) async fn test_point_for_owner(phase: TestPhase, owner: &str) {
    if TEST_GATE
        .try_with(|gate| {
            gate.owner
                .as_deref()
                .is_none_or(|expected| expected == owner)
        })
        .unwrap_or(false)
    {
        test_point(phase).await;
    }
}

#[cfg(test)]
pub(crate) use reconcile::{SweepLimits, legacy_cursor, reconcile_due_with_limits};
#[cfg(test)]
pub(crate) use state::require_ready;

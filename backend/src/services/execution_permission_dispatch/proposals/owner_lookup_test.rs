//! Database-scoped, owned fault at the owner-only reconciliation lookup.
use super::*;
use std::sync::{
    Arc, LazyLock, Mutex,
    atomic::{AtomicUsize, Ordering},
};

struct Probe {
    lookups: AtomicUsize,
    receipts: AtomicUsize,
    after_receipt: Option<ModelApprovalHook>,
}

static PROBES: LazyLock<Mutex<std::collections::HashMap<String, Arc<Probe>>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

pub(crate) struct Fault {
    database: String,
    probe: Arc<Probe>,
}

/// Fixture-only wire witness; never expose headers, credentials or assignment payloads.
pub(crate) struct PreparedWitness {
    pub generated_correlation: Option<String>,
    pub retained_correlation: Option<String>,
    pub method: String,
    pub path: String,
    pub body: serde_json::Value,
}

pub(crate) async fn prepared_witness(
    state: &crate::AppState,
    request: &ApprovalRequest,
) -> PreparedWitness {
    let raw = Field::Payload
        .open(&state.encryption_keys, request)
        .await
        .unwrap()
        .unwrap();
    let effect: PreparedEffect = serde_json::from_slice(&raw).unwrap();
    PreparedWitness {
        retained_correlation: effect
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("x-request-id"))
            .map(|(_, value)| value.clone()),
        generated_correlation: effect.generated_correlation,
        method: effect.method,
        path: effect.path,
        body: serde_json::from_str(&effect.body).unwrap(),
    }
}

impl Fault {
    pub(crate) fn arm(db: &Database, after_receipt: Option<ModelApprovalHook>) -> Self {
        let probe = Arc::new(Probe {
            lookups: AtomicUsize::new(0),
            receipts: AtomicUsize::new(0),
            after_receipt,
        });
        assert!(
            PROBES
                .lock()
                .unwrap()
                .insert(db.name().to_owned(), probe.clone())
                .is_none()
        );
        Self {
            database: db.name().to_owned(),
            probe,
        }
    }

    pub(crate) fn lookups(&self) -> usize {
        self.probe.lookups.load(Ordering::SeqCst)
    }

    pub(crate) fn receipts(&self) -> usize {
        self.probe.receipts.load(Ordering::SeqCst)
    }
}

impl Drop for Fault {
    fn drop(&mut self) {
        let removed = PROBES.lock().unwrap().remove(&self.database).unwrap();
        assert!(Arc::ptr_eq(&removed, &self.probe));
    }
}

pub(super) fn before_lookup(db: &Database) -> AppResult<()> {
    let probe = PROBES.lock().unwrap().get(db.name()).cloned();
    if let Some(probe) = probe {
        probe.lookups.fetch_add(1, Ordering::SeqCst);
        return Err(AppError::Internal(
            "Injected owner receipt lookup failure".into(),
        ));
    }
    Ok(())
}

pub(super) async fn after_receipt(db: &Database, request: &ApprovalRequest) {
    let probe = PROBES.lock().unwrap().get(db.name()).cloned();
    if let Some(probe) = probe {
        if let Some(hook) = &probe.after_receipt {
            hook(db.clone(), request.clone()).await;
        }
        probe.receipts.fetch_add(1, Ordering::SeqCst);
    }
}

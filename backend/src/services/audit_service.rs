#[cfg(test)]
use std::sync::Mutex;
use std::sync::OnceLock;

use crate::crypto::hmac_keys::HmacKeyInit;
use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT_LOG};
use crate::mw::auth::AuthUser;
use crate::services::audit_chain_service;

pub mod required;
pub(crate) use required::append_intent;

#[cfg(test)]
#[path = "audit_intent_tests.rs"]
mod durability_tests;

static AUDIT_CHAIN_HMAC_KEY: OnceLock<Zeroizing<[u8; 32]>> = OnceLock::new();

#[derive(Clone, Debug)]
pub struct AuditActor {
    pub user_id: String,
    pub ip_address: Option<String>,
    pub user_agent: Option<String>,
    pub api_key_id: Option<String>,
    pub api_key_name: Option<String>,
}

impl AuditActor {
    pub fn from_auth_user(auth_user: &AuthUser) -> Self {
        Self {
            user_id: auth_user.user_id.to_string(),
            ip_address: auth_user.ip_address.clone(),
            user_agent: auth_user.user_agent.clone(),
            api_key_id: auth_user.api_key_id.clone(),
            api_key_name: auth_user.api_key_name.clone(),
        }
    }
}

pub fn init_audit_chain_hmac_key(key: Zeroizing<[u8; 32]>) {
    if AUDIT_CHAIN_HMAC_KEY.set(key).is_err() {
        tracing::warn!("audit-chain HMAC key was already initialized");
    }
}

pub fn audit_chain_hmac_key() -> Option<&'static [u8]> {
    AUDIT_CHAIN_HMAC_KEY.get().map(|key| key.as_ref())
}

/// Keyed, domain-separated fingerprint for persisted caller-supplied material.
///
/// The audit-chain key stays process-local; callers must never substitute an
/// unkeyed digest when it has not been initialized.
pub(crate) fn keyed_fingerprint(
    key: Option<&[u8]>,
    domain: &[u8],
    material: &[u8],
) -> Option<String> {
    let key = key?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(b"nyxid-");
    mac.update(domain);
    mac.update(b"\0");
    mac.update(material);
    Some(hex::encode(mac.finalize().into_bytes()))
}

/// Fire-and-forget audit log entry.
///
/// Spawns a background task to write the audit record so that the calling
/// handler is not blocked by the database write. Errors are logged but
/// do not propagate.
#[allow(clippy::too_many_arguments)]
pub fn log_async(
    db: mongodb::Database,
    user_id: Option<String>,
    event_type: String,
    event_data: Option<serde_json::Value>,
    ip_address: Option<String>,
    user_agent: Option<String>,
    api_key_id: Option<String>,
    api_key_name: Option<String>,
) {
    let entry = build_audit_entry(
        user_id,
        event_type.clone(),
        event_data,
        ip_address,
        user_agent,
        api_key_id,
        api_key_name,
    );
    super::shutdown::process().spawn_cleanup(async move {
        let _ = write_audit_entry(db, entry, event_type).await;
    });
}

/// Fire-and-forget audit log entry attributed to an authenticated request.
///
/// Pulls user_id, IP, User-Agent, and API key identity from `AuthUser` so
/// every audit record carries consistent forensic context. Prefer this over
/// `log_async` when the call site already has an `AuthUser` extractor.
pub fn log_for_user(
    db: mongodb::Database,
    auth_user: &AuthUser,
    event_type: impl Into<String>,
    event_data: Option<serde_json::Value>,
) {
    log_async(
        db,
        Some(auth_user.user_id.to_string()),
        event_type.into(),
        event_data,
        auth_user.ip_address.clone(),
        auth_user.user_agent.clone(),
        auth_user.api_key_id.clone(),
        auth_user.api_key_name.clone(),
    );
}

/// Awaitable system-attributed audit entry (no acting user). Used where the
/// caller needs completion ordering, e.g. billing-ledger head anchoring.
pub async fn log_system_event(
    db: mongodb::Database,
    event_type: impl Into<String>,
    event_data: Option<serde_json::Value>,
) -> Result<(), mongodb::error::Error> {
    let event_type = event_type.into();
    let entry = build_audit_entry(None, event_type.clone(), event_data, None, None, None, None);
    write_audit_entry(db, entry, event_type).await
}

/// Awaitable actor-attributed audit entry. Callers that require ordering may
/// await this directly; audit persistence remains best-effort to the business
/// operation and errors must not expose event details to clients.
pub async fn log_actor_event(
    db: mongodb::Database,
    actor: &AuditActor,
    event_type: impl Into<String>,
    event_data: Option<serde_json::Value>,
) -> Result<(), mongodb::error::Error> {
    let event_type = event_type.into();
    let entry = build_audit_entry(
        Some(actor.user_id.clone()),
        event_type.clone(),
        event_data,
        actor.ip_address.clone(),
        actor.user_agent.clone(),
        actor.api_key_id.clone(),
        actor.api_key_name.clone(),
    );
    write_audit_entry(db, entry, event_type).await
}

/// An admin policy change and its metadata audit commit atomically.
pub async fn log_actor_event_in_session(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    key: &[u8],
    actor: &AuditActor,
    event_type: &str,
    event_data: serde_json::Value,
) -> crate::errors::AppResult<()> {
    let entry = build_audit_entry(
        Some(actor.user_id.clone()),
        event_type.into(),
        Some(event_data),
        actor.ip_address.clone(),
        actor.user_agent.clone(),
        actor.api_key_id.clone(),
        actor.api_key_name.clone(),
    );
    audit_chain_service::append_chained_entry_in_session(db, session, entry, key).await
}

/// Provider/background effects can require the same atomic chained audit as
/// owner mutations without claiming that a human performed the effect.
pub async fn log_system_event_in_session(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    key: &[u8],
    event_type: &str,
    event_data: serde_json::Value,
) -> crate::errors::AppResult<()> {
    let entry = build_audit_entry(
        None,
        event_type.into(),
        Some(event_data),
        None,
        None,
        None,
        None,
    );
    audit_chain_service::append_chained_entry_in_session(db, session, entry, key).await
}

/// Append business metadata in the caller's transaction, using the process audit key.
pub async fn log_actor_event_in_transaction(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    actor: &AuditActor,
    event_type: &str,
    event_data: serde_json::Value,
) -> crate::errors::AppResult<()> {
    if let Some(key) = audit_chain_hmac_key() {
        return log_actor_event_in_session(db, session, key, actor, event_type, event_data).await;
    }
    // Match the existing pre-initialization behavior of write_audit_entry.
    let entry = build_audit_entry(
        Some(actor.user_id.clone()),
        event_type.into(),
        Some(event_data),
        actor.ip_address.clone(),
        actor.user_agent.clone(),
        actor.api_key_id.clone(),
        actor.api_key_name.clone(),
    );
    tracing::warn!(
        event_type,
        "audit-chain HMAC key is not initialized; writing legacy unchained audit entry"
    );
    db.collection::<AuditLog>(AUDIT_LOG)
        .insert_one(entry)
        .session(session)
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_audit_entry(
    user_id: Option<String>,
    event_type: String,
    event_data: Option<serde_json::Value>,
    ip_address: Option<String>,
    user_agent: Option<String>,
    api_key_id: Option<String>,
    api_key_name: Option<String>,
) -> AuditLog {
    AuditLog {
        id: Uuid::new_v4().to_string(),
        user_id,
        event_type,
        event_data: crate::turn_trace::audit_data(event_data),
        ip_address,
        user_agent,
        api_key_id,
        api_key_name,
        seq: None,
        prev_hash: None,
        entry_hash: None,
        created_at: Utc::now(),
    }
}

async fn write_audit_entry(
    db: mongodb::Database,
    entry: AuditLog,
    event_type: String,
) -> Result<(), mongodb::error::Error> {
    let result = if let Some(key) = audit_chain_hmac_key() {
        audit_chain_service::append_chained_entry(&db, entry, key).await
    } else {
        tracing::warn!(
            event_type = %event_type,
            "audit-chain HMAC key is not initialized; writing legacy unchained audit entry"
        );
        match db
            .collection::<AuditLog>(AUDIT_LOG)
            .insert_one(&entry)
            .await
        {
            Ok(_) => Ok(entry),
            Err(error) => Err(error),
        }
    };
    if let Err(e) = &result {
        tracing::error!(event_type = %event_type, error = %e, "Failed to write audit log");
    }
    #[cfg(test)]
    if let Ok(inserted) = &result {
        notify_test_audit_write(inserted);
    }
    result.map(|_| ())
}

#[cfg(test)]
struct AuditWriteWatcher {
    event_type: String,
    pending_credential_id: Option<String>,
    user_id: Option<String>,
    sender: tokio::sync::oneshot::Sender<String>,
}

#[cfg(test)]
static AUDIT_WRITE_WATCHERS: OnceLock<Mutex<Vec<AuditWriteWatcher>>> = OnceLock::new();

#[cfg(test)]
fn audit_write_watchers() -> &'static Mutex<Vec<AuditWriteWatcher>> {
    AUDIT_WRITE_WATCHERS.get_or_init(|| Mutex::new(Vec::new()))
}

#[cfg(test)]
pub(crate) fn notify_on_audit_write(
    event_type: impl Into<String>,
    pending_credential_id: Option<String>,
) -> tokio::sync::oneshot::Receiver<String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    audit_write_watchers()
        .lock()
        .expect("audit watcher mutex")
        .push(AuditWriteWatcher {
            event_type: event_type.into(),
            pending_credential_id,
            user_id: None,
            sender,
        });
    receiver
}

#[cfg(test)]
pub(crate) fn notify_on_audit_write_for_user(
    event_type: impl Into<String>,
    user_id: impl Into<String>,
) -> tokio::sync::oneshot::Receiver<String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    audit_write_watchers()
        .lock()
        .expect("audit watcher mutex")
        .push(AuditWriteWatcher {
            event_type: event_type.into(),
            pending_credential_id: None,
            user_id: Some(user_id.into()),
            sender,
        });
    receiver
}

#[cfg(test)]
fn notify_test_audit_write(entry: &AuditLog) {
    let pending_credential_id = entry
        .event_data
        .as_ref()
        .and_then(|event_data| event_data.get("pending_credential_id"))
        .or_else(|| {
            entry
                .event_data
                .as_ref()
                .and_then(|event_data| event_data.get("fanout_id"))
        })
        .and_then(serde_json::Value::as_str);
    let mut watchers = audit_write_watchers().lock().expect("audit watcher mutex");
    let mut index = 0;
    while index < watchers.len() {
        let watcher = &watchers[index];
        let pending_matches = match watcher.pending_credential_id.as_deref() {
            Some(expected) => pending_credential_id == Some(expected),
            None => true,
        };
        let user_matches = match watcher.user_id.as_deref() {
            Some(expected) => entry.user_id.as_deref() == Some(expected),
            None => true,
        };
        if watcher.event_type == entry.event_type && pending_matches && user_matches {
            let watcher = watchers.swap_remove(index);
            let _ = watcher.sender.send(entry.id.clone());
        } else {
            index += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT_LOG};
    use crate::models::node_pending_credential::RemoteCryptoState;
    use crate::services::rci_audit_service::{
        RciAuditDelivery, RciAuditEventKind, RciAuditSubject, rci_event_data,
    };
    use crate::test_utils::{connect_test_database, test_auth_user};
    use chrono::Duration;
    use futures::TryStreamExt;

    #[tokio::test]
    async fn write_audit_entry_inserts_audit_entry() {
        let Some(db) = connect_test_database("audit_log_async").await else {
            return;
        };

        let turn_id = Uuid::new_v4().to_string();
        let context = crate::turn_trace::TurnContext::for_turn(&turn_id);
        let entry = crate::turn_trace::scope(context, async {
            build_audit_entry(
                Some("user-123".to_string()),
                "test_event".to_string(),
                Some(serde_json::json!({"key": "value"})),
                Some("127.0.0.1".to_string()),
                Some("test-agent".to_string()),
                None,
                None,
            )
        })
        .await;
        write_audit_entry(db.clone(), entry, "test_event".to_string())
            .await
            .expect("write audit entry");

        let entries: Vec<AuditLog> = db
            .collection::<AuditLog>(AUDIT_LOG)
            .find(mongodb::bson::doc! { "event_type": "test_event" })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();

        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(entry.user_id.as_deref(), Some("user-123"));
        assert_eq!(entry.event_type, "test_event");
        assert_eq!(entry.ip_address.as_deref(), Some("127.0.0.1"));
        assert_eq!(entry.user_agent.as_deref(), Some("test-agent"));
        assert!(entry.api_key_id.is_none());
        assert!(entry.api_key_name.is_none());
        assert_eq!(entry.event_data.as_ref().unwrap()["turn_id"], turn_id);
        assert_eq!(entry.event_data.as_ref().unwrap()["key"], "value");
        let key = audit_chain_hmac_key().expect("test database initializes the audit key");
        let report = audit_chain_service::verify_chain(&db, key, None, None, None)
            .await
            .unwrap();
        assert_eq!(report.status, audit_chain_service::AuditChainStatus::Ok);
        assert_eq!(report.checked_count, 1);

        db.collection::<AuditLog>(AUDIT_LOG)
            .update_one(
                mongodb::bson::doc! {"_id": &entry.id},
                mongodb::bson::doc! {"$set": {"event_data.turn_id": Uuid::new_v4().to_string()}},
            )
            .await
            .unwrap();
        let report = audit_chain_service::verify_chain(&db, key, None, None, None)
            .await
            .unwrap();
        assert_eq!(report.status, audit_chain_service::AuditChainStatus::Broken);
        assert_eq!(
            report.break_info.unwrap().break_kind,
            audit_chain_service::AuditChainBreakKind::HashMismatch
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn write_audit_entry_with_api_key_fields() {
        let Some(db) = connect_test_database("audit_log_apikey").await else {
            return;
        };

        let entry = build_audit_entry(
            Some("user-456".to_string()),
            "proxy_request".to_string(),
            None,
            None,
            None,
            Some("key-id-1".to_string()),
            Some("my-agent".to_string()),
        );
        write_audit_entry(db.clone(), entry, "proxy_request".to_string())
            .await
            .expect("write audit entry");

        let entries: Vec<AuditLog> = db
            .collection::<AuditLog>(AUDIT_LOG)
            .find(mongodb::bson::doc! { "event_type": "proxy_request" })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();

        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].api_key_id.as_deref(), Some("key-id-1"));
        assert_eq!(entries[0].api_key_name.as_deref(), Some("my-agent"));
    }

    #[tokio::test]
    async fn audit_entry_for_user_extracts_auth_user_fields() {
        let Some(db) = connect_test_database("audit_log_for_user").await else {
            return;
        };

        let mut auth = test_auth_user("550e8400-e29b-41d4-a716-446655440099");
        auth.ip_address = Some("10.0.0.1".to_string());
        auth.user_agent = Some("Mozilla/5.0".to_string());
        auth.api_key_id = Some("ak-1".to_string());
        auth.api_key_name = Some("agent-name".to_string());

        let entry = build_audit_entry(
            Some(auth.user_id.to_string()),
            "user_action".to_string(),
            Some(serde_json::json!({"detail": "test"})),
            auth.ip_address.clone(),
            auth.user_agent.clone(),
            auth.api_key_id.clone(),
            auth.api_key_name.clone(),
        );
        write_audit_entry(db.clone(), entry, "user_action".to_string())
            .await
            .expect("write audit entry");

        let entries: Vec<AuditLog> = db
            .collection::<AuditLog>(AUDIT_LOG)
            .find(mongodb::bson::doc! { "event_type": "user_action" })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();

        assert_eq!(entries.len(), 1);
        let entry = &entries[0];
        assert_eq!(
            entry.user_id.as_deref(),
            Some("550e8400-e29b-41d4-a716-446655440099")
        );
        assert_eq!(entry.ip_address.as_deref(), Some("10.0.0.1"));
        assert_eq!(entry.user_agent.as_deref(), Some("Mozilla/5.0"));
        assert_eq!(entry.api_key_id.as_deref(), Some("ak-1"));
        assert_eq!(entry.api_key_name.as_deref(), Some("agent-name"));
    }

    fn test_rci_subject() -> RciAuditSubject {
        let now = Utc::now();
        RciAuditSubject {
            node_id: "node-audit".to_string(),
            pending_credential_id: "pending-audit".to_string(),
            service_slug: "openclaw".to_string(),
            owner_user_id: "owner-audit".to_string(),
            remote_state: Some(RemoteCryptoState::PubkeyPosted),
            fan_out: false,
            generation: None,
            pending_created_at: now - Duration::minutes(5),
            pending_expires_at: now + Duration::minutes(55),
            ciphertext_queued_at: Some(now - Duration::minutes(1)),
            ciphertext_expires_at: Some(now + Duration::minutes(14)),
        }
    }

    async fn insert_rci_event(db: &mongodb::Database, kind: RciAuditEventKind) -> AuditLog {
        let event_type = kind.event_type().to_string();
        let entry = build_audit_entry(
            Some("owner-audit".to_string()),
            event_type.clone(),
            Some(rci_event_data(&test_rci_subject(), kind, Utc::now())),
            Some("127.0.0.1".to_string()),
            Some("test-agent".to_string()),
            None,
            None,
        );
        write_audit_entry(db.clone(), entry.clone(), event_type.clone())
            .await
            .expect("insert RCI audit entry");

        db.collection::<AuditLog>(AUDIT_LOG)
            .find_one(mongodb::bson::doc! { "_id": &entry.id })
            .await
            .expect("query audit entry")
            .expect("audit entry exists")
    }

    #[tokio::test]
    async fn audit_no_plaintext_in_any_event() {
        let Some(db) = connect_test_database("audit_no_plaintext_any_event").await else {
            return;
        };

        let kinds = [
            RciAuditEventKind::PubkeyPosted,
            RciAuditEventKind::CiphertextReceived,
            RciAuditEventKind::CiphertextForwarded {
                delivery: RciAuditDelivery::OnlineForward,
            },
            RciAuditEventKind::CiphertextQueued {
                delivery: RciAuditDelivery::OfflineQueue,
                node_offline: true,
            },
            RciAuditEventKind::CiphertextReplayed {
                delivery: RciAuditDelivery::QueuedReplay,
            },
            RciAuditEventKind::DecryptSucceeded,
            RciAuditEventKind::Consumed,
            RciAuditEventKind::Declined {
                reason_present: true,
            },
            RciAuditEventKind::Canceled,
            RciAuditEventKind::Expired,
        ];

        for kind in kinds {
            let entry = insert_rci_event(&db, kind).await;
            let audit_json = serde_json::to_string(&entry).expect("serialize audit log");
            for forbidden in [
                "super-secret-plaintext-fixture",
                "ciphertext-fixture",
                "nonce-fixture",
                "admin-pubkey-fixture",
                "node-pubkey-fixture",
                "hash-fixture",
                "fingerprint-fixture",
                "field-name-fixture",
                "target-url-fixture",
            ] {
                assert!(!audit_json.contains(forbidden), "{forbidden}");
            }
        }
    }

    #[tokio::test]
    async fn audit_no_plaintext_in_error_log() {
        let Some(db) = connect_test_database("audit_no_plaintext_error_event").await else {
            return;
        };

        let kinds = [
            RciAuditEventKind::DecryptFailed,
            RciAuditEventKind::VersionUnsupported,
            RciAuditEventKind::CiphertextTooLarge,
            RciAuditEventKind::PubkeyAwaiting,
            RciAuditEventKind::QueueFull,
            RciAuditEventKind::CiphertextQueued {
                delivery: RciAuditDelivery::OfflineQueue,
                node_offline: true,
            },
        ];

        for kind in kinds {
            let entry = insert_rci_event(&db, kind).await;
            let event_data = entry.event_data.expect("event data");
            let object = event_data.as_object().expect("event data object");
            assert!(object.get("error_code").is_some(), "{kind:?}");
            assert!(object.get("error_kind").is_some(), "{kind:?}");
            for forbidden_key in [
                "plaintext",
                "secret",
                "ciphertext",
                "nonce",
                "node_pubkey",
                "admin_pubkey",
                "hash",
                "fingerprint",
                "length",
                "bytes",
                "target_url",
                "field_name",
                "raw_node_error",
                "raw_decline_reason",
            ] {
                assert!(
                    !object.contains_key(forbidden_key),
                    "{kind:?}: {forbidden_key}"
                );
            }
            let audit_json = event_data.to_string();
            for forbidden in [
                "super-secret-plaintext-fixture",
                "ciphertext-fixture",
                "nonce-fixture",
                "admin-pubkey-fixture",
                "node-pubkey-fixture",
                "raw-node-error-fixture",
            ] {
                assert!(!audit_json.contains(forbidden), "{forbidden}");
            }
        }
    }
}

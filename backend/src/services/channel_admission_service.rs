//! Inbound admission shares the coordination store and commits with metadata.

use super::coordination_service::{EventDedupClaim, EventDedupClaimResult, EventDedupStore};
use crate::errors::{AppError, AppResult};
#[cfg(test)]
use crate::models::channel_message::COLLECTION_NAME;
use crate::models::channel_message::ChannelMessage;
use crate::models::coordination::EVENT_DEDUP_COLLECTION_NAME;
use bson::{Document, doc};

use super::channel_platform::PlatformAdapter;

struct AdmissionKey<'a> {
    namespace: &'static str,
    scope: String,
    event: &'a str,
}

fn admission_key<'a>(
    adapter: &dyn PlatformAdapter,
    message: &'a ChannelMessage,
) -> AppResult<AdmissionKey<'a>> {
    let (namespace, event) = message
        .platform_message_id
        .as_deref()
        .filter(|_| adapter.platform_id() == message.platform)
        .and_then(|event| {
            adapter.inbound_identity(event, message.activity.as_ref().map(|a| a.kind.as_str()))
        })
        .ok_or_else(|| AppError::ValidationError("Invalid channel message identity".into()))?;
    let scope = serde_json::to_string(&(&message.channel_bot_id, &message.user_id))
        .map_err(|_| AppError::Internal("Unable to encode message admission".into()))?;
    Ok(AdmissionKey {
        namespace,
        scope,
        event,
    })
}

impl AdmissionKey<'_> {
    async fn claim(&self, db: &mongodb::Database) -> AppResult<EventDedupClaimResult> {
        EventDedupStore::claim(
            db,
            self.namespace,
            &self.scope,
            self.event,
            std::time::Duration::from_secs(30),
        )
        .await
    }

    async fn committed(&self, db: &mongodb::Database) -> AppResult<bool> {
        EventDedupStore::is_committed(db, self.namespace, &self.scope, self.event).await
    }
}

pub(crate) async fn admit(
    db: &mongodb::Database,
    claim: &EventDedupClaim,
    message: &ChannelMessage,
) -> AppResult<bool> {
    admit_fenced(db, claim, message, None).await
}

async fn admit_fenced(
    db: &mongodb::Database,
    claim: &EventDedupClaim,
    message: &ChannelMessage,
    fence: Option<&super::discord_gateway::Fence>,
) -> AppResult<bool> {
    let result: Result<bool, mongodb::error::Error> = async {
        let mut session = db.client().start_session().await?;
        session.start_transaction().write_concern(mongodb::options::WriteConcern::majority()).and_run(
            (db.clone(), claim.clone(), message.clone(), fence.cloned()),
            |session, (db, claim, message, fence)| {
                Box::pin(async move {
                    if let Some(fence) = fence
                        && !fence.touch(db, session).await? { return Ok(false); }
                    // Contend with accepted personal erasure/account closure,
                    // including a webhook authenticated before that transition.
                    // A dedup claim alone conveys no current owner authority.
                    let owner = db.collection::<Document>(crate::models::user::COLLECTION_NAME)
                        .update_one(
                            doc! {"_id":&message.user_id,"is_active":true,"platform_personal_deleting":{"$ne":true}},
                            doc! {"$inc":{"channel_metadata_admission_revision":1_i64}},
                        ).session(&mut *session).await?;
                    if owner.matched_count != 1 { return Ok(false); }
                    let mut meta_grant = None;
                    if let Some(authority) = &message.meta_authority {
                        let bot = db.collection::<Document>(crate::models::channel_bot::COLLECTION_NAME).update_one(
                            doc! {"_id":&message.channel_bot_id,"user_id":&message.user_id,"is_active":true,"meta_binding.generation":authority.generation,"meta_binding.subscription":"active"},
                            doc! {"$inc":{"meta_admission_revision":1_i64}},
                        ).session(&mut *session).await?;
                        if bot.matched_count != 1 {return Ok(false);}
                        let live = db.collection::<crate::models::channel_bot::ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
                            .find_one(doc! {"_id":&message.channel_bot_id}).session(&mut *session).await?
                            .ok_or_else(||mongodb::error::Error::custom("Meta admission parent is unavailable"))?;
                        if authority.grant_id.as_ref().is_some_and(|grant|live.meta_binding.as_ref().is_none_or(|binding|&binding.grant_id != grant)) {return Ok(false);}
                        // Preserve MongoDB's transient transaction label when Pages share the administrator fence.
                        meta_grant = Some(super::api_key_mutation_service::transaction_result(
                            super::channel_meta_service::scopes::fence_current(db, session, &live).await
                        )?);
                        let chat = message.platform_conversation_id.as_deref().unwrap_or_default();
                        let control = db.collection::<Document>(super::channel_adapters::meta::CONTROLS).update_one(
                            doc! {"identity_key":format!("{}:{chat}",message.channel_bot_id.as_deref().unwrap_or_default()),
                                "controlled":true,"generation":authority.generation,
                                "$and":[super::channel_adapters::meta::control_scope(live.meta_binding.as_ref().ok_or_else(||mongodb::error::Error::custom("Meta binding unavailable"))?)]},
                            doc! {"$inc":{"admission_revision":1_i64}},
                        ).session(&mut *session).await?;
                        if control.matched_count != 1 {return Ok(false);}
                    }
                    let mut committed = doc! {"state":"committed", "updated_at":"$$NOW", "expires_at":{"$dateAdd":{"startDate":"$$NOW", "unit":"day", "amount":30}}};
                    if message.meta_authority.is_some() {
                        committed.insert("channel_bot_id", doc! {"$literal": &message.channel_bot_id});
                        committed.insert("meta_grant_id",doc! {"$literal":meta_grant.as_ref().map(|grant|grant.grant_id.as_str())});
                    }
                    let fenced = db.collection::<Document>(EVENT_DEDUP_COLLECTION_NAME)
                        .update_one(
                            doc! {"_id":&claim.id, "claim_id":&claim.claim_id, "state":"claimed", "$expr":{"$gt":["$expires_at", "$$NOW"]}},
                            vec![doc! {"$set":committed}],
                        ).session(&mut *session).await?;
                    if fenced.matched_count != 1 { return Ok(false); }
                    let existing = db.collection::<ChannelMessage>(super::channel_activity_service::collection(message))
                        .find_one(doc! {
                            "channel_bot_id":&message.channel_bot_id, "user_id":&message.user_id,
                            "platform":&message.platform, "direction":"inbound", "platform_message_id":&message.platform_message_id,
                        }).session(&mut *session).await?;
                    if existing.is_some() { return Ok(false); }
                    super::api_key_mutation_service::transaction_result(
                        super::channel_guest_access::relay::bind_in_session(db, session, message).await,
                    )?;
                    if let Some(grant) = meta_grant {
                        let mut stored=bson::to_document(message).map_err(mongodb::error::Error::custom)?;
                        stored.insert("meta_grant",bson::to_bson(&grant).map_err(mongodb::error::Error::custom)?);
                        db.collection::<Document>(super::channel_activity_service::collection(message)).insert_one(stored).session(&mut *session).await?;
                    } else {
                        db.collection::<ChannelMessage>(super::channel_activity_service::collection(message))
                            .insert_one(&*message).session(&mut *session).await?;
                    }
                    Ok(true)
                })
            },
        ).await
    }.await;
    if result.is_err() {
        // This predicate can only delete an uncommitted claim. Metadata and the
        // committed state are atomic, including an uncertain transaction result.
        let _ = EventDedupStore::release(db, claim).await;
    }
    result.map_err(super::api_key_mutation_service::map_transaction_error)
}

pub(crate) async fn store_atomic(
    adapter: &dyn PlatformAdapter,
    db: &mongodb::Database,
    message: ChannelMessage,
) -> AppResult<Option<ChannelMessage>> {
    match admission_key(adapter, &message)?.claim(db).await? {
        EventDedupClaimResult::Duplicate => Ok(None),
        EventDedupClaimResult::Claimed(claim) => {
            Ok(admit(db, &claim, &message).await?.then_some(message))
        }
    }
}

/// A poll can skip a routed item only after durable admission. A competing
/// claim and a failed transaction fence can both leave no committed marker.
pub(crate) async fn store_polled(
    adapter: &dyn PlatformAdapter,
    db: &mongodb::Database,
    message: ChannelMessage,
) -> AppResult<Option<ChannelMessage>> {
    let key = admission_key(adapter, &message)?;
    if let EventDedupClaimResult::Claimed(claim) = key.claim(db).await? {
        if admit(db, &claim, &message).await? {
            return Ok(Some(message));
        }
        let _ = EventDedupStore::release(db, &claim).await;
    }
    if key.committed(db).await? {
        Ok(None)
    } else {
        Err(AppError::ChannelPlatformError(
            "Channel poll admission pending".into(),
        ))
    }
}

pub(crate) async fn store_gateway(
    adapter: &dyn PlatformAdapter,
    db: &mongodb::Database,
    message: ChannelMessage,
    fence: &super::discord_gateway::Fence,
) -> AppResult<Option<ChannelMessage>> {
    if message.platform != "discord"
        || message.channel_bot_id.as_deref() != Some(&fence.bot.id)
        || message.user_id != fence.bot.user_id
    {
        return Err(AppError::ValidationError(
            "Discord Gateway admission scope mismatch".into(),
        ));
    }
    let key = admission_key(adapter, &message)?;
    match key.claim(db).await? {
        EventDedupClaimResult::Duplicate => {
            if key.committed(db).await? {
                Ok(None)
            } else {
                Err(AppError::ChannelPlatformError(
                    "Discord Gateway admission pending; retain resume cursor".into(),
                ))
            }
        }
        EventDedupClaimResult::Claimed(claim) => {
            if admit_fenced(db, &claim, &message, Some(fence)).await? {
                Ok(Some(message))
            } else if key.committed(db).await? {
                Ok(None)
            } else {
                // A stale holder or expired admission claim is not delivery.
                // Releasing only this claim lets the successor retry immediately.
                let _ = EventDedupStore::release(db, &claim).await;
                Err(AppError::ChannelBotInactive(
                    "Discord Gateway admission fence lost".into(),
                ))
            }
        }
    }
}

#[cfg(test)]
pub(crate) async fn store_discord(
    db: &mongodb::Database,
    message: ChannelMessage,
    fence: &super::discord_gateway::Fence,
) -> AppResult<Option<ChannelMessage>> {
    store_gateway(
        &super::channel_adapters::discord::DiscordAdapter::default(),
        db,
        message,
        fence,
    )
    .await
}

#[cfg(test)]
fn test_adapter(message: &ChannelMessage) -> Box<dyn PlatformAdapter> {
    super::channel_adapters::resolve_adapter(
        &message.platform,
        &std::sync::Arc::new(super::provider_token_exchange_service::TokenExchangeCache::new()),
    )
    .unwrap()
}

#[cfg(test)]
pub(crate) async fn claim(
    db: &mongodb::Database,
    message: &ChannelMessage,
) -> AppResult<EventDedupClaimResult> {
    admission_key(test_adapter(message).as_ref(), message)?
        .claim(db)
        .await
}

#[cfg(test)]
pub(crate) async fn store(
    db: &mongodb::Database,
    message: ChannelMessage,
) -> AppResult<Option<ChannelMessage>> {
    store_atomic(test_adapter(&message).as_ref(), db, message).await
}

pub(super) async fn fence_owner(
    db: &mongodb::Database,
    tx: &mut mongodb::ClientSession,
    owner: &str,
) -> AppResult<bool> {
    let result = db
        .collection::<Document>(crate::models::user::COLLECTION_NAME)
        .update_one(
            doc! {"_id": owner, "is_active": true, "platform_personal_deleting": {"$ne": true}},
            doc! {"$inc": {"channel_metadata_admission_revision": 1_i64}},
        )
        .session(tx)
        .await?;
    Ok(result.matched_count == 1)
}

/// Platforms with their own duplicate/lifecycle protocol still need the same
/// live-owner write fence. This path adds no new event deduplication semantics.
pub(crate) async fn store_current_owner(
    db: &mongodb::Database,
    message: ChannelMessage,
) -> AppResult<Option<ChannelMessage>> {
    store_owner_message(db, message, None).await
}

pub(super) async fn store_owner_message(
    db: &mongodb::Database,
    message: ChannelMessage,
    manager_claim: Option<EventDedupClaim>,
) -> AppResult<Option<ChannelMessage>> {
    // Concurrent deliveries contend on the same live-owner fence. Retry only
    // definitely aborted DB work; callback I/O stays outside this transaction.
    let context = OwnerAdmission {
        db: db.clone(),
        message,
        manager_claim,
        inserted: std::sync::atomic::AtomicBool::new(false),
    };
    run_owner_admission(&context).await
}

struct OwnerAdmission {
    db: mongodb::Database,
    message: ChannelMessage,
    manager_claim: Option<EventDedupClaim>,
    // Local to this one invocation. Never recover a different request's send.
    inserted: std::sync::atomic::AtomicBool,
}

async fn run_owner_admission(context: &OwnerAdmission) -> AppResult<Option<ChannelMessage>> {
    super::transaction_service::run_db_only(&context.db, context, |tx, context| {
        Box::pin(async move {
            let OwnerAdmission {
                db,
                message,
                manager_claim,
                inserted,
            } = context;
            if let Some(claim) = manager_claim {
                match commit_manager_update(
                    db,
                    tx,
                    claim,
                    message,
                    inserted.load(std::sync::atomic::Ordering::Relaxed),
                )
                .await?
                {
                    ManagerUpdate::New => {}
                    ManagerUpdate::Duplicate => return Ok(None),
                    ManagerUpdate::Recovered(stored) => return Ok(Some(*stored)),
                }
            }
            // A closed owner is a terminal refusal. Keep the manager receipt
            // in the transaction, without binding a guest or storing a message.
            if !fence_owner(db, tx, &message.user_id).await? {
                return Ok(None);
            }
            if message.telegram_media_callback.is_some()
                && super::telegram_media_notice::closed_in_session(db, tx, message).await?
            {
                return Ok(None);
            }
            super::channel_guest_access::relay::bind_in_session(db, tx, message).await?;
            db.collection::<ChannelMessage>(super::channel_activity_service::collection(message))
                .insert_one(message)
                .session(&mut *tx)
                .await?;
            inserted.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(Some(message.clone()))
        })
    })
    .await
}

pub(super) const MANAGER_RECEIPT_DAYS: i64 = 30;

enum ManagerUpdate {
    New,
    Duplicate,
    Recovered(Box<ChannelMessage>),
}

async fn commit_manager_update(
    db: &mongodb::Database,
    tx: &mut mongodb::ClientSession,
    claim: &EventDedupClaim,
    message: &ChannelMessage,
    inserted: bool,
) -> AppResult<ManagerUpdate> {
    let collection = super::channel_activity_service::collection(message);
    let result = db.collection::<Document>(EVENT_DEDUP_COLLECTION_NAME)
        .update_one(
            doc! {"_id": &claim.id, "claim_id": &claim.claim_id, "state": "claimed",
                "$expr": {"$gt": ["$expires_at", "$$NOW"]}},
            vec![doc! {"$set": {"state":"committed", "updated_at":"$$NOW",
                "expires_at":{"$dateAdd":{"startDate":"$$NOW","unit":"day","amount":MANAGER_RECEIPT_DAYS}}}}],
        ).session(&mut *tx).await?;
    if result.matched_count != 1 {
        // A repeated closure can observe its own successful commit. Only the
        // original pre-dispatch invocation has both this claim and insert proof.
        if inserted
            && db
                .collection::<Document>(EVENT_DEDUP_COLLECTION_NAME)
                .find_one(
                    doc! {"_id": &claim.id, "claim_id": &claim.claim_id, "state": "committed",
                    "$expr": {"$gt": ["$expires_at", "$$NOW"]}},
                )
                .projection(doc! {"_id":1})
                .session(&mut *tx)
                .await?
                .is_some()
            && let Some(stored) = db
                .collection::<ChannelMessage>(collection)
                .find_one(
                    doc! {"_id":&message.id, "channel_bot_id":&message.channel_bot_id,
                    "user_id":&message.user_id, "native_event_id":&message.native_event_id,
                    "direction":"inbound", "callback_status":"pending"},
                )
                .session(&mut *tx)
                .await?
        {
            return Ok(ManagerUpdate::Recovered(Box::new(stored)));
        }
        return Err(AppError::Conflict("Manager admission claim lost".into()));
    }
    #[cfg(test)]
    {
        use super::channel_inbound_service::{MANAGER_TEST, ManagerTest};
        match MANAGER_TEST.try_with(Clone::clone) {
            Ok(ManagerTest::Interrupt) => {
                return Err(mongodb::error::Error::from(std::io::Error::from(
                    std::io::ErrorKind::ConnectionReset,
                ))
                .into());
            }
            Ok(ManagerTest::Hold(entered, release)) => {
                entered.notify_one();
                release.notified().await;
            }
            _ => {}
        }
    }
    // An older replica may already have attempted this update without a receipt.
    // Telegram edits reuse the message ID, so also require the exact update ID.
    let mut filter = doc! {
        "channel_bot_id": &message.channel_bot_id, "user_id": &message.user_id,
        "platform": &message.platform, "direction": "inbound",
        "platform_conversation_id": &message.platform_conversation_id,
        "platform_message_id": &message.platform_message_id, "native_event_id": &message.native_event_id,
    };
    if collection == crate::models::channel_activity::NOTIFICATIONS_COLLECTION {
        let since = message.created_at - chrono::Duration::hours(48);
        filter.insert(
            "created_at",
            doc! {"$gte": bson::DateTime::from_chrono(since)},
        );
    }
    let prior = db
        .collection::<Document>(collection)
        .find_one(filter)
        .projection(doc! {"_id":1})
        .session(tx)
        .await?;
    Ok(if prior.is_none() {
        ManagerUpdate::New
    } else {
        ManagerUpdate::Duplicate
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn message(event: &str) -> ChannelMessage {
        super::super::channel_relay_service::inbound_metadata(
            "bot",
            "conversation",
            "owner",
            "whatsapp",
            &super::super::channel_platform::InboundMessage {
                embedded_attachments: Vec::new(),
                embedded_attachments_omitted: 0,
                platform_message_id: event.into(),
                conversation_id: "789".into(),
                conversation_type: "private".into(),
                sender_platform_id: "789".into(),
                sender_display_name: None,
                content_type: "text".into(),
                text: Some("private callback content".into()),
                attachments: vec![],
                reply_to_platform_message_id: None,
                thread_id: None,
                raw_data: serde_json::json!({"text":"private raw content"}),
            },
            "agent",
            &uuid::Uuid::new_v4().to_string(),
        )
    }
    #[test]
    fn inbound_identity_preserves_provider_namespaces_and_raw_ids() {
        let uuid = "12345678-1234-1234-1234-123456789ABC";
        for (platform, event, encrypted, expected) in [
            ("x", "000123", false, Some("x-inbound")),
            ("x", uuid, false, None),
            ("x", uuid, true, Some("x-chat-inbound")),
            ("x", "123", true, None),
            (
                "discord",
                "123456789012345678",
                false,
                Some("discord-inbound"),
            ),
            ("discord", "18446744073709551616", false, None),
            ("whatsapp", "wamid.1", false, Some("whatsapp-inbound")),
            ("whatsapp", "a b", false, None),
            ("messenger", "mid.1", false, Some("meta-inbox-inbound")),
            ("instagram", "", false, None),
            ("lark", "a b", false, Some("lark-inbound")),
            ("feishu", "", false, None),
            ("telegram", "123", false, None),
            ("telegram", "", false, None),
        ] {
            let mut incoming = message(event);
            incoming.platform = platform.into();
            if encrypted {
                incoming.activity = Some(crate::models::channel_activity::ActivityMetadata {
                    kind: "encrypted_chat".into(),
                    provider_event_type: String::new(),
                    content_availability: String::new(),
                    reply_supported: false,
                    occurred_at: None,
                });
            }
            let adapter = test_adapter(&incoming);
            let result = admission_key(adapter.as_ref(), &incoming);
            if let Some(namespace) = expected {
                let key = result.unwrap();
                assert_eq!(
                    (key.namespace, key.scope.as_str(), key.event),
                    (namespace, r#"["bot","owner"]"#, event)
                );
            } else {
                assert!(
                    matches!(result, Err(AppError::ValidationError(ref msg)) if msg == "Invalid channel message identity"),
                    "{platform}"
                );
            }
        }
    }

    async fn acquire(db: &mongodb::Database, message: &ChannelMessage) -> EventDedupClaim {
        seed_owner(db, &message.user_id).await;
        match claim(db, message).await.unwrap() {
            EventDedupClaimResult::Claimed(claim) => claim,
            EventDedupClaimResult::Duplicate => panic!("expected new claim"),
        }
    }

    async fn seed_owner(db: &mongodb::Database, owner: &str) {
        db.collection::<Document>(crate::models::user::COLLECTION_NAME)
            .update_one(
                doc! {"_id":owner},
                doc! {"$setOnInsert":{"is_active":true,"user_type":"person"}},
            )
            .upsert(true)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn manager_admission_repeated_transaction_recovers_only_its_own_insert() {
        let db = crate::test_utils::connect_transaction_test_database("manager_commit").await;
        let mut incoming = message("10");
        incoming.platform = "telegram".into();
        incoming.native_event_id = Some("9".into());
        seed_owner(&db, &incoming.user_id).await;
        let EventDedupClaimResult::Claimed(claim) = EventDedupStore::claim(
            &db,
            "telegram-manager-update",
            "100",
            "9",
            std::time::Duration::from_secs(30),
        )
        .await
        .unwrap() else {
            panic!("expected claim")
        };
        let mut context = OwnerAdmission {
            db: db.clone(),
            message: incoming,
            manager_claim: Some(claim),
            inserted: std::sync::atomic::AtomicBool::new(false),
        };
        // Model a successful commit whose response never reached the caller.
        let original = run_owner_admission(&context).await.unwrap().unwrap();
        let recovered = run_owner_admission(&context).await.unwrap().unwrap();
        assert_eq!(original.id, recovered.id);
        assert_eq!(
            db.collection::<Document>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
        context.message.id = uuid::Uuid::new_v4().to_string();
        assert!(run_owner_admission(&context).await.is_err());
        context.message.id = original.id;
        context.manager_claim.as_mut().unwrap().claim_id = uuid::Uuid::new_v4().to_string();
        assert!(run_owner_admission(&context).await.is_err());
    }

    #[tokio::test]
    async fn non_deduplicated_metadata_cannot_outlive_owner_fence() {
        let db =
            crate::test_utils::connect_transaction_test_database("channel_metadata_owner_fence")
                .await;
        let mut held = message("telegram-message");
        held.platform = "telegram".into();
        seed_owner(&db, &held.user_id).await;
        assert!(
            store_current_owner(&db, held.clone())
                .await
                .unwrap()
                .is_some()
        );
        held.id = uuid::Uuid::new_v4().to_string();
        db.collection::<Document>(crate::models::user::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&held.user_id},
                doc! {"$set":{"is_active":false,"platform_personal_deleting":true}},
            )
            .await
            .unwrap();
        assert!(
            store_current_owner(&db, held.clone())
                .await
                .unwrap()
                .is_none()
        );
        db.collection::<Document>(crate::models::user::COLLECTION_NAME)
            .delete_one(doc! {"_id":&held.user_id})
            .await
            .unwrap();
        assert!(store_current_owner(&db, held).await.unwrap().is_none());
        assert_eq!(
            db.collection::<Document>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_non_deduplicated_messages_retry_the_live_owner_fence() {
        let db = crate::test_utils::connect_transaction_test_database(
            "channel_metadata_concurrent_owner_fence",
        )
        .await;
        let mut inbound = message("telegram-message");
        inbound.platform = "telegram".into();
        seed_owner(&db, &inbound.user_id).await;
        let deliveries = 16;
        let start = std::sync::Arc::new(tokio::sync::Barrier::new(deliveries));
        let mut tasks = tokio::task::JoinSet::new();
        for _ in 0..deliveries {
            let db = db.clone();
            let start = start.clone();
            let mut inbound = inbound.clone();
            inbound.id = uuid::Uuid::new_v4().to_string();
            tasks.spawn(async move {
                start.wait().await;
                store_current_owner(&db, inbound).await
            });
        }
        while let Some(result) = tasks.join_next().await {
            assert!(result.unwrap().unwrap().is_some());
        }
        assert_eq!(
            db.collection::<Document>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            deliveries as u64,
            "every independent message must survive contention on its live owner"
        );
        let owner = db
            .collection::<Document>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {"_id": &inbound.user_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            owner
                .get_i64("channel_metadata_admission_revision")
                .unwrap(),
            deliveries as i64,
            "each admitted message must commit the owner fence exactly once"
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn held_claim_cannot_insert_metadata_after_owner_erasure_fence() {
        let db =
            crate::test_utils::connect_transaction_test_database("channel_admission_erasure").await;
        let message = message("wamid.before-erasure");
        let claim = acquire(&db, &message).await;
        let mut tx = db.client().start_session().await.unwrap();
        tx.start_transaction()
            .write_concern(mongodb::options::WriteConcern::majority())
            .await
            .unwrap();
        db.collection::<Document>(crate::models::user::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&message.user_id},
                doc! {"$set":{"is_active":false,"platform_personal_deleting":true}},
            )
            .session(&mut tx)
            .await
            .unwrap();
        super::super::transaction_service::commit(&mut tx)
            .await
            .unwrap();
        assert!(!admit(&db, &claim, &message).await.unwrap());
        assert_eq!(
            db.collection::<Document>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        db.collection::<Document>(crate::models::user::COLLECTION_NAME)
            .delete_one(doc! {"_id":&message.user_id})
            .await
            .unwrap();
        assert!(!admit(&db, &claim, &message).await.unwrap());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn expired_and_replaced_claim_holders_cannot_admit() {
        let db =
            crate::test_utils::connect_transaction_test_database("channel_admission_fence").await;
        let message = message("wamid.same");
        let old = acquire(&db, &message).await;
        db.collection::<Document>(EVENT_DEDUP_COLLECTION_NAME)
            .update_one(
                doc! {"_id":&old.id},
                doc! {"$set":{"expires_at":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        assert!(!admit(&db, &old, &message).await.unwrap());
        let new = acquire(&db, &message).await;
        assert!(!admit(&db, &old, &message).await.unwrap());
        assert!(!EventDedupStore::release(&db, &old).await.unwrap());
        assert_eq!(
            db.collection::<Document>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        assert!(admit(&db, &new, &message).await.unwrap());
        assert!(!EventDedupStore::release(&db, &new).await.unwrap());
        assert!(store(&db, message.clone()).await.unwrap().is_none());
        assert_eq!(
            db.collection::<Document>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn pre_admission_insert_failure_releases_only_uncommitted_claim() {
        let db =
            crate::test_utils::connect_transaction_test_database("channel_admission_failure").await;
        let collision = message("wamid.existing");
        seed_owner(&db, &collision.user_id).await;
        db.collection::<ChannelMessage>(COLLECTION_NAME)
            .insert_one(&collision)
            .await
            .unwrap();
        let mut incoming = message("wamid.new");
        incoming.id = collision.id.clone();
        assert!(store(&db, incoming.clone()).await.is_err());
        assert_eq!(
            db.collection::<Document>(EVENT_DEDUP_COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        incoming.id = uuid::Uuid::new_v4().to_string();
        assert!(store(&db, incoming).await.unwrap().is_some());
        assert_eq!(
            db.collection::<Document>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            2
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn legacy_metadata_is_rechecked_under_claim_and_tenant_scoped() {
        let db =
            crate::test_utils::connect_transaction_test_database("channel_admission_legacy").await;
        let incoming = message("wamid.legacy");
        let claim = acquire(&db, &incoming).await;
        db.collection::<ChannelMessage>(COLLECTION_NAME)
            .insert_one(&incoming)
            .await
            .unwrap();
        let mut retry = incoming.clone();
        retry.id = uuid::Uuid::new_v4().to_string();
        assert!(!admit(&db, &claim, &retry).await.unwrap());
        assert!(!EventDedupStore::release(&db, &claim).await.unwrap());
        retry.user_id = "another-owner".into();
        seed_owner(&db, &retry.user_id).await;
        assert!(store(&db, retry.clone()).await.unwrap().is_some());
        retry.id = uuid::Uuid::new_v4().to_string();
        retry.channel_bot_id = Some("another-bot".into());
        assert!(store(&db, retry).await.unwrap().is_some());
        assert_eq!(
            db.collection::<Document>(COLLECTION_NAME)
                .count_documents(doc! {})
                .await
                .unwrap(),
            3
        );
        let raw = db
            .collection::<Document>(COLLECTION_NAME)
            .find_one(doc! {"_id":&incoming.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!raw.to_string().contains("private"));
        db.drop().await.unwrap();
    }
}

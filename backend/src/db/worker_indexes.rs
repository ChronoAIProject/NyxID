//! Candidate selection for periodic workers. Claims still check the full predicate.
use bson::{Document, doc};
use mongodb::{Database, IndexModel, options::IndexOptions};

use crate::models::{
    assistant_agent_learning, assistant_conversation, assistant_group_collaboration,
    assistant_voice_session, machine_external_execution, machine_update, platform_public_contract,
    platform_public_session, telegram_bot_request,
};

fn index(name: &str, keys: Document, filter: Option<Document>) -> IndexModel {
    IndexModel::builder()
        .keys(keys)
        .options(
            IndexOptions::builder()
                .name(name.to_owned())
                .partial_filter_expression(filter)
                .build(),
        )
        .build()
}

pub(super) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
        .create_index(index(
            "queued_media_expiry",
            doc! {"pending_events.media_sent_at":1,"_id":1},
            Some(doc! {"pending_events.media_sent_at":{"$exists":true}}),
        ))
        .await?;
    db.collection::<Document>(telegram_bot_request::COLLECTION_NAME)
        .create_indexes([
            index(
                "telegram_creation_expiry",
                doc! {"active":1,"expires_at":1},
                Some(doc! {"active":true}),
            ),
            index(
                "telegram_creation_due",
                doc! {"auto_connect":1,"active":1,"next_connection_attempt_at":1,"created_at":1},
                Some(doc! {"auto_connect":true,"active":true}),
            ),
        ])
        .await?;
    // Recovery also uses the existing live_slot + lease_until index.
    db.collection::<Document>(assistant_voice_session::COLLECTION_NAME)
        .create_indexes([
            index(
                "voice_unbilled_lease",
                doc! {"billing_finalized":1,"lease_until":1},
                Some(doc! {"billing_finalized":false}),
            ),
            index(
                "voice_purge_lease",
                doc! {"purge_requested":1,"lease_until":1},
                Some(doc! {"purge_requested":true}),
            ),
            index(
                "voice_unconfirmed_lease",
                doc! {"final_usage_confirmed":1,"lease_until":1},
                Some(doc! {"final_usage_confirmed":false}),
            ),
        ])
        .await?;
    db.collection::<Document>(machine_update::COLLECTION_NAME)
        .create_indexes([
            index(
                "machine_update_notice",
                doc! {"notify_pending":1},
                Some(doc! {"notify_pending":true}),
            ),
            index(
                "machine_update_phase",
                doc! {"phase":1},
                Some(doc! {
                    "phase":{"$in":["manual_step","queued","verifying","downloading","restarting"]}
                }),
            ),
        ])
        .await?;
    db.collection::<Document>(machine_external_execution::CONFIRMATIONS)
        .create_index(index(
            "machine_confirmation_expiry",
            doc! {"state":1,"expires_at":1},
            Some(doc! {"state":{"$in":["pending","approved"]}}),
        ))
        .await?;
    db.collection::<Document>(platform_public_contract::PROBE_CONSENTS)
        .create_index(index(
            "platform_probe_expiry",
            doc! {"expires_at":1,"_id":1},
            None,
        ))
        .await?;
    db.collection::<Document>(platform_public_session::COLLECTION_NAME)
        .create_index(index(
            "platform_turn_expiry",
            doc! {"active_turn.expires_at":1,"_id":1},
            Some(doc! {"active_turn.expires_at":{"$exists":true}}),
        ))
        .await?;
    db.collection::<Document>(assistant_group_collaboration::SLOTS)
        .create_indexes([
            index(
                "group_slot_revoked",
                doc! {"revoked":1,"conversation_id":1},
                Some(doc! {"revoked":true}),
            ),
            index(
                "group_slot_thread",
                doc! {"conversation_id":1},
                Some(doc! {"conversation_id":{"$type":"string"}}),
            ),
        ])
        .await?;
    db.collection::<Document>(assistant_agent_learning::CONFIG_COLLECTION_NAME)
        .create_index(index(
            "agent_learning_enabled",
            doc! {"enabled":1,"_id":1},
            Some(doc! {"enabled":true}),
        ))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests;

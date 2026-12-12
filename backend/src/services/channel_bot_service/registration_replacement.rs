use super::{AppError, AppResult, COLLECTION_NAME, CONVERSATIONS, ChannelBot};
use crate::{
    AppState,
    models::{
        nyxbot_channel::{self, NyxbotChannel},
        nyxbot_gateway_release::ReleaseReason,
    },
    services::{
        audit_service, notification_service, nyxbot_gateway_release_service as releases,
        org_channel_service, org_service, platform_bot_authority,
    },
};
use mongodb::{
    ClientSession,
    bson::{Document, doc},
};

#[cfg(test)]
mod tests;

pub(super) fn supported(platform: &str) -> bool {
    matches!(
        platform,
        "lark" | "feishu" | "telegram" | "discord" | "slack"
    )
}

pub(super) fn eligible(old: &ChannelBot, owner: &str) -> bool {
    old.user_id != owner
        && old.credential_source == "user"
        && old.connection_id.is_none()
        && old.managed_setup.is_none()
        && supported(&old.platform)
        && !old.platform_bot_id.is_empty()
        && (old.platform != "slack" || old.platform_bot_id.starts_with('B'))
}

pub(super) fn conflict(platform: &str) -> AppError {
    let next = if supported(platform) {
        "Open its existing connection in Channel Bots to complete setup. Check Personal and organization scopes, or ask the connection owner for access."
    } else {
        "Ask the current connection owner to disconnect it in Channel Bots. You can register it by proving control of the credential once this platform supports verification."
    };
    AppError::Conflict(format!(
        "This bot is already registered on {platform}. {next}"
    ))
}

pub(super) struct Replacement {
    pub state: AppState,
    pub actor: String,
    pub old: ChannelBot,
}

impl Replacement {
    pub async fn retire(&self, new: &ChannelBot, session: &mut ClientSession) -> AppResult<()> {
        let db = &self.state.db;
        let old = &self.old;
        let changed =
            || AppError::Conflict("Bot registration changed. Verify the credential again.".into());
        if new.user_id != self.actor {
            org_channel_service::live_doc(db,session,crate::models::org_membership::COLLECTION_NAME,
                doc!{"org_user_id":&new.user_id,"member_user_id":&self.actor,"revoked_at":null,"role":"admin"},true).await?;
        }
        platform_bot_authority::fence_personal_routes(db, &old.id, &old.user_id, session).await?;
        let bots = db.collection::<ChannelBot>(COLLECTION_NAME);
        let current = bots
            .find_one(doc! {"_id":&old.id,"platform":&new.platform,
            "platform_bot_id":&new.platform_bot_id,"user_id":&old.user_id,"is_active":true})
            .session(&mut *session)
            .await?
            .ok_or_else(changed)?;
        if !eligible(&current, &new.user_id)
            || current.ownership_version != old.ownership_version
            || current.updated_at != old.updated_at
            || current.bot_token_encrypted != old.bot_token_encrypted
        {
            return Err(changed());
        }

        // Capture cleanup authority before removing any key or route. No
        // provider I/O is allowed in the retriable registration transaction.
        let mut links = db
            .collection::<NyxbotChannel>(nyxbot_channel::COLLECTION_NAME)
            .find(doc! {"channel_bot_id":&old.id, "status":{"$ne":"disconnected"}})
            .session(&mut *session)
            .await?;
        while let Some(link) = links.next(&mut *session).await.transpose()? {
            if link.bot_owner_id.as_ref().unwrap_or(&link.user_id) != &old.user_id {
                return Err(changed());
            }
            releases::retire_in_session(&self.state, &link, ReleaseReason::Disconnect, session)
                .await?;
            releases::retire_references_in_session(db, &link, "disconnected", session).await?;
        }
        let now = bson::DateTime::now();
        bots.update_one(doc! {"_id":&old.id}, super::deactivation(now, false))
            .session(&mut *session)
            .await?;
        org_channel_service::defaults::erase_in_session(
            db,
            doc! {"channel_bot_id":&old.id},
            session,
        )
        .await?;
        db.collection::<Document>(CONVERSATIONS).update_many(
            super::owned_conversations(&old.id,&old.user_id),
            doc!{"$set":{"is_active":false,"allow_agent_initiated":false,"retired_by_transfer":true,"updated_at":now}}
        ).session(&mut *session).await?;

        let key = audit_service::audit_chain_hmac_key()
            .ok_or_else(|| AppError::Internal("Audit chain unavailable".into()))?;
        for (bot, event) in [
            (old, "channel_bot_replaced"),
            (new, "channel_bot_reregistered"),
        ] {
            let subject = audit_service::AuditActor {
                user_id: bot.user_id.clone(),
                ip_address: None,
                user_agent: None,
                api_key_id: None,
                api_key_name: None,
            };
            audit_service::log_actor_event_in_session(
                db,
                session,
                key,
                &subject,
                event,
                serde_json::json!({"bot_id":bot.id,"platform":bot.platform,"actor_id":self.actor}),
            )
            .await?;
        }
        Ok(())
    }

    pub async fn after_commit(&self) {
        // Ordinary deletion's guest sweep also recovers interrupted purges.
        if super::purge_guest_data(&self.state.db, &self.old.id)
            .await
            .is_err()
        {
            tracing::warn!("Deferred retired channel guest purge");
        }
        let mut recipients = org_service::list_admin_user_ids(&self.state.db, &self.old.user_id)
            .await
            .unwrap_or_default();
        if recipients.is_empty() {
            recipients.push(self.old.user_id.clone());
        }
        for id in recipients {
            if notification_service::send_bot_replacement_notice(&self.state, &id, &self.old)
                .await
                .is_err()
            {
                tracing::warn!("Channel bot replacement notice unavailable");
            }
        }
    }
}

use super::*;
use crate::mw::auth::AuthUser;

pub(crate) struct Selection {
    pub name: String,
    pub description: Option<String>,
    pub scopes: String,
    pub services: Vec<String>,
    pub nodes: Vec<String>,
    pub platform: Option<String>,
    pub rate_limit_per_second: Option<u32>,
    pub rate_limit_burst: Option<u32>,
}

pub(crate) struct Creation {
    pub auth: AuthUser,
    pub selection: Selection,
    pub attempt: i64,
    pub hash: String,
}

impl Creation {
    pub(super) async fn issue(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        client: &str,
    ) -> AppResult<Reply> {
        let auth = &self.auth;
        let user = auth.user_id.to_string();
        let input = &self.selection;
        if !exact_scopes(&input.scopes)
            || input
                .nodes
                .iter()
                .any(|id| !auth.allow_all_nodes && !auth.allowed_node_ids.contains(id))
        {
            return Ok(Reply::InvalidRequest);
        }
        // UUIDs cannot collide with this structured, hashed creation slot.
        let slot = hash_token(&json!([client, user, self.hash]).to_string());
        let pending = latest(db, tx, &slot).await?;
        if let Some(last) = &pending
            && let Some(answer) = retry_answer(
                last,
                self.attempt,
                &self.hash,
                !last.is_active,
                !allowed(db, last, Some(&mut *tx)).await?,
            )?
        {
            return Ok(answer);
        }
        if let Some(refusal) = authorize(db, tx, client, &user, Access::Creation(self)).await? {
            return Ok(refusal);
        }
        if !fence_token(db, tx, &user, auth).await? {
            return Ok(Reply::InvalidToken);
        }
        let own = ClientOwnership {
            client_id: client.into(),
            slot,
            attempt: self.attempt,
            predecessor_id: None,
            idempotency_hash: self.hash.clone(),
            confirmed_at: None,
            retire_at: None,
            ended_at: None,
        };
        // Validate and insert before retiring the previous attempt. A validation
        // failure must leave that attempt available to its holder.
        let created = match create_api_key_with_security_class_and_id(
            db,
            &user,
            Some(&user),
            None,
            &input.name,
            &input.scopes,
            NewKeyExpiry::Default,
            input.description.as_deref(),
            Some(&input.services),
            Some(&input.nodes),
            Some(false),
            Some(false),
            Some(false),
            input.rate_limit_per_second,
            input.rate_limit_burst,
            input.platform.as_deref(),
            None,
            None,
            ApiKeyPurpose::General,
            false,
            Default::default(),
            Some(own),
            Some(&mut *tx),
        )
        .await
        {
            Ok(created) => created,
            Err(AppError::ValidationError(_)) => return Ok(Reply::InvalidRequest),
            Err(error) => return Err(error),
        };
        if let Some(previous) = &pending {
            end(db, tx, previous).await?;
        }
        let key = db
            .collection::<ApiKey>(API_KEYS)
            .find_one(doc! {"_id":&created.id})
            .session(&mut *tx)
            .await?
            .ok_or_else(inconsistent)?;
        // A same-millisecond regrant or a slow clock cannot issue a key
        // that is already on the withdrawn side of the cutoff.
        if pending
            .as_ref()
            .is_none_or(|old| key.created_at < old.created_at)
            && !allowed(db, &key, Some(&mut *tx)).await?
        {
            return Err(inconsistent());
        }
        audit(
            db,
            tx,
            &key,
            "client_key_created",
            auth.oauth_client_id.as_deref(),
        )
        .await?;
        Ok(Reply::Issued {
            id: created.id,
            secret: created.full_key,
            expiry: created.expires_at.ok_or_else(inconsistent)?,
            attempt: self.attempt,
        })
    }
}

// Bind the already authenticated token's authority to this transaction too.
// In particular the person's token may have come from a different OAuth app.
async fn fence_token(
    db: &Database,
    tx: &mut ClientSession,
    user: &str,
    auth: &AuthUser,
) -> AppResult<bool> {
    let fence = doc! {"$set":{"oauth_issuance_fence":Uuid::new_v4().to_string()}};
    if let Some(id) = auth.session_id {
        let live = crate::services::session_authority::authenticated(
            doc! {"_id":id.to_string(),"user_id":user,
            "revoked":false,"expires_at":{"$gt":bson::DateTime::now()}},
        );
        if db
            .collection::<bson::Document>(crate::models::session::COLLECTION_NAME)
            .update_one(live, fence.clone())
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Ok(false);
        }
    }
    if let Some(app) = &auth.oauth_client_id {
        if db
            .collection::<OauthClient>(CLIENTS)
            .update_one(doc! {"_id":app,"is_active":true}, fence)
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Ok(false);
        }
        if let Some(binding) = auth
            .oauth_lineage
            .as_ref()
            .and_then(|l| l.consents.iter().find(|b| b.client_id == *app))
        {
            let reference = &binding.reference;
            let changed=db.collection::<Consent>(CONSENTS).update_one(
                doc!{"_id":&reference.consent_id,"revision":&reference.consent_revision,"user_id":user,"client_id":app,
                    "$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::now()}}]},
                doc!{"$set":{"issuance_fence":Uuid::new_v4().to_string()}}).session(tx).await?;
            return Ok(changed.matched_count == 1);
        }
        return Ok(app == &Uuid::nil().to_string());
    }
    Ok(true)
}

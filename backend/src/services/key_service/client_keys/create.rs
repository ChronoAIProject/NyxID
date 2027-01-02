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

struct CallerIssue<'a> {
    app: &'a OauthClient,
    binding_hash: &'a str,
    body: &'a crate::handlers::api_keys::CreateApiKeyRequest,
    expiry: NewKeyExpiry,
}

impl Creation {
    pub(super) async fn issue(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        client: &str,
    ) -> AppResult<Reply> {
        match self.issue_exact(db, tx, client, None).await? {
            Ok(created) => Ok(Reply::Issued {
                id: created.id,
                secret: created.full_key,
                expiry: created.expires_at.ok_or_else(inconsistent)?,
                attempt: self.attempt,
            }),
            Err(reply) => Ok(reply),
        }
    }

    // Both entry points have one policy, slot, issuance fence and audit path.
    // The inner result preserves the OAuth idempotency replies without
    // changing the personal key API's response or plan errors.
    async fn issue_exact(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        client: &str,
        caller: Option<&CallerIssue<'_>>,
    ) -> AppResult<Result<CreatedApiKey, Reply>> {
        let auth = &self.auth;
        let user = auth.user_id.to_string();
        let input = &self.selection;
        let body = caller.map(|c| c.body);
        if body.is_some_and(|body| {
            body.target_org_id.is_some()
                || !body.selected_operations.is_empty()
                || body.allow_all_services == Some(true)
                || body.allow_auto_connected_services == Some(true)
                || body.allow_all_nodes == Some(true)
                || (!input.nodes.is_empty() && body.scope_plan_digest.is_none())
        }) || !exact_scopes(&input.scopes)
            || input
                .nodes
                .iter()
                .any(|id| !auth.allow_all_nodes && !auth.allowed_node_ids.contains(id))
        {
            return Ok(Err(Reply::InvalidRequest));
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
            return Ok(Err(answer));
        }
        if let Some(refusal) = authorize(db, tx, client, &user, Access::Creation(self)).await? {
            return Ok(Err(refusal));
        }
        if !fence_token(db, tx, &user, auth).await? {
            return Ok(Err(Reply::InvalidToken));
        }
        if let Some(c) = caller
            && !crate::services::oauth_broker_service::caller::fence_key_issue(
                db,
                tx,
                c.app,
                &user,
                c.binding_hash,
            )
            .await?
        {
            return Ok(Err(Reply::InvalidToken));
        }
        let own = ClientOwnership {
            client_id: client.into(),
            slot,
            attempt: self.attempt,
            predecessor_id: None,
            idempotency_hash: self.hash.clone(),
            confirmed_at: None,
            issued_at: None,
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
            caller.map_or(NewKeyExpiry::Default, |c| c.expiry),
            input.description.as_deref(),
            Some(&input.services),
            Some(&input.nodes),
            Some(false),
            Some(false),
            Some(false),
            input.rate_limit_per_second,
            input.rate_limit_burst,
            input.platform.as_deref(),
            body.and_then(|b| b.callback_url.as_deref()),
            body.and_then(|b| b.scope_plan_digest.as_deref()),
            ApiKeyPurpose::General,
            false,
            Default::default(),
            Some(own),
            Some(&mut *tx),
        )
        .await
        {
            Ok(created) => created,
            Err(AppError::ValidationError(_)) if caller.is_none() => {
                return Ok(Err(Reply::InvalidRequest));
            }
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
        audit(
            db,
            tx,
            &key,
            "client_key_created",
            auth.oauth_client_id.as_deref(),
        )
        .await?;
        Ok(Ok(created))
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

/// The API keeps its usual one-time secret response and idempotency contract.
/// This first key has its own slot. Only a subsequent renewal can replace it.
pub(crate) async fn issue_caller_key(
    db: &Database,
    auth: &AuthUser,
    hash: &str,
    body: &crate::handlers::api_keys::CreateApiKeyRequest,
    scopes: &str,
    expiry: NewKeyExpiry,
) -> AppResult<CreatedApiKey> {
    use crate::services::oauth_broker_service::caller;
    let denied = || AppError::Forbidden("Review the app's access before creating this key".into());
    let client = auth.oauth_client_id.as_deref().ok_or_else(denied)?;
    if auth.auth_method != crate::mw::auth::AuthMethod::AccessToken || auth.allow_all_services {
        return Err(denied());
    }
    let app = crate::services::oauth_client_service::get_client(db, client).await?;
    caller::enabled(db, &app).await.map_err(|e| match e {
        caller::Refusal::NotAllowed => denied(),
        _ => AppError::OAuthAuthorityUnavailable,
    })?;
    let input = Creation {
        auth: auth.clone(),
        selection: Selection {
            name: body.name.clone(),
            description: body.description.clone(),
            scopes: scopes.into(),
            services: body.allowed_service_ids.clone(),
            nodes: body.allowed_node_ids.clone(),
            platform: body.platform.clone(),
            rate_limit_per_second: body.rate_limit_per_second,
            rate_limit_burst: body.rate_limit_burst,
        },
        attempt: 1,
        hash: hash_token(&Uuid::new_v4().to_string()),
    };
    let caller = CallerIssue {
        app: &app,
        binding_hash: hash,
        body,
        expiry,
    };
    issuance::run(
        db,
        client,
        &(db, &input, &caller),
        |tx, &(db, input, caller)| {
            Box::pin(async move {
                input
                    .issue_exact(db, tx, &caller.app.id, Some(caller))
                    .await?
                    .map_err(|_| {
                        AppError::Forbidden("The app cannot issue this key selection".into())
                    })
            })
        },
    )
    .await
}

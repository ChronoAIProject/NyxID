//! Verify the signed origin first, then fence the live authority and spend
//! the identity inside the same transaction that creates the grant.
use super::*;
use crate::{
    config::AppConfig,
    models::{api_key, assistant_agent, assistant_conversation, coordination, session},
    services::{
        assistant_acknowledgement_service as acks,
        assistant_cma_gateway::access,
        assistant_workspaces::setup,
        identity_service::{self, IdentityAssertionClaims, PrincipalClaims},
        session_authority,
    },
};
use jsonwebtoken::{Algorithm, Validation, decode};

pub(crate) const IDENTITY: &str = "urn:nyxid:params:oauth:token-type:identity-assertion";

enum Source {
    Identity {
        issuer: String,
        audience: String,
        jti: String,
        chat: Option<Box<acks::ChatAuthority>>,
    },
    SignIn(String),
    App(crate::models::consent::ProtectedConsentRef),
}

pub(crate) struct Subject {
    pub(super) user: String,
    exp: i64,
    source: Source,
}

impl Subject {
    pub(super) fn activity_source(&self) -> &'static str {
        match &self.source {
            Source::Identity { .. } => "signed_identity",
            Source::SignIn(_) => "sign_in",
            Source::App(_) => "app_token",
        }
    }

    pub(crate) async fn read(
        state: &AppState,
        client: &OauthClient,
        kind: &str,
        token: &str,
    ) -> Answer<Self> {
        if token.starts_with(crate::crypto::token::AGENT_KEY_PREFIX) || token.starts_with("nyx_") {
            return Err(Person);
        }
        match kind {
            IDENTITY => Self::identity(state, client, token).await,
            super::super::ISSUED_TOKEN_TYPE_ACCESS_TOKEN => {
                Self::access(state, client, token).await
            }
            _ => Err(InvalidProof),
        }
    }

    async fn access(state: &AppState, client: &OauthClient, token: &str) -> Answer<Self> {
        let claims =
            jwt::verify_token(&state.jwt_keys, &state.config, token).map_err(|_| InvalidProof)?;
        if claims.token_type != "access"
            || claims.exp <= Utc::now().timestamp()
            || claims.cnf.is_some()
            || claims.client_id.as_ref().is_some_and(|id| id != &client.id)
        {
            return Err(InvalidProof);
        }
        if claims.act.is_some()
            || claims.sa == Some(true)
            || claims.relay == Some(true)
            || claims.delegated == Some(true)
            || claims.delegation_origin.is_some()
        {
            return Err(Person);
        }
        let source = if claims.client_id.is_some() {
            // A short-lived binding token cannot acquire a second handle.
            if binding_hash(&claims.jti).is_some() {
                return Err(Person);
            }
            Source::App(claims.protected_consent.clone().ok_or(InvalidProof)?)
        } else {
            Source::SignIn(claims.sid.clone().ok_or(InvalidProof)?)
        };
        let db = &state.db;
        if db
            .collection::<Document>(user::COLLECTION_NAME)
            .find_one(doc! {"_id":&claims.sub,"is_active":true})
            .projection(doc! {"_id":1})
            .await?
            .is_none()
        {
            return Err(Inactive);
        }
        crate::services::oauth_token_authority_service::validate_access(db, &claims)
            .await
            .map_err(|e| match e {
                AppError::Unauthorized(_) | AppError::Forbidden(_) | AppError::Conflict(_) => {
                    InvalidProof
                }
                _ => Unavailable,
            })?;
        Ok(Self {
            user: claims.sub,
            exp: claims.exp,
            source,
        })
    }

    async fn identity(state: &AppState, client: &OauthClient, token: &str) -> Answer<Self> {
        let id = client.caller_service_id.as_deref().ok_or(NotAllowed)?;
        let service = state
            .db
            .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
            .find_one(doc! {"_id":id,"is_active":true})
            .await?
            .ok_or(NotAllowed)?;
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[state.config.token_issuer(
            "service",
            id,
            service.identity_token_issuer.as_deref(),
        )]);
        validation.set_audience(&[identity_service::effective_audience(&service)]);
        validation.leeway = 0;
        let key = state
            .jwt_keys
            .decoding_key(token)
            .map_err(|_| InvalidProof)?;
        let claims = decode::<IdentityAssertionClaims>(token, key, &validation)
            .map_err(|_| InvalidProof)?
            .claims;
        if claims.nyx_service_id != id
            || claims.exp.checked_sub(claims.iat) != Some(60)
            || claims.iat > Utc::now().timestamp() + 5
            || Uuid::parse_str(&claims.jti).is_err()
        {
            return Err(InvalidProof);
        }
        let chat = match claims.principal.as_deref() {
            Some(PrincipalClaims::Person) => None,
            Some(PrincipalClaims::Agent {
                api_key_id: Some(key),
                owner_sub: Some(user),
                org_id: None,
                agent_id: Some(agent),
                owner_turn: Some(turn),
            }) if *user == claims.sub => {
                let key = state
                    .db
                    .collection::<api_key::ApiKey>(api_key::COLLECTION_NAME)
                    .find_one(
                        doc! {"_id":key,"user_id":user,"is_active":true,"client_ownership":null},
                    )
                    .await?
                    .ok_or(Person)?;
                let chat = Box::pin(acks::chat_for_authenticated_key(&state.db, &key, None))
                    .await
                    .map_err(|e| match e {
                        AppError::DatabaseError(_) | AppError::Internal(_) => Unavailable,
                        _ => Person,
                    })?
                    .filter(|c| {
                        setup::private_owner(c)
                            && c.agent_id == *agent
                            && c.turn_id.as_ref() == Some(turn)
                    })
                    .ok_or(Person)?;
                Some(Box::new(chat))
            }
            _ => return Err(Person),
        };
        Ok(Self {
            user: claims.sub,
            exp: claims.exp,
            source: Source::Identity {
                issuer: claims.iss,
                audience: claims.aud,
                jti: claims.jti,
                chat,
            },
        })
    }

    pub(super) async fn check(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        service: &DownstreamService,
        config: &AppConfig,
        person: &User,
    ) -> Result<(), Attempt> {
        if self.exp <= Utc::now().timestamp() {
            return Err(InvalidProof.into());
        }
        let user = &self.user;
        let fence = doc! {"$set":{"oauth_issuance_fence":Uuid::new_v4().to_string()}};
        match &self.source {
            Source::App(reference) => {
                if db
                    .collection::<Document>(CONSENTS)
                    .find_one(
                        doc! {"_id":&reference.consent_id,"revision":&reference.consent_revision,
                        "user_id":user},
                    )
                    .session(tx)
                    .await?
                    .is_none()
                {
                    return Err(InvalidProof.into());
                }
            }
            Source::SignIn(sid) => {
                let filter = session_authority::authenticated(
                    doc! {"_id":sid,"user_id":user,"revoked":false,"expires_at":{"$gt":bson::DateTime::now()}},
                );
                let row = db
                    .collection::<session::Session>(session::COLLECTION_NAME)
                    .find_one_and_update(filter, fence)
                    .session(tx)
                    .await?
                    .ok_or(InvalidProof)?;
                if person.mfa_enabled && !session_authority::satisfies_mfa(&row) {
                    return Err(Person.into());
                }
            }
            Source::Identity {
                issuer,
                audience,
                jti,
                chat,
            } => {
                if !service.identity_include_principal
                    || !matches!(service.identity_propagation_mode.as_str(), "jwt" | "both")
                    || issuer
                        != config.token_issuer(
                            "service",
                            &service.id,
                            service.identity_token_issuer.as_deref(),
                        )
                    || audience != identity_service::effective_audience(service)
                {
                    return Err(InvalidProof.into());
                }
                if let Some(chat) = chat {
                    let row = db
                        .collection::<assistant_conversation::AssistantConversation>(
                            assistant_conversation::COLLECTION_NAME,
                        )
                        .find_one_and_update(setup::source_filter(chat), fence.clone())
                        .session(&mut *tx)
                        .await?
                        .ok_or(Person)?;
                    let agent = db
                        .collection::<assistant_agent::AssistantAgent>(
                            assistant_agent::COLLECTION_NAME,
                        )
                        .find_one_and_update(setup::owner_agent(chat), fence.clone())
                        .session(&mut *tx)
                        .await?
                        .ok_or(Person)?;
                    if !access::owner_turn(&row,&agent,chat) || db.collection::<Document>(api_key::COLLECTION_NAME)
                        .update_one(doc!{"_id":&chat.api_key_id,"user_id":user,"is_active":true,"client_ownership":null,"state_version":chat.key_version,
                            "$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::now()}}]},fence).session(&mut *tx).await?.matched_count!=1{
                        return Err(Person.into())
                    }
                }
                let hash = crate::crypto::token::hash_token(jti);
                let id = format!("caller-identity:{hash}");
                let rows = db.collection::<Document>(coordination::REPLAY_COLLECTION_NAME);
                let result=rows.update_one(doc!{"_id":id},doc!{"$setOnInsert":{"namespace":"caller-identity","key_hash":hash,
                    "claim_id":Uuid::new_v4().to_string(),"created_at":bson::DateTime::now(),
                    "expires_at":bson::DateTime::from_chrono(Utc::now()+Duration::minutes(10))}}).upsert(true).session(tx).await?;
                if result.upserted_id.is_none() {
                    return Err(Used.into());
                }
            }
        }
        Ok(())
    }
}

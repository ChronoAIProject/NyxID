//! A caller binding is an opaque, proof-held grant. Its backing row is a
//! rotation and revocation reference only. It never contains a redeemable
//! refresh credential. Every issuance, including a concurrent retry, reads
//! the current grant and commits the new reference in one transaction.
use super::{
    CONSENTS, Consent as Grant, OAUTH_BROKER_BINDINGS, OauthBrokerBinding, REFRESH_TOKENS,
    RefreshToken, generate_binding_id, hash_binding_id, is_binding_hash,
};
use crate::{
    AppState,
    crypto::jwt,
    errors::{AppError, AppResult},
    models::{
        downstream_service::{self, DownstreamService},
        oauth_client::{COLLECTION_NAME as CLIENTS, OauthClient},
        user::{self, User},
    },
    services::{
        audit_service::{
            AuditActor,
            required::{self, TextField},
        },
        consent_service,
        oauth_resource_service::user_service_resource_uri,
        security_effect_service, security_readiness_service as readiness,
        service_history::transaction,
    },
};
use chrono::{DateTime, Duration, Utc};
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};
use serde::Serialize;
use uuid::Uuid;

mod subject;
pub(crate) use subject::Subject;

pub(crate) const PREFIX: &str = "bnd_c_";
const KIND: &str = "caller";
pub(crate) const SCOPE: &str = "openid profile email roles proxy";
const TTL: i64 = 300;
pub(crate) fn binding_hash(jti: &str) -> Option<&str> {
    let (hash, id) = jti.strip_prefix("caller.")?.split_once('.')?;
    (is_binding_hash(hash) && Uuid::parse_str(id).is_ok()).then_some(hash)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    InvalidClient,
    InvalidProof,
    Person,
    Inactive,
    NotAllowed,
    Consent,
    Used,
    Ended,
    Unavailable,
}
use Refusal::*;
impl From<AppError> for Refusal {
    fn from(_: AppError) -> Self {
        Unavailable
    }
}
impl From<mongodb::error::Error> for Refusal {
    fn from(_: mongodb::error::Error) -> Self {
        Unavailable
    }
}
pub(crate) type Answer<T> = Result<T, Refusal>;

pub(crate) fn covers_scopes(scopes: &str) -> bool {
    SCOPE
        .split_whitespace()
        .all(|required| scopes.split_whitespace().any(|scope| scope == required))
}

pub(crate) async fn enabled(db: &Database, client: &OauthClient) -> Answer<()> {
    if client
        .caller_service_id
        .as_deref()
        .is_none_or(str::is_empty)
        || !client.client_key_renewal_enabled
        || !covers_scopes(&client.allowed_scopes)
        || !client.is_active
        || client.client_type != "confidential"
        || matches!(client.client_secret_hash.as_str(), "" | "NONE")
        || !(1..=90).contains(&client.binding_idle_days)
    {
        return Err(NotAllowed);
    }
    readiness::require_serving_all(
        db,
        &[readiness::CALLER_BINDINGS, readiness::CLIENT_KEY_RENEWAL],
    )
    .await
    .map_err(|e| {
        if matches!(e, AppError::SecurityReadinessUnavailable) {
            NotAllowed
        } else {
            Unavailable
        }
    })
}

#[derive(Serialize)]
pub(crate) struct Issued {
    pub binding_id: String,
    pub access_token: String,
    pub token_type: &'static str,
    pub expires_in: i64,
    pub scope: &'static str,
    pub services: Vec<String>,
    pub limited: bool,
}

pub(crate) async fn end_matching(
    db: &Database,
    tx: &mut ClientSession,
    mut filter: Document,
) -> AppResult<()> {
    filter.extend(doc! {"binding_kind":KIND,"revoked":false});
    let (_, intents) =
        super::revocation::revoke_matching_in_session(db, tx, filter, "authority_changed").await?;
    security_effect_service::enqueue_in_session(db, tx, &intents).await
}

pub(crate) async fn find(db: &Database, raw: &str) -> AppResult<Option<OauthBrokerBinding>> {
    Ok(db
        .collection::<OauthBrokerBinding>(OAUTH_BROKER_BINDINGS)
        .find_one(doc! {"_id":hash_binding_id(raw),"binding_kind":KIND})
        .await?)
}

pub(crate) fn owner(row: &OauthBrokerBinding, client: &OauthClient, proof: &str) -> Answer<()> {
    if row.client_id != client.id {
        return Err(InvalidClient);
    }
    if row.cnf.as_ref().and_then(|c| c.jkt.as_deref()) != Some(proof) {
        return Err(InvalidProof);
    }
    Ok(())
}

pub(crate) struct Request<'a> {
    pub client: &'a OauthClient,
    pub state: &'a AppState,
    pub proof: String,
    pub raw: String,
    pub subject: Option<Subject>,
}

impl<'a> Request<'a> {
    pub(crate) fn new(
        state: &'a AppState,
        client: &'a OauthClient,
        proof: String,
        subject: Subject,
    ) -> Self {
        Self {
            state,
            client,
            proof,
            subject: Some(subject),
            raw: format!("{PREFIX}{}", &generate_binding_id()[4..]),
        }
    }

    pub(crate) async fn issue(&self) -> Answer<Issued> {
        let db = &self.state.db;
        let user = if let Some(s) = &self.subject {
            s.user.clone()
        } else {
            let b = find(db, &self.raw).await?.ok_or(Ended)?;
            owner(&b, self.client, &self.proof)?;
            if b.revoked {
                return Err(Ended);
            }
            b.user_id
        };
        enabled(db, self.client).await?;
        // Upgrade legacy revisions before taking the snapshot. The write in
        // the transaction below is still conditional on that exact revision.
        let grant = db
            .collection::<Grant>(CONSENTS)
            .find_one(doc! {"user_id":&user,"client_id":&self.client.id})
            .await?;
        if let Some(c) = grant.filter(|c| {
            c.revision.as_deref().is_none_or(str::is_empty)
                && c.expires_at.is_none_or(|e| e > Utc::now())
        }) {
            consent_service::ensure_issuance_reference(db, &c).await?;
        }
        let rbac = crate::services::rbac_helpers::build_rbac_claim_data(db, &user, SCOPE).await?;
        // DB-only retries always start at the latest binding and consent.
        // A refusal aborts even an already written identity claim.
        transaction::run_send(db, &(self, &user, &rbac), |tx, &(request, user, roles)| {
            Box::pin(async move {
                request
                    .apply(tx, user, roles)
                    .await
                    .map_err(|error| match error {
                        Attempt::Db(e) => e,
                        Attempt::Refused(reason) => mongodb::error::Error::custom(reason),
                    })
            })
        })
        .await
        .map_err(|error| {
            error
                .get_custom::<Refusal>()
                .copied()
                .unwrap_or(Unavailable)
        })
    }

    async fn apply(
        &self,
        tx: &mut ClientSession,
        user: &str,
        rbac: &jwt::RbacClaimData,
    ) -> Result<Issued, Attempt> {
        let db = &self.state.db;
        let now = Utc::now();
        let app = &self.client.id;
        let hash = hash_binding_id(&self.raw);
        let bindings = db.collection::<Document>(OAUTH_BROKER_BINDINGS);
        let fence = doc! {"$set":{"oauth_issuance_fence":Uuid::new_v4().to_string()}};
        let client=db.collection::<OauthClient>(CLIENTS).find_one_and_update(
            doc!{"_id":app,"is_active":true,"client_type":"confidential","client_secret_hash":&self.client.client_secret_hash},
            fence.clone()).session(&mut *tx).await?.ok_or(InvalidClient)?;
        let previous = if self.subject.is_none() {
            let filter = doc! {"_id":&hash,"binding_kind":KIND,"client_id":app,"user_id":user};
            let row = live_in_session(db, tx, filter, now).await?.ok_or(Ended)?;
            owner(&row, &client, &self.proof)?;
            Some(row)
        } else {
            None
        };
        let catalog = client.caller_service_id.as_deref().ok_or(NotAllowed)?;
        if client.caller_service_id != self.client.caller_service_id
            || !client.client_key_renewal_enabled
            || !covers_scopes(&client.allowed_scopes)
            || !(1..=90).contains(&client.binding_idle_days)
        {
            return Err(NotAllowed.into());
        }
        let service = db
            .collection::<DownstreamService>(downstream_service::COLLECTION_NAME)
            .find_one(doc! {"_id":catalog,"is_active":true})
            .session(&mut *tx)
            .await?
            .filter(|s| !crate::services::retired_service_service::is_retired(s))
            .ok_or(NotAllowed)?;
        let person = db
            .collection::<User>(user::COLLECTION_NAME)
            .find_one_and_update(
                doc! {"_id":user,"is_active":true,"platform_personal_deleting":{"$ne":true}},
                fence,
            )
            .session(&mut *tx)
            .await?
            .ok_or(Inactive)?;
        if !person.user_type.is_person() {
            return Err(Person.into());
        }
        if let Some(subject) = &self.subject {
            subject
                .check(db, tx, &service, &self.state.config, &person)
                .await?;
        }
        let grant=db.collection::<Grant>(CONSENTS).find_one_and_update(
            doc!{"user_id":user,"client_id":app,"allow_all_services":{"$ne":true},"allowed_service_ids":{"$type":"array"},
                "$or":[{"expires_at":null},{"expires_at":{"$gt":bson::DateTime::from_chrono(now)}}]},
            doc!{"$set":{"issuance_fence":Uuid::new_v4().to_string()}}).session(&mut *tx).await?.ok_or(Refusal::Consent)?;
        if !covers_scopes(&grant.scopes) {
            return Err(Refusal::Consent.into());
        }
        let reference = consent_service::protected_reference(&grant)?;
        let selected = grant.allowed_service_ids.ok_or(Refusal::Consent)?;
        let config = &self.state.config;
        let ids: Vec<_> = selected.iter().map(String::as_str).collect();
        let connections =
            crate::services::service_display::load_in_session(db, user, &ids, true, tx).await?;
        let mut routes =
            crate::services::api_key_scope_service::available_caller_routes(db, user, &selected)
                .await?;
        let mut nodes = std::collections::BTreeSet::new();
        let mut services = Vec::new();
        // The app accepts a restricted token only when it names the app's own
        // address. This grants no connection: that list is `services` alone.
        let mut resources = vec![user_service_resource_uri(config, &service.slug)];
        for id in selected {
            if let Some(slug) = connections
                .get(&id)
                .filter(|v| !v.disabled)
                .and_then(|v| v.slug.as_deref())
                && let Some(route) = routes.remove(&id)
            {
                nodes.extend(route);
                resources.push(user_service_resource_uri(config, slug));
                services.push(id);
            }
        }
        resources.sort();
        resources.dedup();
        let expires_at = if previous.is_none() {
            now + Duration::hours(1)
        } else {
            now + Duration::days(i64::from(client.binding_idle_days))
        };
        let backing = RefreshToken {
            id: Uuid::new_v4().to_string(),
            jti: Uuid::new_v4().to_string(),
            client_id: app.clone(),
            protected_consent: Some(reference.clone()),
            user_id: user.into(),
            session_id: None,
            scope: Some(SCOPE.into()),
            expires_at,
            revoked: false,
            replaced_by: None,
            revoked_at: None,
            resource_uris: resources,
            allowed_service_ids: services.clone(),
            allow_all_services: false,
            created_at: now,
        };
        let tokens = db.collection::<RefreshToken>(REFRESH_TOKENS);
        if let Some(old) = previous {
            let last=tokens.find_one_and_update(doc!{"jti":&old.refresh_token_jti,"client_id":app,"user_id":user,"revoked":false,
                    "expires_at":{"$gt":bson::DateTime::from_chrono(now)}},
                doc!{"$set":{"revoked":true,"revoked_at":bson::DateTime::now(),"replaced_by":&backing.id}})
                .session(&mut *tx).await?.ok_or(Ended)?;
            if last
                .protected_consent
                .as_ref()
                .is_none_or(|r| r.consent_id != reference.consent_id)
            {
                return Err(Ended.into());
            }
            let result=bindings.update_one(doc!{"_id":&hash,"binding_kind":KIND,"refresh_token_jti":&old.refresh_token_jti,"revoked":false},
                doc!{"$set":{"last_used_at":bson::DateTime::from_chrono(now),"refresh_token_jti":&backing.jti},
                    "$inc":{"rotation_version":1}}).session(&mut *tx).await?;
            if result.matched_count != 1 {
                return Err(Unavailable.into());
            }
        } else {
            let source = self.subject.as_ref().ok_or(Unavailable)?.activity_source();
            let scopes: Vec<_> = SCOPE.split_whitespace().collect();
            bindings.insert_one(doc!{"_id":&hash,"binding_kind":KIND,"caller_service_id":catalog,
                "client_id":app,"user_id":user,"refresh_token_jti":&backing.jti,"scopes":scopes,
                "cnf":{"jkt":&self.proof},"created_at":bson::DateTime::from_chrono(now),"revoked":false,
                "rotation_version":0,"grant_version":0}).session(&mut *tx).await?;
            // Commit the activity with the handle and the identity claim.
            // The activity contains only the prefix of the lookup hash.
            let actor = AuditActor {
                user_id: user.into(),
                ip_address: None,
                user_agent: None,
                api_key_id: None,
                api_key_name: None,
            };
            let issue = required::intent(
                Some(&actor),
                "oauth_broker_binding_issued",
                Some(serde_json::json!({
                    "client_id": required::text(TextField::Identifier, app),
                    "binding_hash": super::binding_hash_prefix(&hash),
                    "scope": SCOPE,
                    "sender_constraint": "dpop",
                    "source": source,
                })),
            )?;
            security_effect_service::enqueue_in_session(db, tx, &[issue]).await?;
        }
        tokens.insert_one(&backing).session(&mut *tx).await?;
        let allowed_node_ids: Vec<_> = nodes.into_iter().collect();
        let access_token = jwt::generate_access_token_for_client(
            &self.state.jwt_keys,
            jwt::TokenIssuer::for_client(config, &client),
            &Uuid::parse_str(user).map_err(|_| Unavailable)?,
            SCOPE,
            Some(rbac),
            Some(TTL),
            None,
            None,
            Some(jwt::AccessTokenRestrictions {
                resources: &backing.resource_uris,
                allowed_service_ids: &services,
                allowed_node_ids: &allowed_node_ids,
                allow_all_nodes: false,
            }),
            Some(app),
            Some(&reference),
            Some(&hash),
        )?;
        Ok(Issued {
            binding_id: self.raw.clone(),
            access_token,
            scope: SCOPE,
            services,
            token_type: "Bearer",
            expires_in: TTL,
            limited: false,
        })
    }
}

// Only caller bindings have an initial hour and a rolling idle window.
// Keep ordinary rows (including their historical metadata) unchanged.
pub(super) fn visible_pipeline(filter: Document, now: DateTime<Utc>) -> Vec<Document> {
    let unused = bson::DateTime::from_chrono(now - Duration::hours(1));
    let now = bson::DateTime::from_chrono(now);
    let days = doc! {"$ifNull":["$binding_app.binding_idle_days",crate::models::oauth_client::DEFAULT_BINDING_IDLE_DAYS]};
    let cutoff = doc! {"$subtract":[now,{"$multiply":[days.clone(),86_400_000_i64]}]};
    vec![
        doc! {"$match":filter},
        doc! {"$lookup":{"from":CLIENTS,"localField":"client_id","foreignField":"_id",
        "pipeline":[{"$project":{"caller_service_id":1,"binding_idle_days":1}}],"as":"binding_app"}},
        doc! {"$set":{"binding_app":{"$first":"$binding_app"}}},
        doc! {"$lookup":{"from":REFRESH_TOKENS,"localField":"refresh_token_jti","foreignField":"jti",
        "let":{"app":"$client_id","person":"$user_id"},
        "pipeline":[{"$match":{"revoked":false,"expires_at":{"$gt":now},
            "$expr":{"$and":[{"$eq":["$client_id","$$app"]},{"$eq":["$user_id","$$person"]}]}}},
            {"$project":{"_id":1}}],"as":"binding_backing"}},
        doc! {"$match":{"$or":[{"binding_kind":{"$ne":KIND}},{
            "revoked":false, "binding_backing.0":{"$exists":true},
            "caller_service_id":{"$type":"string","$ne":""},
            "$expr":{"$and":[
                {"$eq":["$caller_service_id","$binding_app.caller_service_id"]},
                {"$gte":[days.clone(),1]}, {"$lte":[days,90]},
                {"$cond":[{"$eq":[{"$ifNull":["$last_used_at",null]},null]},
                          {"$gt":["$created_at",unused]}, {"$gt":["$last_used_at",cutoff]}]}
            ]}
        }]}},
        doc! {"$unset":["binding_app","binding_backing"]},
    ]
}

async fn live_in_session(
    db: &Database,
    tx: &mut ClientSession,
    filter: Document,
    now: DateTime<Utc>,
) -> AppResult<Option<OauthBrokerBinding>> {
    let mut rows = db
        .collection::<Document>(OAUTH_BROKER_BINDINGS)
        .aggregate(visible_pipeline(filter, now))
        .session(&mut *tx)
        .await?;
    rows.next(tx)
        .await
        .transpose()?
        .map(bson::from_document)
        .transpose()
        .map_err(|_| AppError::OAuthAuthorityUnavailable)
}

enum Attempt {
    Db(mongodb::error::Error),
    Refused(Refusal),
}
impl From<Refusal> for Attempt {
    fn from(r: Refusal) -> Self {
        Self::Refused(r)
    }
}
impl From<mongodb::error::Error> for Attempt {
    fn from(e: mongodb::error::Error) -> Self {
        Self::Db(e)
    }
}
impl From<AppError> for Attempt {
    fn from(e: AppError) -> Self {
        if let AppError::DatabaseError(err) = e {
            Self::Db(err)
        } else {
            Self::Refused(Unavailable)
        }
    }
}

pub(crate) async fn fence_key_issue(
    db: &Database,
    tx: &mut ClientSession,
    app: &OauthClient,
    user: &str,
    hash: &str,
) -> AppResult<bool> {
    let Some(service) = &app.caller_service_id else {
        return Ok(false);
    };
    let live = db
        .collection::<Document>(CLIENTS)
        .find_one(doc! {"_id":&app.id,"is_active":true,
        "caller_service_id":service,"client_key_renewal_enabled":true})
        .session(&mut *tx)
        .await?;
    if live.is_none() {
        return Ok(false);
    }
    let filter = doc! {"_id":hash,"user_id":user,"client_id":&app.id,"binding_kind":KIND,
    "caller_service_id":service,"revoked":false};
    if live_in_session(db, tx, filter.clone(), Utc::now())
        .await?
        .is_none()
    {
        return Ok(false);
    }
    let result = db
        .collection::<Document>(OAUTH_BROKER_BINDINGS)
        .update_one(
            filter,
            doc! {"$set":{"key_issuance_fence":Uuid::new_v4().to_string()}},
        )
        .session(tx)
        .await?;
    Ok(result.matched_count == 1)
}

/// Count only usable time windows. Include recoverable handles while the
/// exchange switch is temporarily off. Clearing the service revokes them.
pub(crate) async fn live_count(
    db: &Database,
    tx: &mut ClientSession,
    app: &OauthClient,
) -> AppResult<u64> {
    let filter = doc! {"client_id":&app.id,"binding_kind":KIND,"revoked":false};
    let mut pipeline = visible_pipeline(filter, Utc::now());
    pipeline.push(doc! {"$count":"count"});
    let mut cursor = db
        .collection::<Document>(OAUTH_BROKER_BINDINGS)
        .aggregate(pipeline)
        .session(&mut *tx)
        .await?;
    count(cursor.next(tx).await.transpose()?)
}

pub(crate) fn count(row: Option<Document>) -> AppResult<u64> {
    match row {
        None => Ok(0),
        Some(row) => row
            .get_i64("count")
            .or_else(|_| row.get_i32("count").map(i64::from))
            .ok()
            .and_then(|v| u64::try_from(v).ok())
            .ok_or(AppError::OAuthAuthorityUnavailable),
    }
}

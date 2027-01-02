//! A foreground hint after consent commits. No job can redeem it on the person's behalf.
use super::*;
use crate::{
    crypto::token::hash_token,
    models::coordination::REPLAY_COLLECTION_NAME,
    mw::rate_limit::enforce_platform_user_limit,
    services::{
        assistant_cma_gateway::catalog_execution_fingerprint, audit_service, catalog_service,
        identity_service, proxy_destination, proxy_service::sensitive_header_value,
    },
};
use reqwest::StatusCode;
use std::time::Duration;

const RETRIES: i32 = 5;
const NAMESPACE: &str = "app-access";

fn binding(owner: &str, sid: Uuid) -> String {
    hash_token(&format!("{owner}:{sid}"))
}

// Only the session binding and routing metadata survive a failed call.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Press {
    session: String,
    client: String,
    service: String,
    withdrawal: String,
    target: Option<String>,
    expires_at: bson::DateTime,
    remaining: i32,
}

impl Approval {
    pub(crate) fn after_press(&self) -> Press {
        let selected = &self.claims.selection;
        Press {
            session: binding(&self.claims.sub, self.claims.sid),
            client: selected.client_id.clone(),
            service: selected.caller_service_id.clone(),
            withdrawal: selected.withdrawal.clone(),
            target: None,
            expires_at: bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(2)),
            remaining: RETRIES,
        }
    }
}

enum Delivery {
    Ready,
    Pending,
    NotConfigured,
    AuditUnavailable,
}

impl Press {
    // Consume before sending. Parallel repeats cannot both sign, a success
    // leaves nothing to replay, and rotating the ID never extends the deadline.
    pub(crate) async fn take(db: &Database, browser: Browser, id: Uuid) -> AppResult<Self> {
        let hash = hash_token(&id.to_string());
        let mut press = transaction_service::durable_database(db)
            .collection::<Self>(REPLAY_COLLECTION_NAME)
            .find_one_and_delete(doc! {
                "_id":format!("{NAMESPACE}:{hash}"), "namespace":NAMESPACE,
                "session":binding(&browser.user.to_string(),browser.sid),
                "expires_at":{"$gt":bson::DateTime::now()}, "remaining":{"$gt":0}
            })
            .await?
            .ok_or_else(denied)?;
        press.remaining -= 1;
        Ok(press)
    }

    async fn save(&self, db: &Database) -> Option<Uuid> {
        if self.remaining == 0 || self.expires_at <= bson::DateTime::now() {
            return None;
        }
        let id = Uuid::new_v4();
        let hash = hash_token(&id.to_string());
        let mut row = bson::to_document(self).ok()?;
        row.extend(doc! {
            "_id":format!("{NAMESPACE}:{hash}"), "namespace":NAMESPACE, "key_hash":hash,
            "claim_id":Uuid::new_v4().to_string(), "created_at":bson::DateTime::now()
        });
        transaction_service::durable_database(db)
            .collection::<Document>(REPLAY_COLLECTION_NAME)
            .insert_one(row)
            .await
            .ok()?;
        Some(id)
    }

    async fn record(
        &self,
        db: &Database,
        auth: &AuthUser,
        result: &str,
    ) -> Result<(), mongodb::error::Error> {
        audit_service::log_actor_event(
            db.clone(),
            &AuditActor::from_auth_user(auth),
            "oauth_app_access_requested",
            Some(serde_json::json!({
                "client_id":self.client, "service_id":self.service,
                "retry":self.remaining < RETRIES, "result":result
            })),
        )
        .await
    }

    async fn send(&mut self, state: &AppState, auth: &AuthUser) -> AppResult<Delivery> {
        let browser = Browser::authenticated(auth)?;
        let owner = browser.user.to_string();
        if self.session != binding(&owner, browser.sid) {
            return Err(denied());
        }
        let db = &state.db;
        let mut session = db.client().start_session().await?;
        let (_, service) = caller_target(db, &mut session, &self.client).await?;
        if service.id != self.service {
            return Err(denied());
        }
        if service.service_type != "http"
            || service.requires_user_credential
            || service.auth_method != "none"
            || !service.identity_include_principal
            || !matches!(service.identity_propagation_mode.as_str(), "jwt" | "both")
        {
            return Ok(Delivery::NotConfigured);
        }
        catalog_service::enforce_catalog_read_access(db, &owner, &service).await?;
        let grant = consent_service::check_consent(db, &owner, &self.client, caller::SCOPE)
            .await?
            .filter(|g| !g.allow_all_services && g.allowed_service_ids.is_some())
            .ok_or_else(denied)?;
        let target = format!(
            "{}:{}",
            catalog_execution_fingerprint(&service),
            consent_service::fingerprint(&grant)?
        );
        if self.target.as_ref().is_some_and(|old| old != &target)
            || self.withdrawal
                != consent_service::consent_request_fence(db, &owner, &self.client).await?
        {
            return Err(denied());
        }
        self.target = Some(target);
        let Some(mut url) = proxy_destination::signed_service_base(&service.base_url) else {
            return Ok(Delivery::NotConfigured);
        };
        url.path_segments_mut()
            .map_err(|_| denied())?
            .pop_if_empty()
            .extend(["api", "v1", "nyxid-access"]);
        let approved = service
            .approved_private_base_url
            .as_deref()
            .filter(|_| service.owner_user_id.is_none());
        let Ok(clients) =
            proxy_destination::http::for_url(approved, &service.base_url, &url, false)
        else {
            return Ok(Delivery::NotConfigured);
        };
        let client = clients.single_attempt()?;
        enforce_platform_user_limit(db, state.platform_user_rate_limit, &service.id, &owner)
            .await?;
        let person = browser.check(db, &mut session).await?;
        let assertion = identity_service::generate_identity_assertion(
            &state.jwt_keys,
            &state.config,
            &identity_service::Principal::from(&person),
            &identity_service::PrincipalClaims::from_auth(auth),
            &service,
            db,
        )
        .await?;
        let header = sensitive_header_value(assertion.as_str())?;
        let request = client
            .post(url)
            .timeout(Duration::from_secs(5))
            .header("X-NyxID-Identity-Token", header)
            .build()
            .map_err(|_| denied())?;
        if self.expires_at <= bson::DateTime::now() {
            return Err(denied());
        }
        // The browser can disconnect while the app holds the signed request.
        if self.record(db, auth, "sent").await.is_err() {
            return Ok(Delivery::AuditUnavailable);
        }
        // Never read or format a downstream body, request, response or transport error.
        let ready = client
            .execute(request)
            .await
            .is_ok_and(|r| r.status() == StatusCode::NO_CONTENT);
        Ok(if ready {
            Delivery::Ready
        } else {
            Delivery::Pending
        })
    }

    pub(crate) async fn notify(mut self, state: &AppState, auth: &AuthUser) -> String {
        let result = self.send(state, auth).await;
        let outcome = match result {
            Ok(Delivery::Ready) => "ready",
            Ok(Delivery::Pending) => "pending",
            Ok(Delivery::NotConfigured) => "not_configured",
            Ok(Delivery::AuditUnavailable) | Err(_) => "skipped",
        };
        let _ = self.record(&state.db, auth, outcome).await;
        match result {
            Ok(Delivery::Ready) => "ready".into(),
            Ok(Delivery::Pending | Delivery::AuditUnavailable) | Err(AppError::RateLimited) => self
                .save(&state.db)
                .await
                .map_or_else(|| "pending".into(), |id| id.to_string()),
            Ok(Delivery::NotConfigured) | Err(_) => "pending".into(),
        }
    }
}

//! Private, funded platform-model executor. Its only entrance is the reserved
//! gateway; there is no generic proxy target or client-selected route.
pub(crate) mod adapters;
pub(crate) mod certification;
mod claude;
mod contract_usage;
mod refusal;
mod review;
pub(crate) use review::{PendingPage, diagnostics, list_pending};
pub(crate) mod images;
pub(crate) mod signatures;
mod stream;
pub(crate) mod token;

use crate::{
    crypto::aes::EncryptionKeys,
    errors::{AppError, AppResult},
    models::{
        downstream_service::{DownstreamService, PlatformKeyPurpose},
        platform_model::*,
        service_billing::BillingMetric,
        usage_meter::CredentialClass,
    },
    services::{
        billing::{self, BillingIngress, BillingRouteContext, BillingService, NodeIntent},
        platform_model_service as registry,
    },
};
use async_trait::async_trait;
use bson::{Document, doc};
use chrono::Utc;
use futures::{StreamExt, TryStreamExt};
use rand::distr::{Distribution, weighted::WeightedIndex};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, OnceLock},
    time::Duration,
};
use token::TokenProvider;
use tokio::{
    sync::{Mutex, Semaphore},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub(crate) use adapters::Request;
const ATTEMPTS: &str = "platform_model_attempts";
const DEADLINE: Duration = Duration::from_secs(120);

pub(crate) struct Plan {
    pub model: PlatformModel,
    pub offering: DownstreamService,
    pub tariff: billing::model_tariffs::SelectedTariff,
    routes: Vec<ModelRoute>,
}
impl Plan {
    pub(crate) fn image_limits(&self) -> Option<images::PublicLimits> {
        images::public_limits(&self.model, &self.routes, self.tariff.tariff())
    }
    #[cfg(test)]
    pub(crate) fn test_routes(&self) -> Vec<ModelRoute> {
        self.routes.clone()
    }
    pub async fn load(
        db: &mongodb::Database,
        person: &str,
        public_id: &str,
        scope: Option<&std::collections::HashSet<String>>,
        ttl: u64,
        request: &Request,
    ) -> AppResult<Self> {
        Self::load_for(
            db,
            registry::Subject::Person(person),
            public_id,
            scope,
            ttl,
            request,
        )
        .await
    }
    pub(crate) async fn load_for(
        db: &mongodb::Database,
        subject: registry::Subject<'_>,
        public_id: &str,
        scope: Option<&std::collections::HashSet<String>>,
        ttl: u64,
        request: &Request,
    ) -> AppResult<Self> {
        registry::require_execution_ready(db).await?;
        if request.has_images() {
            crate::services::security_readiness_service::require_serving(db, images::READINESS)
                .await?;
        }
        let metadata = registry::resolve_for(db, subject, public_id, scope).await?;
        let (model, routing) = metadata.into_execution_parts();
        let offering = db
            .collection::<DownstreamService>("downstream_services")
            .find_one(
                doc! {"_id":model.billing_service_id.as_deref().ok_or_else(registry::unavailable)?},
            )
            .await?
            .ok_or_else(registry::unavailable)?;
        let tariffs = billing::model_tariffs::load_for(db, std::slice::from_ref(&offering)).await?;
        let rates = billing::config::load_rates_for(db, std::slice::from_ref(&offering)).await?;
        let tariff = billing::model_tariffs::select(
            &offering,
            &model.id,
            CredentialClass::NyxidManagedMaster,
            &BTreeMap::new(),
            &tariffs,
            &rates,
            Utc::now(),
            ttl,
        )
        .map_err(billing::model_tariffs::unavailable)?;
        if certification::family_contract(&tariff.tariff().contract) {
            crate::services::security_readiness_service::require_serving(
                db,
                certification::READINESS,
            )
            .await?;
        }
        let mut routes = Vec::new();
        let mut rejection = None;
        for route in routing.routes.into_iter().filter(|r| r.enabled) {
            match adapters::prepare(&model, &route, tariff.tariff(), request) {
                Ok(_) => routes.push(route),
                Err(AppError::BadRequest(message)) if message == claude::FORCED_TOOL_ERROR => {
                    rejection = Some(AppError::BadRequest(message));
                }
                Err(_) => {}
            }
        }
        if routes.is_empty() {
            return Err(rejection.unwrap_or_else(adapters::unsupported));
        }
        // Priority first, weighted sampling without replacement inside each tier.
        routes.sort_by_key(|r| r.priority);
        let mut ordered = Vec::new();
        while !routes.is_empty() {
            let n = routes
                .iter()
                .take_while(|r| r.priority == routes[0].priority)
                .count();
            let index = WeightedIndex::new(routes[..n].iter().map(|r| r.weight))
                .map_err(|_| registry::unavailable())?
                .sample(&mut rand::rng());
            ordered.push(routes.remove(index));
        }
        Ok(Self {
            model,
            offering,
            tariff,
            routes: ordered,
        })
    }
}

/// Implemented at the HTTP boundary. No token material enters the route planner.
#[async_trait]
#[allow(
    clippy::double_must_use,
    reason = "async_trait adds must_use to its generated boxed futures"
)]
pub(crate) trait Authority: Send + Sync {
    async fn check(&self, plan: &Plan) -> AppResult<()>;
    async fn before_send(&self) -> AppResult<()> {
        Ok(())
    }
}

pub(crate) struct Runtime {
    client: reqwest::Client,
    tokens: token::ServiceAccountTokens,
    slots: Mutex<HashMap<String, Arc<Semaphore>>>,
    cooldowns: Mutex<HashMap<String, Instant>>,
    #[cfg(test)]
    endpoint: Option<String>,
}
impl Runtime {
    fn new() -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(DEADLINE)
            .build()
            .expect("static model HTTP client");
        Self {
            tokens: token::ServiceAccountTokens::new(client.clone()),
            client,
            slots: Mutex::new(HashMap::new()),
            cooldowns: Mutex::new(HashMap::new()),
            #[cfg(test)]
            endpoint: None,
        }
    }
    pub fn shared() -> Arc<Self> {
        static RUNTIME: OnceLock<Arc<Runtime>> = OnceLock::new();
        RUNTIME.get_or_init(|| Arc::new(Self::new())).clone()
    }
    #[cfg(test)]
    pub(crate) fn mocked(endpoint: &str) -> Self {
        let mut runtime = Self::new();
        runtime.tokens = token::ServiceAccountTokens::with_endpoint(
            runtime.client.clone(),
            format!("{endpoint}/token"),
        );
        runtime.endpoint = Some(endpoint.into());
        runtime
    }
    async fn slot(&self, key: &str) -> AppResult<tokio::sync::OwnedSemaphorePermit> {
        let slot = {
            let mut slots = self.slots.lock().await;
            if slots.len() >= 128 && !slots.contains_key(key) {
                let idle = slots
                    .iter()
                    .find(|(_, v)| Arc::strong_count(v) == 1)
                    .map(|(k, _)| k.clone());
                if let Some(idle) = idle {
                    slots.remove(&idle);
                } else {
                    return Err(AppError::ServicePoolCoolingDown);
                }
            }
            slots
                .entry(key.into())
                .or_insert_with(|| Arc::new(Semaphore::new(4)))
                .clone()
        };
        slot.try_acquire_owned()
            .map_err(|_| AppError::ServicePoolCoolingDown)
    }
    async fn cool(&self, key: String, duration: Duration) {
        let mut c = self.cooldowns.lock().await;
        c.retain(|_, until| *until > Instant::now());
        if c.len() < 256 || c.contains_key(&key) {
            c.insert(key, Instant::now() + duration.min(Duration::from_secs(60)));
        }
    }
}

pub(crate) async fn bounded_body(
    response: reqwest::Response,
    maximum: usize,
) -> AppResult<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(Vec::new());
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| adapters::invalid_response())?;
        if bytes
            .len()
            .checked_add(chunk.len())
            .is_none_or(|n| n > maximum)
        {
            return Err(adapters::invalid_response());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn credential_version(row: &DownstreamService) -> String {
    // Ciphertext hash versions legacy rows too. Neither this key nor IDs are logged.
    let mut hash = Sha256::new();
    hash.update(row.id.as_bytes());
    hash.update(&row.credential_encrypted);
    hash.update(row.updated_at.timestamp_millis().to_be_bytes());
    hex::encode(hash.finalize())
}
async fn credential(db: &mongodb::Database, id: &str) -> AppResult<DownstreamService> {
    let row = db
        .collection::<DownstreamService>("downstream_services")
        .find_one(doc! {"_id":id,"is_active":true})
        .await?
        .ok_or_else(registry::unavailable)?;
    if row
        .platform_key
        .as_ref()
        .is_none_or(|c| !c.enabled || c.purpose != PlatformKeyPurpose::ModelRoute)
        || row.credential_encrypted.is_empty()
    {
        return Err(registry::unavailable());
    }
    crate::services::platform_key_service::validate_model_purpose(&row)
        .map_err(|_| registry::unavailable())?;
    Ok(row)
}

pub(crate) struct Context<'a> {
    pub assistant_chat:
        Option<&'a crate::services::assistant_acknowledgement_service::ChatAuthority>,
    pub db: &'a mongodb::Database,
    pub keys: &'a EncryptionKeys,
    pub billing: &'a BillingService,
    pub actor: &'a str,
    pub api_key: Option<String>,
    pub request_id: String,
    pub authority: &'a dyn Authority,
    pub cancel: CancellationToken,
    pub runtime: &'a Runtime,
}
pub(crate) struct Accepted {
    drain: bool,
    lease_lost: CancellationToken,
    response: reqwest::Response,
    native: adapters::Native,
    claude_prefix: Option<claude::Prefix>,
    defer_text: bool,
    metered: billing::MeteredProxyContext,
    deadline: Instant,
    _slot: tokio::sync::OwnedSemaphorePermit,
    _leases: Vec<crate::services::service_concurrency_service::Lease>,
}

pub(crate) async fn dispatch(
    ctx: &Context<'_>,
    plan: &Plan,
    request: &Request,
) -> AppResult<Accepted> {
    if certification::family_contract(&plan.tariff.tariff().contract) {
        crate::services::security_readiness_service::require_serving(
            ctx.db,
            certification::READINESS,
        )
        .await?;
    }
    let deadline = Instant::now() + DEADLINE;
    let lease_lost = CancellationToken::new();
    let drain = request.streaming && billing::model_resolution::ready(ctx.db).await;
    if request.has_images() {
        crate::services::security_readiness_service::require_serving(ctx.db, images::READINESS)
            .await?;
    }
    let work = async {
        let mut signatures = None;
        let mut attempts = 0;
        let mut last_refusal = None;
        for route in &plan.routes {
            if attempts == 4 {
                break;
            }
            if ctx.cancel.is_cancelled() {
                return Err(AppError::ClientDisconnected);
            }
            ctx.authority.check(plan).await?;
            let signatures = match &signatures {
                Some(loaded) => loaded,
                None => signatures.insert(signatures::load(ctx, plan, request).await?),
            };
            let prepared = adapters::prepare_with_signatures(
                &plan.model,
                route,
                plan.tariff.tariff(),
                request,
                signatures,
            )?;
            let row = credential(ctx.db, &route.credential_service_id).await?;
            let version = credential_version(&row);
            let health = format!("{}:{version}", route.id);
            if ctx
                .runtime
                .cooldowns
                .lock()
                .await
                .get(&health)
                .is_some_and(|until| *until > Instant::now())
            {
                continue;
            }
            // Inspect the bounded route set, but spend the attempt budget only
            // on eligible routes. Cooling routes must not hide a healthy backup.
            attempts += 1;
            last_refusal = None;
            // Scope concurrency by project/location/model (not by credential), so
            // changing a key cannot evade the local project pressure budget.
            let resource = format!(
                "model:{}",
                hex::encode(Sha256::digest(
                    serde_json::to_vec(&route.target).map_err(|_| registry::unavailable())?
                ))
            );
            let mut leases = Vec::new();
            for (person, limit) in [("platform_model_project_capacity", 8), (ctx.actor, 2)] {
                let policy = crate::models::service_concurrency::ServiceConcurrencyPolicy {
                    service_id: resource.clone(),
                    default_limit: Some(limit),
                    users: vec![],
                    orgs: vec![],
                };
                if let Some(lease) = crate::services::service_concurrency_service::acquire_policy(
                    ctx.db,
                    Some(&policy),
                    person,
                )
                .await?
                {
                    lease.cancel_on_loss(lease_lost.clone());
                    leases.push(lease);
                }
            }
            if let Some(lease) = crate::services::service_concurrency_service::acquire(
                ctx.db,
                &plan.offering,
                ctx.actor,
            )
            .await?
            {
                lease.cancel_on_loss(lease_lost.clone());
                leases.push(lease);
            }
            let slot = ctx.runtime.slot(&resource).await?;
            let raw =
                crate::services::catalog_credential_record_service::text(ctx.keys, &row).await?;
            let bearer = match route.target {
                RouteTarget::DirectProvider { .. } => raw,
                _ => match ctx.runtime.tokens.bearer(&version, &raw).await {
                    Ok(t) => t,
                    Err(_) => {
                        ctx.runtime.cool(health, Duration::from_secs(30)).await;
                        continue;
                    }
                },
            };
            token::validate_bearer(&bearer).map_err(|_| registry::unavailable())?;
            if ctx.cancel.is_cancelled() {
                return Err(AppError::ClientDisconnected);
            }
            ctx.authority.check(plan).await?;
            if credential_version(&credential(ctx.db, &route.credential_service_id).await?)
                != version
            {
                return Err(registry::unavailable());
            }
            let id = uuid::Uuid::new_v4().to_string();
            let mut route_ctx = BillingRouteContext::new(
                BillingIngress::LlmGateway,
                id.clone(),
                ctx.actor.into(),
                ctx.actor.into(),
                ctx.api_key.clone(),
                None,
                Some(plan.offering.id.clone()),
                Some(plan.offering.slug.clone()),
                NodeIntent::Direct,
                "platform_model".into(),
                CredentialClass::NyxidManagedMaster,
                BillingMetric::Tokens,
                plan.offering.billing.as_ref(),
                false,
            )
            .with_model_tariff(plan.tariff.clone())?
            .with_model_invocation_bound()
            .with_assistant_provenance(ctx.assistant_chat.is_some(), false, true);
            route_ctx
                .set_requested_model(request.body.get("model").and_then(|model| model.as_str()));
            route_ctx.workspace = ctx
                .assistant_chat
                .and_then(|c| c.org_agent_access.as_ref())
                .and_then(|a| a.workspace())
                .map(|w| w.payer.clone());
            if let Some(chat) = ctx.assistant_chat.filter(|c| c.user_id == ctx.actor) {
                route_ctx.turn_usage.clone_from(&chat.turn_usage);
            }
            let metered = ctx.billing.open(&route_ctx).await?;
            let preflight = async {
                ctx.authority.check(plan).await?;
                if credential_version(&credential(ctx.db, &route.credential_service_id).await?)
                    != version
                {
                    return Err(registry::unavailable());
                }
                if ctx.cancel.is_cancelled() || Instant::now() >= deadline {
                    return Err(AppError::ClientDisconnected);
                }
                ctx.authority.before_send().await?;
                // Durably mark EVERY component before a byte can leave. A crash
                // after this barrier retains holds, never pool unknown-release.
                let mut metadata = review::dispatch_metadata(&plan.model, route, request.streaming);
                metadata.insert("output_possible", false);
                if let Some(generation) =
                    crate::services::security_readiness_service::local_generation()
                {
                    metadata.insert("executor_generation", generation);
                }
                metadata.insert(
                    "private_route",
                    doc! {
                        "routing_revision_id": &plan.model.routing_revision_id,
                        "route_id": &route.id,
                        "model_revision": plan.model.revision,
                        "credential_version": &version,
                    },
                );
                mark_dispatched(ctx.db, &metered, &id, metadata).await
            }
            .await;
            if let Err(error) = preflight {
                ctx.billing.fail(&metered, "model_pre_send_refused").await?;
                return Err(error);
            }
            #[allow(unused_mut)]
            let mut url = prepared.url;
            #[cfg(test)]
            if let Some(endpoint) = &ctx.runtime.endpoint {
                let parsed = url::Url::parse(&url).map_err(|_| adapters::unsupported())?;
                url = format!(
                    "{endpoint}{}{}",
                    parsed.path(),
                    parsed.query().map(|q| format!("?{q}")).unwrap_or_default()
                );
            }
            let mut send = ctx.runtime.client.post(&url).json(&prepared.body).header(
                "accept",
                if request.streaming {
                    "text/event-stream"
                } else {
                    "application/json"
                },
            );
            if matches!(
                route.target,
                RouteTarget::DirectProvider {
                    provider: DirectProvider::Anthropic,
                    ..
                }
            ) {
                let mut key_header = http::HeaderValue::from_str(bearer.as_str())
                    .map_err(|_| registry::unavailable())?;
                key_header.set_sensitive(true);
                send = send
                    .header("x-api-key", key_header)
                    .header("anthropic-version", "2023-06-01");
            } else {
                send = send.bearer_auth(bearer.as_str());
            }
            match send.send().await {
                Err(error) if error.is_connect() => {
                    ctx.billing
                        .reject_before_send(&metered, "model_connect_unsent", false)
                        .await?;
                    complete_attempt(ctx.db, &id, "unsent", doc! {}).await?;
                    ctx.runtime.cool(health, Duration::from_secs(1)).await;
                }
                Err(_) => {
                    pending(ctx.db, &id, "transport_ambiguous", None, None).await?;
                    return Err(adapters::invalid_response());
                }
                Ok(response) if !response.status().is_success() => {
                    let status = response.status().as_u16();
                    let eligible = matches!(status, 401 | 403 | 429);
                    let wait = crate::services::pool_failover::parse_retry_after(
                        response.headers(),
                        Utc::now(),
                    )
                    .unwrap_or(Duration::from_secs(1));
                    let refusal = refusal::read(
                        response,
                        route,
                        prepared.native,
                        certification::family_contract(&plan.tariff.tariff().contract),
                        request.streaming,
                    )
                    .await;
                    if !refusal.zero_consumption {
                        let reason = if eligible {
                            "uncertified_provider_refusal"
                        } else {
                            "provider_refusal_ambiguous"
                        };
                        pending(ctx.db, &id, reason, Some(status), Some(&refusal)).await?;
                        return Err(adapters::invalid_response());
                    }
                    tracing::warn!(
                        attempt_id = %id, public_model = %plan.model.public_id,
                        route_id = refusal.route_id, provider_status = status,
                        provider_refusal = %refusal.codes, "platform_model_provider_refusal"
                    );
                    ctx.billing
                        .reject_before_send(&metered, "model_zero_consumption_refusal", false)
                        .await?;
                    complete_attempt(
                        ctx.db, &id, "zero_consumption",
                        doc! {"provider_status": i32::from(status), "provider_refusal": refusal.codes},
                    ).await?;
                    last_refusal = Some(status);
                    ctx.runtime
                        .cool(
                            health,
                            wait + Duration::from_millis(rand::random::<u64>() % 250),
                        )
                        .await;
                }
                Ok(response) => {
                    let mime = response
                        .headers()
                        .get(http::header::CONTENT_TYPE)
                        .and_then(|h| h.to_str().ok())
                        .unwrap_or("");
                    if !(if request.streaming {
                        mime.starts_with("text/event-stream")
                    } else {
                        mime.starts_with("application/json")
                    }) {
                        pending(
                            ctx.db,
                            &id,
                            "invalid_content_type",
                            Some(response.status().as_u16()),
                            None,
                        )
                        .await?;
                        return Err(adapters::invalid_response());
                    }
                    // Preserve accepted headers for recovery if the executor exits during the read.
                    // This best-effort observation never determines billing or fallback.
                    let _ = tokio::time::timeout(Duration::from_millis(250), async {
                        ctx.db.collection::<Document>(ATTEMPTS).update_one(
                            doc!{"_id":&id,"state":"dispatched"},
                            doc!{"$set":{"provider_status": i32::from(response.status().as_u16())}}
                        ).await
                    })
                    .await;
                    return Ok(Accepted {
                        drain,
                        lease_lost: lease_lost.clone(),
                        response,
                        native: prepared.native,
                        claude_prefix: prepared.claude_prefix,
                        defer_text: prepared.native == adapters::Native::Claude
                            && claude::enforces_schema(&prepared.body),
                        metered,
                        deadline,
                        _slot: slot,
                        _leases: leases,
                    });
                }
            }
        }
        if last_refusal == Some(404) {
            return Err(AppError::NotFound(
                "This model is not available yet.".into(),
            ));
        }
        if last_refusal == Some(403) {
            return Err(AppError::Forbidden(
                "The model provider refused access to this model.".into(),
            ));
        }
        Err(AppError::ServicePoolCoolingDown)
    };
    tokio::select! {
        biased;
        _=ctx.cancel.cancelled()=>Err(AppError::ClientDisconnected),
        _=lease_lost.cancelled()=>Err(AppError::ClientDisconnected),
        result=tokio::time::timeout_at(deadline,Box::pin(work))=>result.map_err(|_|adapters::invalid_response())?,
    }
}
async fn mark_dispatched(
    db: &mongodb::Database,
    metered: &billing::MeteredProxyContext,
    id: &str,
    metadata: Document,
) -> AppResult<()> {
    let route = metered
        .route
        .as_ref()
        .ok_or_else(adapters::invalid_response)?;
    let count = route
        .model_tariff
        .as_ref()
        .ok_or_else(adapters::invalid_response)?
        .tariff()
        .components
        .len() as u64;
    let tariff_id = &route.model_tariff.as_ref().unwrap().tariff().id;
    crate::services::transaction_service::run_db_only(
        db,
        &(db, id, count, tariff_id, metadata),
        |session, (db, id, count, tariff_id, metadata)| Box::pin(async move {
            let updated = db.collection::<Document>("usage_meter").update_many(
                doc! {
                    "billing_request_id": *id, "status": "reserved",
                    "released": false, "model_tariff.tariff_id": *tariff_id,
                },
                doc! {"$set": {
                    "status": "forwarded", "forwarded": true,
                    "updated_at": bson::DateTime::now(),
                }},
            ).session(&mut *session).await?;
            if updated.matched_count != *count {
                return Err(adapters::invalid_response());
            }
            let mut attempt = metadata.clone();
            attempt.extend(doc! {
                "_id": *id, "state": "dispatched",
                "lease_until": bson::DateTime::from_chrono(Utc::now()+chrono::Duration::seconds(135)),
                "created_at": bson::DateTime::now(),
            });
            db.collection::<Document>(ATTEMPTS).insert_one(attempt).session(&mut *session).await?;
            Ok(())
        }),
    ).await
}

async fn complete_attempt(
    db: &mongodb::Database,
    id: &str,
    state: &str,
    mut fields: Document,
) -> AppResult<()> {
    fields.extend(doc! {"state":state,"updated_at":bson::DateTime::now()});
    let result = db
        .collection::<Document>(ATTEMPTS)
        .update_one(
            doc! {"_id":id,"state":{"$ne":"written_off"}},
            doc! {"$set":fields},
        )
        .await?;
    if result.matched_count != 1 {
        return Err(adapters::invalid_response());
    }
    Ok(())
}
async fn pending(
    db: &mongodb::Database,
    id: &str,
    reason: &'static str,
    status: Option<u16>,
    refusal: Option<&refusal::Refusal<'_>>,
) -> AppResult<()> {
    review::transition(
        db,
        doc! {"_id":id,"state":"dispatched"},
        reason,
        status,
        refusal,
    )
    .await?;
    db.collection::<Document>("usage_meter")
        .update_many(
            doc! {"billing_request_id":id,"quantity":bson::Bson::Null,"released":false},
            doc! {"$set":{"last_error":"model_usage_pending"}},
        )
        .await?;
    Ok(())
}
fn public_usage(e: &billing::model_usage::Evidence, native: adapters::Native) -> AppResult<Value> {
    let i = e.input.ok_or_else(adapters::invalid_response)?;
    let o = e.output.ok_or_else(adapters::invalid_response)?;
    let i = if native == adapters::Native::Claude {
        i.checked_add(e.cache_read.unwrap_or(0))
            .and_then(|n| n.checked_add(e.cache_write.unwrap_or(0)))
            .ok_or_else(adapters::invalid_response)?
    } else {
        i
    };
    let o = if native == adapters::Native::Gemini {
        o.checked_add(e.reasoning.unwrap_or(0))
            .ok_or_else(adapters::invalid_response)?
    } else {
        o
    };
    Ok(
        json!({"prompt_tokens":i,"completion_tokens":o,"total_tokens":i.checked_add(o).ok_or_else(adapters::invalid_response)?}),
    )
}

/// Runs in the response-owning task. Cancellation drops HTTP immediately but
/// leaves known terminal evidence available for durable settlement.
pub(crate) async fn consume(
    ctx: &Context<'_>,
    plan: &Plan,
    accepted: Accepted,
    sender: Option<&tokio::sync::mpsc::Sender<Result<bytes::Bytes, std::io::Error>>>,
) -> AppResult<Value> {
    let Accepted {
        drain,
        lease_lost,
        response,
        native,
        claude_prefix,
        defer_text,
        metered,
        deadline,
        _slot,
        _leases,
    } = accepted;
    let route = metered
        .route
        .as_ref()
        .ok_or_else(adapters::invalid_response)?;
    let id = route.billing_request_id.clone();
    let mut remaining = plan.tariff.tariff().bounds.max_response_bytes as usize;
    let mut decoder = stream::Decoder::new(native).with_contract(&plan.tariff.tariff().contract);
    let mut checkpoints = ctx.billing.stream_checkpoints(
        &metered,
        sender.is_some() && native != adapters::Native::Gemini,
    );
    let mut buffer = Zeroizing::new(Vec::new());
    let mut clean = false;
    let mut delivery = sender;
    let mut marked = false;
    let status = response.status().as_u16();
    let mut upstream = response.bytes_stream();
    let chat_stream = sender.is_some() && native == adapters::Native::GptOss;
    let read = async {
        // Claude message_stop completes the stream even if the connection stays open.
        while !(native == adapters::Native::Claude && decoder.terminal) {
            let Some(chunk) = (tokio::select! {
                biased;
                () = lease_lost.cancelled(), if chat_stream => return Err(AppError::ClientDisconnected),
                chunk = upstream.next() => chunk,
            }) else {
                break;
            };
            let chunk = chunk.map_err(|_| adapters::invalid_response())?;
            let len = chunk.len().min(remaining);
            remaining -= len;
            let overflow = len < chunk.len();
            if overflow
                && (sender.is_none()
                    || !matches!(native, adapters::Native::Claude | adapters::Native::GptOss))
            {
                return Err(adapters::invalid_response());
            }
            if sender.is_some() {
                // Decode every in-bounds event before the first checkpoint await.
                let texts = decoder.push(&chunk[..len]);
                if chat_stream {
                    let mut reports = decoder.take_chat_observations();
                    if texts.is_err() {
                        // A framing failure withdraws the last report in this batch too.
                        reports.push(None);
                    }
                    if !reports.is_empty() && checkpoints.is_enabled() {
                        let charges = reports.into_iter().map(|report| {
                            route.model_usage(&report?.evidence()).ok()?.model_charges
                        });
                        checkpoints.chat_observations(charges).await;
                    }
                    if lease_lost.is_cancelled() {
                        return Err(AppError::ClientDisconnected);
                    }
                } else if texts.is_err() && native != adapters::Native::Claude {
                    checkpoints.invalidate().await;
                }
                // A later frame can fail in the same read as a valid Messages report.
                if checkpoints.is_enabled()
                    && let Some((protocol, report)) = decoder.checkpoint()
                {
                    let charges = report.ok().and_then(|mut evidence| {
                        if evidence.cache_write == Some(0) {
                            for ttl in &plan.tariff.tariff().contract.cache_write_ttls {
                                evidence.writes.entry(*ttl).or_insert(0);
                            }
                        }
                        route.model_usage(&evidence).ok()?.model_charges
                    });
                    checkpoints.model_observation(protocol, charges).await;
                }
                let texts = texts?;
                // Complete GPT-OSS reports inside the bound still count on overflow.
                // Only Claude message_stop lets delivery ignore the trailing bytes.
                if overflow && !(native == adapters::Native::Claude && decoder.terminal) {
                    return Err(adapters::invalid_response());
                }
                if defer_text {
                    continue;
                }
                for text in texts {
                    if text.is_empty() {
                        continue;
                    }
                    if let Some(tx) = delivery {
                        if drain && (tx.is_closed() || ctx.cancel.is_cancelled()) {
                            delivery = None;
                            continue;
                        }
                        // A failed marker suppresses delivery but leaves the decoder running.
                        if !marked {
                            let attempts = ctx.db.collection::<Document>(ATTEMPTS);
                            let marker = attempts
                                .update_one(
                                    doc! {"_id": &id,"state":"dispatched","output_possible":false},
                                    doc! {"$set":{"output_possible":true}},
                                )
                                .write_concern(mongodb::options::WriteConcern::majority());
                            marked = tokio::select! {
                                biased;
                                () = lease_lost.cancelled(), if chat_stream => return Err(AppError::ClientDisconnected),
                                result = marker => result.is_ok_and(|r| r.modified_count == 1),
                            };
                            if !marked {
                                delivery = None;
                                continue;
                            }
                        }
                        let chunk = adapters::chunk(
                            json!({"content":text}),
                            None,
                            &plan.model.public_id,
                            &ctx.request_id,
                        );
                        tokio::select! {
                            biased;
                            () = lease_lost.cancelled(), if chat_stream => return Err(AppError::ClientDisconnected),
                            _ = ctx.cancel.cancelled(), if drain => delivery = None,
                            result = tx.send(Ok(chunk)) => if result.is_err() {
                                if !drain {return Err(AppError::ClientDisconnected)}
                                delivery = None;
                            },
                        }
                    }
                }
            } else {
                buffer.extend_from_slice(&chunk);
            }
        }
        clean = true;
        Ok::<_, AppError>(())
    };
    let authority = async {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            ctx.authority.check(plan).await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), AppError>(())
    };
    let shutdown = super::shutdown::process();
    let result = tokio::select! {
        biased;
        () = shutdown.stopped() => Err(AppError::ClientDisconnected),
        // GPT-OSS checks lease loss at transport boundaries so an already
        // decoded correction can finish its single bounded checkpoint write.
        _ = lease_lost.cancelled(), if !chat_stream => Err(AppError::ClientDisconnected),
        _ = ctx.cancel.cancelled(), if !drain => Err(AppError::ClientDisconnected),
        r = Box::pin(authority) => r,
        r = tokio::time::timeout_at(deadline, Box::pin(read)) => {
            r.map_err(|_| adapters::invalid_response()).and_then(|r| r)
        }
    };
    drop(upstream);
    let parsed = if sender.is_some() {
        decoder.finish(clean, &ctx.request_id)
    } else if result.is_ok() {
        (|| {
            let family_contract = certification::family_contract(&plan.tariff.tariff().contract);
            let body: Value = if family_contract {
                contract_usage::parse(&buffer)?
            } else {
                serde_json::from_slice(&buffer).map_err(|_| adapters::invalid_response())?
            };
            if matches!(native, adapters::Native::Gemini | adapters::Native::GptOss)
                || family_contract
            {
                contract_usage::final_response(native, &body, family_contract)?;
            }
            let usage = if native == adapters::Native::Gemini {
                &body["usageMetadata"]
            } else {
                &body["usage"]
            };
            Ok((
                adapters::output_contract(
                    native,
                    &body,
                    &ctx.request_id,
                    &plan.tariff.tariff().contract,
                ),
                contract_usage::evidence(native, usage, &plan.tariff.tariff().contract)?,
            ))
        })()
    } else {
        Err(adapters::invalid_response())
    };
    let (out, mut evidence) = match parsed {
        Ok(v) => v,
        Err(error) => {
            if let Some(partial) = decoder.partial_evidence() {
                ctx.db
                    .collection::<Document>(ATTEMPTS)
                    .update_one(
                        doc! {"_id": &id},
                        doc! {"$set": {
                            "partial_evidence": bson::to_bson(&partial)
                                .map_err(|_| adapters::invalid_response())?,
                        }},
                    )
                    .await?;
            }
            pending(
                ctx.db,
                &id,
                "missing_or_invalid_final_evidence",
                Some(status),
                None,
            )
            .await?;
            return Err(error);
        }
    };
    if evidence.cache_write == Some(0) {
        for ttl in &plan.tariff.tariff().contract.cache_write_ttls {
            evidence.writes.entry(*ttl).or_insert(0);
        }
    }
    let usage = match route.model_usage(&evidence) {
        Ok(v) => v,
        Err(error) => {
            pending(ctx.db, &id, "invalid_usage_contract", Some(status), None).await?;
            return Err(
                if certification::family_contract(&plan.tariff.tariff().contract) {
                    adapters::invalid_response()
                } else {
                    error
                },
            );
        }
    };
    ctx.billing
        .settle_deferred(&metered, usage, None, Some(plan.model.public_id.clone()))
        .await?;
    complete_attempt(ctx.db, &id, "evidence_saved", doc! {}).await?;
    if sender.is_some()
        && (delivery.is_none()
            || ctx.cancel.is_cancelled()
            || sender.is_some_and(|tx| tx.is_closed()))
    {
        return Err(AppError::ClientDisconnected);
    }
    let public = public_usage(&evidence, native)?;
    result?;
    let unavailable = |_| AppError::BillingProviderUnavailable("model_response_unavailable".into());
    let mut out = out.map_err(unavailable)?;
    if let Some(turn) = out.claude_turn.take() {
        turn.bind(
            claude_prefix.ok_or_else(adapters::invalid_response)?,
            &mut out.signatures,
        )
        .map_err(unavailable)?;
    }
    signatures::retain(ctx, &plan.model.public_id, &out.signatures)
        .await
        .map_err(unavailable)?;
    if let Some(sender) = sender {
        if defer_text && !out.text.is_empty() {
            sender
                .send(Ok(adapters::chunk(
                    json!({"content":out.text}),
                    None,
                    &plan.model.public_id,
                    &ctx.request_id,
                )))
                .await
                .map_err(|_| AppError::ClientDisconnected)?;
        }
        if !out.calls.is_empty() {
            let calls: Vec<_> = out
                .calls
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let mut c = c.clone();
                    c["index"] = json!(i);
                    c
                })
                .collect();
            sender
                .send(Ok(adapters::chunk(
                    json!({"tool_calls":calls}),
                    None,
                    &plan.model.public_id,
                    &ctx.request_id,
                )))
                .await
                .map_err(|_| AppError::ClientDisconnected)?;
        }
        sender
            .send(Ok(adapters::chunk(
                json!({}),
                Some(out.finish),
                &plan.model.public_id,
                &ctx.request_id,
            )))
            .await
            .map_err(|_| AppError::ClientDisconnected)?;
        sender
            .send(Ok(bytes::Bytes::from(format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({
                    "id": format!("chatcmpl-{}", ctx.request_id),
                    "object": "chat.completion.chunk",
                    "model": plan.model.public_id,
                    "choices": [],
                    "usage": public,
                }),
            ))))
            .await
            .map_err(|_| AppError::ClientDisconnected)?;
        Ok(Value::Null)
    } else {
        Ok(adapters::public_json(
            out,
            &plan.model.public_id,
            &ctx.request_id,
            public,
        ))
    }
}

pub async fn ensure_indexes(db: &mongodb::Database) -> mongodb::error::Result<()> {
    signatures::ensure_indexes(db).await?;
    db.collection::<Document>(ATTEMPTS)
        .create_indexes([
            doc! {"state":1,"lease_until":1},
            doc! {"state":1,"created_at":1,"_id":1},
            doc! {"state":1,"over_daily_cap":1,"last_review_at":1,"_id":1,"manual_review_day":1},
        ].map(|keys| mongodb::IndexModel::builder().keys(keys).build()))
        .await?;
    Ok(())
}
/// No provider in this stateless cohort guarantees a billable usage lookup.
/// One CAS per expired attempt diagnoses the uncertainty; it NEVER releases or
/// fabricates consumption. Existing component-intent recovery finishes known work.
pub(crate) async fn recover(db: &mongodb::Database) -> AppResult<u64> {
    let mut n = 0;
    let mut failures = billing::recovery_batch::Failures::default();
    let mut failed_ids = Vec::new();
    for _ in 0..billing::recovery_batch::limit(100) {
        if !crate::services::billing::reconcile::continue_reconcile() {
            break;
        }
        let token = uuid::Uuid::new_v4().to_string();
        let mut filter = doc! {"state":{"$in":["dispatched","recovering"]},"lease_until":{"$lt":bson::DateTime::now()}};
        if !failed_ids.is_empty() {
            filter.insert("_id", doc! {"$nin":&failed_ids});
        }
        let row = db
            .collection::<Document>(ATTEMPTS)
            .find_one_and_update(
                filter.clone(),
                doc! {"$set": {
                    "state": "recovering",
                    "recovery_token": &token,
                    "lease_until": bson::DateTime::from_chrono(
                        Utc::now() + chrono::Duration::seconds(30)
                    ),
                    "updated_at": bson::DateTime::now(),
                }},
            )
            .await;
        let row = match row {
            Ok(row) => row,
            Err(error) if billing::recovery_batch::document_rejected(&error) => {
                let raw = db.collection::<Document>(ATTEMPTS).find_one(filter).await?;
                let Some(raw) = raw else {
                    return Err(error.into());
                };
                failed_ids.push(raw.get("_id").cloned().unwrap_or(bson::Bson::Null));
                failures.note(error.into());
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        let Some(row) = row else { break };
        let result: AppResult<u64> = billing::recovery_batch::work(async {
            let id = row
                .get_str("_id")
                .map_err(|_| adapters::invalid_response())?;
            // The expired attempt was claimed above; its executor no longer owns it.
            billing::usage_checkpoint::recover_request(db, id, None).await?;
            // A crash after saving evidence is already recoverable through PR 2.
            let known = db
                .collection::<Document>("usage_meter")
                .find_one(
                    doc! {"billing_request_id":id,"model_tariff.evidence_digest":{"$type":"string"}},
                )
                .await?
                .is_some();
            let fence = doc! {"_id":id,"state":"recovering","recovery_token":&token};
            if !known {
                db.collection::<Document>("usage_meter")
                    .update_many(
                        doc! {"billing_request_id":id,"quantity":bson::Bson::Null,"released":false},
                        doc! {"$set":{"last_error":"model_usage_pending"}},
                    )
                    .await?;
                return review::transition(db,fence,"executor_lost",None,None).await;
            }
            let result = db
                .collection::<Document>(ATTEMPTS)
                .update_one(
                    fence,
                    doc! {"$set":{"state":"evidence_saved","updated_at":bson::DateTime::now()},"$unset":{"recovery_token":""}},
                )
                .await?;
            Ok(result.modified_count)
        }).await;
        match result {
            Ok(count) => n += count,
            Err(error) => {
                failed_ids.push(row.get("_id").cloned().unwrap_or(bson::Bson::Null));
                failures.note(error);
            }
        }
    }
    failures.finish(n)
}
#[cfg(test)]
pub(crate) mod tests;

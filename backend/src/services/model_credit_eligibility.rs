//! Read-only model funding observations. This module never materializes credentials.
use crate::{
    errors::{AppError, AppResult},
    models::{
        credits::Credits,
        downstream_service::InferenceWireProtocol,
        service_billing::{BillingMetric, PricingSyncStatus},
        usage_meter::CredentialClass,
        user::{User, UserType},
        user_service::UserService,
    },
    services::{
        billing::{BillingIngress, BillingRouteContext, BillingService, NodeIntent},
        key_service, llm_gateway_service, proxy_service,
    },
};
use chrono::{DateTime, Utc};
use mongodb::{
    Database,
    bson::{Document, doc},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub version: u32,
    pub connection_id: String,
    pub protocol: String,
    pub model: String,
    pub maximum_credits: Credits,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Eligible,
    Insufficient,
    Unsupported,
    TemporarilyUnverifiable,
}

#[derive(Debug, Serialize)]
pub struct Observation {
    pub version: u32,
    pub status: Status,
    pub reason: &'static str,
    pub observed_at: DateTime<Utc>,
    pub maximum_credits: Credits,
    pub pricing_revision: Option<String>,
}
impl Observation {
    pub fn new(query: &Query, status: Status, reason: &'static str) -> Self {
        Self {
            version: 1,
            status,
            reason,
            observed_at: Utc::now(),
            maximum_credits: query.maximum_credits,
            pricing_revision: None,
        }
    }
}
impl Query {
    pub fn validate(&self) -> AppResult<()> {
        if self.maximum_credits <= Credits::ZERO
            || self.maximum_credits > Credits::from_whole(1_000_000)
            || self.model.is_empty()
            || self.model.len() > 256
            || self.model.chars().any(char::is_control)
            || uuid::Uuid::parse_str(&self.connection_id).is_err()
        {
            return Err(AppError::ValidationError(
                "A valid connection, model and positive ceiling up to 1000000 Credits are required"
                    .into(),
            ));
        }
        Ok(())
    }
}

/// `actor` and the effective allowlist come exclusively from authenticated context.
pub async fn observe(
    db: &Database,
    billing: &BillingService,
    actor: &str,
    scope: Option<&[String]>,
    key_id: Option<&str>,
    query: &Query,
) -> AppResult<Observation> {
    query.validate()?;
    let resolved = proxy_service::read_connection_authority(db, actor, &query.connection_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Connection not found".into()))?;
    key_service::ensure_api_key_service_scope(
        scope,
        std::slice::from_ref(&resolved.user_service_id),
    )?;
    let unsupported = |reason| Observation::new(query, Status::Unsupported, reason);
    if query.version != 1 || query.protocol != "openai_chat" {
        return Ok(unsupported("protocol_unsupported"));
    }
    let owner = db
        .collection::<UserService>(crate::models::user_service::COLLECTION_NAME)
        .find_one(doc! {"_id": &resolved.user_service_id, "is_active": true, "deleted_at": null})
        .await?
        .ok_or_else(|| AppError::NotFound("Connection not found".into()))?;
    let person = db
        .collection::<User>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id": actor})
        .await?;
    if owner.user_id != actor
        || !person.is_some_and(|p| p.user_type == UserType::Person)
        || resolved.org_routing.is_some()
        || resolved.pool_selection.is_some()
        || resolved.node_id.is_some()
        || resolved.target.target_id.is_some()
        || resolved.target.catalog_slug.is_none()
        || resolved.target.service.offering_kind
            != crate::models::downstream_service::OfferingKind::AiService
        || resolved
            .target
            .service
            .inference
            .as_ref()
            .is_none_or(|i| i.wire_protocol != InferenceWireProtocol::OpenaiCompletions)
    {
        return Ok(unsupported("route_unsupported"));
    }
    if let Some(key_id) = key_id
        && db
            .collection::<Document>(crate::models::agent_service_binding::COLLECTION_NAME)
            .find_one(doc! {"api_key_id": key_id, "user_service_id": &owner.id})
            .projection(doc! {"_id":1})
            .await?
            .is_some()
    {
        return Ok(unsupported("credential_override_unsupported"));
    }
    let class = llm_gateway_service::credential_class(
        true,
        resolved.master_credential,
        resolved.credential_source.as_deref(),
        &resolved.target,
    );
    if class == CredentialClass::NoAuth {
        return Ok(unsupported("billing_not_required"));
    }
    let Some(prices) = resolved.target.service.billing.as_ref() else {
        return Ok(unsupported("pricing_route_unsupported"));
    };
    if prices.managed_execution.is_some() {
        return Ok(unsupported("route_unsupported"));
    }
    let lane = if class == CredentialClass::NyxidManagedMaster {
        prices.platform_key_pricing.as_ref()
    } else {
        prices.byok_pricing.as_ref()
    };
    let Some(lane) = lane else {
        return Ok(unsupported("pricing_route_unsupported"));
    };
    if lane.sync_status != PricingSyncStatus::Synced {
        return Ok(Observation::new(
            query,
            Status::TemporarilyUnverifiable,
            "pricing_unavailable",
        ));
    }
    if lane.metric != BillingMetric::Tokens
        || !lane.components.is_empty()
        || !lane.operations.is_empty()
        || !lane.model_prices.is_empty()
    {
        return Ok(unsupported("pricing_route_unsupported"));
    }
    let payer = billing
        .owner_resolver()
        .resolve_for_ordinary_execution(actor, &owner.user_id, class)
        .await?;
    let ctx = BillingRouteContext::new(
        BillingIngress::Proxy,
        String::new(),
        payer.owner_id,
        actor.into(),
        key_id.map(str::to_owned),
        Some(owner.id),
        Some(resolved.target.service.id.clone()),
        Some(resolved.target.service.slug.clone()),
        NodeIntent::Direct,
        resolved.target.auth_method.clone(),
        class,
        BillingMetric::Tokens,
        Some(prices),
        billing.resale_enabled(),
    );
    if ctx.resale.is_some() || !ctx.service_platform_billable {
        return Ok(unsupported("pricing_route_unsupported"));
    }
    billing.observe_model_credit(&ctx, query).await
}

use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        credit_grant::CreditGrant,
        credit_offer::{CreditOffer, OfferAudience, OfferState},
        credits::Credits,
    },
    mw::{
        auth::{AuthMethod, AuthUser, OptionalAuthUser, require_first_party_human},
        rate_limit::resolve_client_ip_for_rate_limit,
    },
    services::{
        audit_service::AuditActor,
        billing::offers::{
            self, ClaimState,
            admin::{
                self, CreateCreditOffer, CreditOfferExpiry, EditCreditOffer, OfferLimit, Page,
                timestamp,
            },
        },
        coordination_service::RateWindowStore,
    },
};
use axum::{
    Json, Router,
    extract::{
        ConnectInfo, FromRequestParts, Path, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
    http::{HeaderMap, HeaderValue, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, time::Duration};
use utoipa::ToSchema;
use uuid::Uuid;

async fn private(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/offers", get(list_credit_offers))
        .route("/offers/{id}", get(get_credit_offer))
        .route("/offers/{id}/claim", post(claim_credit_offer))
        .layer(axum::middleware::map_response(private))
}

pub fn admin_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/credits/offers",
            get(admin_list_credit_offers).post(create_credit_offer),
        )
        .merge(super::billing_refills::routes())
        .route("/credits/offers/{id}", patch(edit_credit_offer))
        .route("/credits/offers/{id}/claims", get(list_credit_offer_claims))
        .layer(axum::middleware::map_response(private))
}

pub(crate) struct PublicOfferEnabled;
impl FromRequestParts<AppState> for PublicOfferEnabled {
    type Rejection = Response;
    async fn from_request_parts(_: &mut Parts, state: &AppState) -> Result<Self, Response> {
        match offers::require_enabled(&state.db, state.config.billing_allocations_enabled).await {
            Ok(()) => Ok(Self),
            Err(
                error @ (AppError::SecurityReadinessUnavailable
                | AppError::BillingProviderUnavailable(_)),
            ) => {
                let mut body = error.response_body();
                body.message = "Credit offers are temporarily unavailable".into();
                Err((error.status_code(), Json(body)).into_response())
            }
            Err(error) => Err(error.into_response()),
        }
    }
}

fn browser(auth: &AuthUser, headers: &HeaderMap) -> AppResult<()> {
    if auth.auth_method != AuthMethod::Session
        || auth.session_id.is_none()
        || headers.contains_key(header::AUTHORIZATION)
        || headers.contains_key("x-api-key")
        || auth.assistant_agent_owner_id.is_some()
        || auth.org_agent_access.is_some()
        || auth.assistant_chat.is_some()
        || require_first_party_human(auth).is_err()
    {
        return Err(AppError::Forbidden(
            "A personal browser session is required".into(),
        ));
    }
    Ok(())
}

pub(crate) struct Admin(pub(super) AuditActor);
impl FromRequestParts<AppState> for Admin {
    type Rejection = AppError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> AppResult<Self> {
        offers::require_enabled(&state.db, state.config.billing_allocations_enabled).await?;
        let auth = AuthUser::from_request_parts(parts, state).await?;
        browser(&auth, &parts.headers)?;
        if parts.method != axum::http::Method::GET {
            crate::mw::csrf::check_websocket_origin(
                &state.config,
                &auth.auth_method,
                &parts.headers,
            )?;
        }
        super::admin_helpers::require_admin(state, &auth).await?;
        Ok(Self(AuditActor::from_auth_user(&auth)))
    }
}

fn invalid<E>(_: E) -> AppError {
    AppError::ValidationError("Invalid offer request".into())
}

fn id(raw: &str) -> AppResult<String> {
    Uuid::parse_str(raw)
        .map(|id| id.to_string())
        .map_err(|_| offers::missing())
}

async fn admit(state: &AppState, namespace: &str, key: &str, limit: u64) -> AppResult<()> {
    let minute = Duration::from_secs(60);
    let window = RateWindowStore::admit(&state.db, namespace, key, limit, minute).await?;
    if !window.allowed {
        let remaining = (window.reset_at - window.updated_at)
            .num_milliseconds()
            .max(0) as u64;
        let retry_after = remaining.div_ceil(1_000).clamp(1, minute.as_secs());
        return Err(AppError::RateLimitedWithRetry { retry_after });
    }
    Ok(())
}

async fn admit_address(state: &AppState, headers: &HeaderMap, peer: SocketAddr) -> AppResult<()> {
    let ip = resolve_client_ip_for_rate_limit(headers, Some(peer), &state.config.trusted_proxy_ips)
        .ok_or_else(|| AppError::ValidationError("Missing client address".into()))?;
    admit(state, "credit_offer_address", &ip.to_string(), 600).await
}

#[derive(Serialize, ToSchema)]
pub struct CreditOfferReceipt {
    id: String,
    expires_at: String,
    pending: bool,
}

#[derive(Serialize, ToSchema)]
pub struct CreditOfferView {
    id: String,
    version: i64,
    title: String,
    amount: Credits,
    starts_at: String,
    ends_at: String,
    expiry: CreditOfferExpiry,
    restricted: bool,
    state: ClaimState,
    receipt: Option<CreditOfferReceipt>,
}

fn view(
    offer: CreditOffer,
    state: ClaimState,
    grant: Option<CreditGrant>,
) -> AppResult<CreditOfferView> {
    let (scope, limits) = match &grant {
        Some(g) => (&g.scope, &g.service_limits),
        None => (&offer.scope, &offer.service_limits),
    };
    let restricted = !scope.all_services || !limits.is_empty();
    let receipt = if let Some(g) = grant {
        Some(CreditOfferReceipt {
            id: g.id,
            expires_at: timestamp(
                g.expires_at
                    .ok_or_else(|| AppError::Internal("Missing offer expiry".into()))?,
            ),
            pending: g.issued_ledgered_at.is_none(),
        })
    } else {
        None
    };
    Ok(CreditOfferView {
        id: offer.id,
        version: offer.version,
        title: offer.title,
        amount: offer.amount,
        starts_at: timestamp(offer.starts_at),
        ends_at: timestamp(offer.ends_at),
        expiry: offer.expiry.into(),
        restricted,
        state,
        receipt,
    })
}

#[derive(Serialize, ToSchema)]
pub struct CreditOffers {
    enabled: bool,
    refills: bool,
    items: Vec<CreditOfferView>,
}

#[utoipa::path(
    get, path = "/api/v1/billing/offers", tag = "Billing",
    responses((status = 200, body = CreditOffers)),
    security((), ("session_cookie" = []))
)]
pub(crate) async fn list_credit_offers(
    State(state): State<AppState>,
    OptionalAuthUser(auth): OptionalAuthUser,
    headers: HeaderMap,
) -> AppResult<Json<CreditOffers>> {
    let enabled = offers::require_enabled(&state.db, state.config.billing_allocations_enabled)
        .await
        .is_ok();
    let mut items = vec![];
    if enabled && let Some(user) = auth.filter(|u| browser(u, &headers).is_ok()) {
        for offer in offers::claimable(&state.db, &user.user_id.to_string()).await? {
            items.push(view(offer, ClaimState::Claimable, None)?);
        }
    }
    Ok(Json(CreditOffers {
        enabled,
        refills: enabled
            && crate::services::billing::refills::require_ready(&state.db)
                .await
                .is_ok(),
        items,
    }))
}

#[utoipa::path(
    get, path = "/api/v1/billing/offers/{id}", tag = "Billing",
    params(("id" = String, Path)),
    responses((status = 200, body = CreditOfferView)),
    security((), ("session_cookie" = []))
)]
pub(crate) async fn get_credit_offer(
    _: PublicOfferEnabled,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    OptionalAuthUser(auth): OptionalAuthUser,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> AppResult<Json<CreditOfferView>> {
    let id = id(&raw)?;
    let user_id = auth
        .filter(|u| browser(u, &headers).is_ok())
        .map(|u| u.user_id.to_string());
    if let Some(user) = &user_id
        && let Some(grant) = offers::receipt(&state.db, &id, user).await?
    {
        return Ok(Json(view(
            offers::published(&state.db, &id).await?,
            ClaimState::Claimed,
            Some(grant),
        )?));
    }
    admit_address(&state, &headers, peer).await?;
    let (offer, status) = offers::viewer_state(&state.db, &id, user_id.as_deref()).await?;
    if let Some(user) = &user_id
        && let Some(grant) = offers::receipt(&state.db, &id, user).await?
    {
        return Ok(Json(view(
            offers::published(&state.db, &id).await?,
            ClaimState::Claimed,
            Some(grant),
        )?));
    }
    Ok(Json(view(offer, status, None)?))
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ClaimCreditOffer {
    version: i64,
}

#[utoipa::path(
    post, path = "/api/v1/billing/offers/{id}/claim", tag = "Billing",
    params(("id" = String, Path)),
    request_body = ClaimCreditOffer,
    responses((status = 200, body = CreditOfferView)),
    security(("session_cookie" = []))
)]
pub(crate) async fn claim_credit_offer(
    _: PublicOfferEnabled,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    auth: AuthUser,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Result<Json<ClaimCreditOffer>, JsonRejection>,
) -> AppResult<Json<CreditOfferView>> {
    browser(&auth, &headers)?;
    crate::mw::csrf::check_websocket_origin(&state.config, &auth.auth_method, &headers)?;
    let id = id(&raw)?;
    let actor = AuditActor::from_auth_user(&auth);
    if let Some(grant) = offers::receipt(&state.db, &id, &actor.user_id).await? {
        return Ok(Json(view(
            offers::published(&state.db, &id).await?,
            ClaimState::Claimed,
            Some(grant),
        )?));
    }
    admit_address(&state, &headers, peer).await?;
    admit(&state, "credit_offer_person", &actor.user_id, 5).await?;
    let Json(body) = body.map_err(invalid)?;
    if body.version < 1 {
        return Err(invalid(()));
    }
    let (offer, grant) = offers::claim(&state.db, &actor, &id, body.version).await?;
    Ok(Json(view(offer, ClaimState::Claimed, Some(grant))?))
}

#[derive(Serialize, ToSchema)]
pub struct AdminCreditOffer {
    id: String,
    version: i64,
    state: OfferState,
    count: i64,
    created_at: String,
    title: String,
    amount: Credits,
    starts_at: String,
    ends_at: String,
    expiry: CreditOfferExpiry,
    audience: OfferAudience,
    join_at: String,
    max_claims: i64,
    all_services: bool,
    service_refs: Vec<String>,
    service_limits: Vec<OfferLimit>,
}

impl From<CreditOffer> for AdminCreditOffer {
    fn from(o: CreditOffer) -> Self {
        Self {
            state: o.state,
            service_limits: admin::limits(&o),
            id: o.id,
            version: o.version,
            count: o.count,
            created_at: timestamp(o.created_at),
            title: o.title,
            amount: o.amount,
            starts_at: timestamp(o.starts_at),
            ends_at: timestamp(o.ends_at),
            expiry: o.expiry.into(),
            audience: o.audience,
            join_at: timestamp(o.join_at),
            max_claims: o.max_claims,
            all_services: o.scope.all_services,
            service_refs: o.scope.service_ids,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub struct AdminCreditOffers {
    items: Vec<AdminCreditOffer>,
    next: Option<String>,
}

#[utoipa::path(
    get, path = "/api/v1/admin/credits/offers", tag = "Admin Credits",
    params(("after" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = AdminCreditOffers)),
    security(("session_cookie" = []))
)]
pub(crate) async fn admin_list_credit_offers(
    _: Admin,
    State(state): State<AppState>,
    query: Result<Query<Page>, QueryRejection>,
) -> AppResult<Json<AdminCreditOffers>> {
    let Query(page) = query.map_err(invalid)?;
    let mut rows = admin::offers(&state.db, &page).await?;
    let next = paginate(&mut rows, page.size()?, |o| &o.id);
    Ok(Json(AdminCreditOffers {
        items: rows.into_iter().map(Into::into).collect(),
        next,
    }))
}

fn paginate<T>(rows: &mut Vec<T>, limit: i64, id: impl Fn(&T) -> &String) -> Option<String> {
    if rows.len() <= limit as usize {
        return None;
    }
    rows.truncate(limit as usize);
    rows.last().map(id).cloned()
}

#[utoipa::path(
    post, path = "/api/v1/admin/credits/offers", tag = "Admin Credits",
    request_body = CreateCreditOffer,
    responses((status = 200, body = AdminCreditOffer)),
    security(("session_cookie" = []))
)]
pub(crate) async fn create_credit_offer(
    Admin(actor): Admin,
    State(state): State<AppState>,
    body: Result<Json<CreateCreditOffer>, JsonRejection>,
) -> AppResult<Json<AdminCreditOffer>> {
    let Json(body) = body.map_err(invalid)?;
    Ok(Json(admin::create(&state.db, &actor, body).await?.into()))
}

#[utoipa::path(
    patch, path = "/api/v1/admin/credits/offers/{id}", tag = "Admin Credits",
    params(("id" = String, Path)),
    request_body = EditCreditOffer,
    responses((status = 200, body = AdminCreditOffer)),
    security(("session_cookie" = []))
)]
pub(crate) async fn edit_credit_offer(
    Admin(actor): Admin,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    body: Result<Json<EditCreditOffer>, JsonRejection>,
) -> AppResult<Json<AdminCreditOffer>> {
    let Json(body) = body.map_err(invalid)?;
    Ok(Json(
        admin::edit(&state.db, &actor, &id(&raw)?, body)
            .await?
            .into(),
    ))
}

#[derive(Serialize, ToSchema)]
pub struct AdminOfferClaim {
    id: String,
    user_id: String,
    user_name: Option<String>,
    user_email: Option<String>,
    claimed_at: String,
}

#[derive(Serialize, ToSchema)]
pub struct CreditOfferClaims {
    items: Vec<AdminOfferClaim>,
    next: Option<String>,
}

#[utoipa::path(
    get, path = "/api/v1/admin/credits/offers/{id}/claims", tag = "Admin Credits",
    params(("id" = String, Path), ("after" = Option<Uuid>, Query), ("limit" = Option<i64>, Query)),
    responses((status = 200, body = CreditOfferClaims)),
    security(("session_cookie" = []))
)]
pub(crate) async fn list_credit_offer_claims(
    _: Admin,
    State(state): State<AppState>,
    Path(raw): Path<String>,
    query: Result<Query<Page>, QueryRejection>,
) -> AppResult<Json<CreditOfferClaims>> {
    let Query(page) = query.map_err(invalid)?;
    let mut rows = admin::claims(&state.db, &id(&raw)?, &page).await?;
    let next = paginate(&mut rows, page.size()?, |c| &c.id);
    let users = admin::claimants(&state.db, &rows).await?;
    let items = rows
        .into_iter()
        .map(|claim| {
            let user = users.get(&claim.user_id);
            AdminOfferClaim {
                id: claim.id,
                user_id: claim.user_id,
                user_name: user.and_then(|u| u.display_name.clone()),
                user_email: user.and_then(|u| u.email.clone()),
                claimed_at: timestamp(claim.claimed_at),
            }
        })
        .collect();
    Ok(Json(CreditOfferClaims { items, next }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_browser_sessions_can_claim() {
        let mut auth = crate::test_utils::test_auth_user(&Uuid::new_v4().to_string());
        let headers = HeaderMap::new();
        assert!(browser(&auth, &headers).is_err());
        auth.session_id = Some(Uuid::new_v4());
        assert!(browser(&auth, &headers).is_ok());
        for key in ["authorization", "x-api-key"] {
            let mut other = headers.clone();
            other.insert(key, HeaderValue::from_static("fixture"));
            assert!(browser(&auth, &other).is_err());
        }
        for method in [
            AuthMethod::AccessToken,
            AuthMethod::ApiKey,
            AuthMethod::ServiceAccount,
            AuthMethod::Relay,
            AuthMethod::Delegated,
        ] {
            auth.auth_method = method;
            assert!(browser(&auth, &headers).is_err());
        }
        auth.auth_method = AuthMethod::Session;
        auth.oauth_client_id = Some("app".into());
        assert!(browser(&auth, &headers).is_err());
        auth.oauth_client_id = None;
        auth.assistant_agent_owner_id = Some("agent".into());
        assert!(browser(&auth, &headers).is_err());
    }
}

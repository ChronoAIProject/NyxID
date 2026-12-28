use axum::{
    Json,
    extract::{Path, Query, State},
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        billing_credit_transfer::CreditTransferSourceKind,
        billing_funding_link::{BillingFundingLink, FundingLinkPeriodKind, FundingLinkStatus},
        credits::Credits,
    },
    mw::auth::AuthUser,
    services::billing::{
        funding_links::{self, LinkTerms},
        transfers::wallet,
    },
};

#[derive(Debug, Deserialize, ToSchema)]
pub struct FundingTermsRequest {
    pub allowed_source_kinds: Vec<CreditTransferSourceKind>,
    pub threshold: Credits,
    pub replenish_amount: Credits,
    pub period_kind: Option<FundingLinkPeriodKind>,
    pub period_limit: Option<Credits>,
    pub total_limit: Credits,
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(default = "default_cooldown")]
    pub cooldown_secs: i64,
    pub consent_confirmed: bool,
}
fn default_cooldown() -> i64 {
    300
}
impl FundingTermsRequest {
    fn into_terms(self, state: &AppState) -> AppResult<LinkTerms> {
        if !self.consent_confirmed {
            return Err(AppError::ValidationError(
                "Donor consent is required".into(),
            ));
        }
        if self
            .allowed_source_kinds
            .contains(&CreditTransferSourceKind::Wallet)
            && !wallet::supported(state.billing.lago_client().as_deref())
        {
            return Err(AppError::CreditTransferUnsupported(
                "A compatible atomic provider is required".into(),
            ));
        }
        Ok(LinkTerms {
            allowed_source_kinds: self.allowed_source_kinds,
            threshold: self.threshold,
            replenish_amount: self.replenish_amount,
            period_kind: self.period_kind,
            period_limit: self.period_limit,
            total_limit: self.total_limit,
            expires_at: self.expires_at,
            cooldown_secs: self.cooldown_secs,
        })
    }
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateLinkRequest {
    pub org_id: String,
    #[serde(default)]
    pub attach_now: bool,
    #[serde(flatten)]
    pub terms: FundingTermsRequest,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateLinkRequest {
    pub expected_revision: i64,
    #[serde(default)]
    pub attach_now: bool,
    #[serde(flatten)]
    pub terms: FundingTermsRequest,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct RevisionRequest {
    pub expected_revision: i64,
}
#[derive(Debug, Deserialize, ToSchema)]
pub struct AttachRequest {
    pub expected_consent_revision: i64,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct FundingLinkResponse {
    pub id: String,
    pub org_id: String,
    pub donor_user_id: String,
    pub is_caller_donor: bool,
    pub revision: i64,
    pub consent_revision: i64,
    pub status: FundingLinkStatus,
    pub paused_by_donor: bool,
    pub paused_by_org: bool,
    pub donor_display_name: Option<String>,
    pub org_name: Option<String>,
    pub allowed_source_kinds: Vec<CreditTransferSourceKind>,
    pub threshold: Credits,
    pub replenish_amount: Credits,
    pub period_kind: Option<FundingLinkPeriodKind>,
    pub period_limit: Option<Credits>,
    pub total_limit: Credits,
    pub expires_at: Option<DateTime<Utc>>,
    pub cooldown_secs: i64,
    pub total_transferred: Credits,
    pub total_reserved: Credits,
    pub current_period_transferred: Credits,
    pub current_period_reserved: Credits,
    pub current_period_start: Option<DateTime<Utc>>,
    pub active_replenishment_transfer_id: Option<String>,
    pub last_replenished_at: Option<DateTime<Utc>>,
    pub last_failure_code: Option<String>,
}
fn response(row: BillingFundingLink, actor: &str) -> Json<FundingLinkResponse> {
    Json(FundingLinkResponse {
        id: row.id,
        org_id: row.org_id,
        is_caller_donor: row.donor_user_id == actor,
        donor_user_id: row.donor_user_id,
        revision: row.revision,
        consent_revision: row.consent_revision,
        status: row.status,
        paused_by_donor: row.paused_by_donor,
        paused_by_org: row.paused_by_org,
        donor_display_name: None,
        org_name: None,
        allowed_source_kinds: row.allowed_source_kinds,
        threshold: row.threshold,
        replenish_amount: row.replenish_amount,
        period_kind: row.period_kind,
        period_limit: row.period_limit,
        total_limit: row.total_limit,
        expires_at: row.expires_at,
        cooldown_secs: row.cooldown_secs,
        total_transferred: row.total_transferred,
        total_reserved: row.total_reserved,
        current_period_transferred: row.current_period_transferred,
        current_period_reserved: row.current_period_reserved,
        current_period_start: row.current_period_start,
        active_replenishment_transfer_id: row.active_replenishment_transfer_id,
        last_replenished_at: row.last_replenished_at,
        last_failure_code: row.last_failure_code,
    })
}
#[derive(Debug, Deserialize)]
pub struct LinkListQuery {
    pub owner_id: Option<String>,
    pub include_revoked: Option<bool>,
}
#[derive(Debug, Serialize, ToSchema)]
pub struct LinkListResponse {
    pub links: Vec<FundingLinkResponse>,
    pub wallet_transfer_supported: bool,
}

#[utoipa::path(get, operation_id = "billing_funding_links_list",path="/api/v1/billing/funding-links",tag="Billing",
    params(("owner_id"=Option<String>,Query,description="Organization view requires administrator authority"),
        ("include_revoked"=Option<bool>,Query,description="Include revoked links")),
    responses((status=200,body=LinkListResponse)),security(("bearer_auth"=[])))]
pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<LinkListQuery>,
) -> AppResult<Json<LinkListResponse>> {
    let actor = super::billing_transfers::human_actor(&state, &auth).await?;
    let links = funding_links::list(&state.db, &actor, query.owner_id.as_deref()).await?;
    let labels = funding_links::labels(&state.db, &links).await?;
    Ok(Json(LinkListResponse {
        links: links
            .into_iter()
            .filter(|row| {
                query.include_revoked == Some(true) || row.status != FundingLinkStatus::Revoked
            })
            .map(|row| {
                let mut dto = response(row, &actor).0;
                dto.donor_display_name = labels.get(&dto.donor_user_id).cloned();
                dto.org_name = labels.get(&dto.org_id).cloned();
                dto
            })
            .collect(),
        wallet_transfer_supported: wallet::supported(state.billing.lago_client().as_deref()),
    }))
}

#[utoipa::path(post, operation_id = "billing_funding_links_create",path="/api/v1/billing/funding-links",tag="Billing",request_body=CreateLinkRequest,responses((status=200,body=FundingLinkResponse)),security(("bearer_auth"=[])))]
pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(body): Json<CreateLinkRequest>,
) -> AppResult<Json<FundingLinkResponse>> {
    let actor = super::billing_transfers::human_actor(&state, &auth).await?;
    if !state.billing.billing_enabled() {
        return Err(AppError::Forbidden(
            "Organization credit funding is unavailable".into(),
        ));
    }
    let terms = body.terms.into_terms(&state)?;
    Ok(response(
        funding_links::create(&state.db, &actor, &body.org_id, terms, body.attach_now).await?,
        &actor,
    ))
}

#[utoipa::path(put,path="/api/v1/billing/funding-links/{id}",tag="Billing",params(("id"=String,Path)),request_body=UpdateLinkRequest,responses((status=200,body=FundingLinkResponse)),security(("bearer_auth"=[])))]
pub async fn update(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<UpdateLinkRequest>,
) -> AppResult<Json<FundingLinkResponse>> {
    let actor = super::billing_transfers::human_actor(&state, &auth).await?;
    if !state.billing.billing_enabled() {
        return Err(AppError::Forbidden(
            "Organization credit funding is unavailable".into(),
        ));
    }

    let terms = body.terms.into_terms(&state)?;
    Ok(response(
        funding_links::update(
            &state.db,
            &actor,
            &id,
            body.expected_revision,
            terms,
            body.attach_now,
        )
        .await?,
        &actor,
    ))
}

#[utoipa::path(post,path="/api/v1/billing/funding-links/{id}/attach",tag="Billing",params(("id"=String,Path)),request_body=AttachRequest,responses((status=200,body=FundingLinkResponse)),security(("bearer_auth"=[])))]
pub async fn attach(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<AttachRequest>,
) -> AppResult<Json<FundingLinkResponse>> {
    let actor = super::billing_transfers::human_actor(&state, &auth).await?;
    if !state.billing.billing_enabled() {
        return Err(AppError::Forbidden(
            "Organization credit funding is unavailable".into(),
        ));
    }

    Ok(response(
        funding_links::attach(&state.db, &actor, &id, body.expected_consent_revision).await?,
        &actor,
    ))
}
#[utoipa::path(post,path="/api/v1/billing/funding-links/{id}/pause",tag="Billing",
    params(("id"=String,Path)),request_body=RevisionRequest,
    responses((status=200,body=FundingLinkResponse)),security(("bearer_auth"=[])))]
pub async fn pause(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<RevisionRequest>,
) -> AppResult<Json<FundingLinkResponse>> {
    let actor = super::billing_transfers::human_actor(&state, &auth).await?;
    Ok(response(
        funding_links::set_paused(&state.db, &actor, &id, body.expected_revision, true).await?,
        &actor,
    ))
}
#[utoipa::path(post,path="/api/v1/billing/funding-links/{id}/resume",tag="Billing",
    params(("id"=String,Path)),request_body=RevisionRequest,
    responses((status=200,body=FundingLinkResponse)),security(("bearer_auth"=[])))]
pub async fn resume(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<RevisionRequest>,
) -> AppResult<Json<FundingLinkResponse>> {
    let actor = super::billing_transfers::human_actor(&state, &auth).await?;
    if !state.billing.billing_enabled() {
        return Err(AppError::Forbidden(
            "Organization credit funding is unavailable".into(),
        ));
    }

    Ok(response(
        funding_links::set_paused(&state.db, &actor, &id, body.expected_revision, false).await?,
        &actor,
    ))
}
#[utoipa::path(post,path="/api/v1/billing/funding-links/{id}/disconnect",tag="Billing",
    params(("id"=String,Path)),request_body=RevisionRequest,
    responses((status=200,body=FundingLinkResponse)),security(("bearer_auth"=[])))]
pub async fn disconnect(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    Json(body): Json<RevisionRequest>,
) -> AppResult<Json<FundingLinkResponse>> {
    let actor = super::billing_transfers::human_actor(&state, &auth).await?;
    Ok(response(
        funding_links::disconnect(&state.db, &actor, &id, body.expected_revision).await?,
        &actor,
    ))
}

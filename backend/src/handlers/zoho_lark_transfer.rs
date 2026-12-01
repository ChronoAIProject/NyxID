use crate::{
    AppState,
    errors::AppResult,
    models::zoho_lark_transfer::{TransferScope, TransferState},
    mw::auth::{AuthUser, require_first_party_human},
    services::zoho_lark_transfer::{self as transfer, Receipt},
};
use axum::{
    Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
#[serde(untagged)]
pub enum ReviewResponse {
    Pending {
        status: &'static str,
        id: String,
        confirmation: String,
        filename: String,
        size: usize,
    },
    Receipt(Receipt),
}

pub async fn review(
    State(state): State<AppState>,
    auth: AuthUser,
    Json(scope): Json<TransferScope>,
) -> AppResult<Json<ReviewResponse>> {
    require_first_party_human(&auth)?;
    let row = Box::pin(transfer::review(&state, &auth, scope)).await?;
    Ok(Json(if row.state == TransferState::Reviewed {
        ReviewResponse::Pending {
            status: "confirmation_required",
            id: row.id,
            confirmation: row.confirmation,
            filename: row.review.filename,
            size: row.review.size,
        }
    } else {
        ReviewResponse::Receipt(transfer::receipt(&row)?)
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Confirmation {
    confirmation: uuid::Uuid,
}

pub async fn confirm(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<uuid::Uuid>,
    Json(body): Json<Confirmation>,
) -> AppResult<Json<Receipt>> {
    require_first_party_human(&auth)?;
    Ok(Json(
        Box::pin(transfer::confirm(
            &state,
            &auth,
            &id.to_string(),
            &body.confirmation.to_string(),
        ))
        .await?,
    ))
}

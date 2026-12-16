//! Compatibility stub for released mobile apps.
//!
//! Released mobile app versions call `GET /api/v1/remote-machines?limit=100`
//! inside `Promise.all` on every Machines inventory load (`machinesApi.ts`).
//! Hosted Remote Machines are removed; this read-only endpoint stays mounted
//! solely so those clients keep listing and managing local machines.

use axum::Json;
use serde::Serialize;

use crate::{errors::AppResult, mw::auth::AuthUser};

#[derive(Debug, Serialize)]
pub struct MobileCompatRemoteMachineListResponse {
    pub machines: [(); 0],
    pub next_cursor: Option<String>,
}

/// GET /api/v1/remote-machines
///
/// Compatibility stub for released mobile apps; ignores `limit`/`cursor` and
/// returns an empty page.
pub async fn list_mobile_compat(
    auth: AuthUser,
) -> AppResult<Json<MobileCompatRemoteMachineListResponse>> {
    super::login_client_context::require_first_party_human(&auth)?;
    Ok(Json(MobileCompatRemoteMachineListResponse {
        machines: [],
        next_cursor: None,
    }))
}

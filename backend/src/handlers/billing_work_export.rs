use super::*;
use crate::services::billing::work_export::{self, WorkItem};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportQuery {
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    after_id: Option<String>,
    after_source: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct WorkPage {
    rows: Vec<WorkItem>,
    has_more: bool,
}

#[utoipa::path(get, path="/api/v1/billing/work-export", tag="Billing",
    params(("from"=DateTime<Utc>,Query),("to"=DateTime<Utc>,Query),("after_id"=Option<String>,Query),("after_source"=Option<String>,Query)),
    responses((status=200,body=WorkPage)),security(("bearer_auth"=[])))]
pub async fn export(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ExportQuery>,
) -> AppResult<Json<WorkPage>> {
    crate::mw::auth::require_first_party_human(&auth)?;
    if query.to <= query.from || query.to - query.from > Duration::days(7) {
        return Err(AppError::ValidationError(
            "Choose a positive export window of at most seven days".into(),
        ));
    }
    let after = match (query.after_source.as_deref(), query.after_id.as_deref()) {
        (None, None) => None,
        (Some(source @ ("chat" | "schedule")), Some(id)) if !id.is_empty() && id.len() <= 256 => {
            Some((source, id))
        }
        _ => return Err(AppError::ValidationError("Invalid export cursor".into())),
    };
    let mut rows = work_export::page(
        &state.db,
        &auth.user_id.to_string(),
        query.from,
        query.to,
        after,
    )
    .await?;
    let has_more = rows.len() > work_export::PAGE_SIZE;
    rows.truncate(work_export::PAGE_SIZE);
    Ok(Json(WorkPage { rows, has_more }))
}

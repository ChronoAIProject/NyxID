//! A link proposes connections. The app defaults and the person's choices
//! determine the grant. Slugs never reach the grant writer.
use super::*;
use std::collections::BTreeMap;

const PURPOSE: &str = "app-consent-page-v3";
const LIMIT: usize = 40;

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum Prepared {
    Review(Review),
    Unchanged { unchanged: bool },
}

pub(crate) async fn prepare(
    state: &AppState,
    browser: Browser,
    client: &str,
    names: &[String],
) -> AppResult<Prepared> {
    if names.len() > LIMIT
        || names.iter().any(|s| {
            s.is_empty()
                || s.len() > 128
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
    {
        return Err(AppError::ValidationError("Select up to 40 services".into()));
    }
    let ids = match cma::resolve_connections(&state.db, &browser.user.to_string(), names).await? {
        cma::Connections::Ready(ids) => Some(ids),
        cma::Connections::Unavailable(_) => None,
    };
    // Check the browser and registration even when resolution failed.
    let mut selection = read_selection(
        state,
        browser,
        client,
        ids.as_deref().unwrap_or_default(),
        true,
    )
    .await?;
    if ids.is_none() {
        let cma::Connections::Ready(ids) = cma::retry_for_review(state, browser, names).await?
        else {
            return Err(unavailable());
        };
        selection = read_selection(state, browser, client, &ids, true).await?;
    }
    if selection.replaces_all && selection.services.is_empty() {
        return Ok(Prepared::Unchanged { unchanged: true });
    }
    sign(state, browser, PURPOSE, selection).map(Prepared::Review)
}

pub(crate) const UNAVAILABLE: &str = "This link names a service that is not available to you.";

pub(crate) fn unavailable() -> AppError {
    AppError::Conflict(UNAVAILABLE.into())
}

/// Recompute names, ownership and defaults from the selected connections
/// in the same snapshot as membership, scope, client and grant checks.
pub(super) async fn describe(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    defaults: Option<&[String]>,
    displays: &BTreeMap<String, service_display::ServiceDisplay>,
    services: &mut [Service],
) -> AppResult<()> {
    let catalogs: Vec<_> = displays
        .values()
        .filter_map(|s| s.catalog_service_id.as_deref())
        .collect();
    let orgs: Vec<_> = displays
        .values()
        .map(|s| s.owner_id.as_str())
        .filter(|id| *id != owner)
        .collect();
    let mut catalog_defaults = BTreeMap::new();
    if let Some(defaults) = defaults
        && !catalogs.is_empty()
    {
        let mut filter = retired_service_service::exclusion_filter();
        filter.extend(doc! {"_id":{"$in":catalogs},"is_active":true});
        let mut cursor = db
            .collection::<Document>(downstream_service::COLLECTION_NAME)
            .find(filter)
            .projection(doc! {"slug":1})
            .session(&mut *tx)
            .await?;
        while let Some(row) = cursor.next(&mut *tx).await.transpose()? {
            let slug = row.get_str("slug").map_err(|_| unavailable())?;
            catalog_defaults.insert(
                row.get_str("_id").map_err(|_| unavailable())?.to_owned(),
                defaults.iter().any(|d| d == slug),
            );
        }
    }
    let mut labels = BTreeMap::new();
    if !orgs.is_empty() {
        let mut cursor = db
            .collection::<Document>(user::COLLECTION_NAME)
            .find(doc! {"_id":{"$in":orgs},"user_type":"org","is_active":true})
            .projection(doc! {"display_name":1,"slug":1})
            .session(&mut *tx)
            .await?;
        while let Some(row) = cursor.next(&mut *tx).await.transpose()? {
            let name = row
                .get_str("display_name")
                .or_else(|_| row.get_str("slug"))
                .map_err(|_| unavailable())?;
            labels.insert(
                row.get_str("_id").map_err(|_| unavailable())?.to_owned(),
                name.to_owned(),
            );
        }
    }
    for service in services {
        let row = displays.get(&service.id).ok_or_else(unavailable)?;
        service.preselected = Some(match (defaults, &row.catalog_service_id) {
            (None, _) => true,
            (Some(_), Some(id)) => *catalog_defaults.get(id).ok_or_else(unavailable)?,
            (Some(_), None) => false,
        });
        if row.owner_id != owner {
            service.org_name = Some(labels.get(&row.owner_id).ok_or_else(unavailable)?.clone());
        }
    }
    Ok(())
}

pub(super) fn selected(services: &[Service], choices: &[String]) -> AppResult<Vec<String>> {
    if services.len() > LIMIT
        || choices.len() > LIMIT
        || choices
            .iter()
            .any(|id| !services.iter().any(|s| s.id == *id))
    {
        return Err(grant_changed());
    }
    Ok(services
        .iter()
        .filter(|s| choices.contains(&s.id))
        .map(|s| s.id.clone())
        .collect())
}

pub(crate) async fn allow(
    state: &AppState,
    browser: Browser,
    review: &str,
    choices: Vec<String>,
    actor: &AuditActor,
) -> AppResult<after_press::Press> {
    let mut approval = verify(state, browser, PURPOSE, review)?;
    approval.page_choices = Some(choices);
    let db = &state.db;
    transaction_service::run_db_only(db, &(&approval, db, actor), |tx, &(approval, db, actor)| {
        Box::pin(approval.commit(db, tx, actor))
    })
    .await?;
    Ok(approval.after_press())
}

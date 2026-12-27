//! Owner-visible grant descriptions. These rows never enter RequestAccess.
use super::{AssistantAgent, RequestAccess, UserService, owner_grant, server_service};
use crate::{
    errors::{AppError, AppResult},
    services::{assistant_connection_service, org_service, user_service_service},
};
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{Document, doc},
};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum UnavailableReason {
    OrganizationConnection,
    Disabled,
    NodeRouted,
    NotHttp,
    IdentityForwarding,
    InternalCatalog,
    InactiveCatalog,
}

impl UnavailableReason {
    fn refusal(self) -> AppError {
        // Only the reason leaves the owner's projection. Never interpolate account data.
        macro_rules! message {
            ($why:literal) => {
                concat!(
                    "The agent's owner hasn't shared this connection with recipients. ",
                    $why,
                    " No other account was used."
                )
            };
        }
        AppError::ServiceSelectionInvalid {
            reason: "not_shared_with_you",
            message: match self {
                Self::OrganizationConnection => {
                    message!("Shared agents can't use organization connections.")
                }
                Self::Disabled => message!("The connection is disabled."),
                Self::NodeRouted => {
                    message!("Shared agents can't use connections routed through a node.")
                }
                Self::NotHttp => message!("Shared agents require an HTTP connection."),
                Self::IdentityForwarding => {
                    message!("The connection forwards the owner's identity.")
                }
                Self::InternalCatalog => message!("The service is for internal use only."),
                Self::InactiveCatalog => message!("The service is unavailable in the catalog."),
            },
        }
    }
}

#[derive(Serialize)]
pub(crate) struct Grant {
    id: String,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<UnavailableReason>,
}

fn classify(
    agent: &AssistantAgent,
    service: &UserService,
    catalogs: &HashMap<String, Document>,
) -> Option<UnavailableReason> {
    use UnavailableReason::*;
    if service.user_id != agent.user_id {
        return Some(OrganizationConnection);
    }
    if !service.is_active {
        return Some(Disabled);
    }
    if !server_service(service) {
        return Some(if service.node_id.is_some() {
            NodeRouted
        } else if service.service_type != "http" {
            NotHttp
        } else {
            IdentityForwarding
        });
    }
    let catalog = service.catalog_service_id.as_ref()?;
    match catalogs.get(catalog) {
        Some(row) if row.get_str("service_category") == Ok("internal") => Some(InternalCatalog),
        Some(row) if row.get_bool("is_active") == Ok(true) => None,
        _ => Some(InactiveCatalog),
    }
}

async fn visible_grants(db: &Database, agent: &AssistantAgent) -> AppResult<Vec<UserService>> {
    let owner = &agent.user_id;
    let mut ids = agent.grants.service_ids.clone();
    if !agent.grants.platform_service_ids.is_empty() {
        let platform = db
            .collection::<Document>("user_services")
            .distinct(
                "_id",
                doc! {
                    "user_id":owner, "credential_binding":"platform",
                    "catalog_service_id":{"$in":&agent.grants.platform_service_ids}
                },
            )
            .await?;
        ids.extend(
            platform
                .iter()
                .filter_map(|id| id.as_str().map(str::to_owned)),
        );
    }
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut memberships = org_service::list_memberships_for_member(db, owner, false).await?;
    if !memberships.is_empty() {
        let orgs: Vec<_> = memberships.iter().map(|m| &m.org_user_id).collect();
        let active = db
            .collection::<Document>("users")
            .distinct(
                "_id",
                doc! {"_id":{"$in":orgs},"user_type":"org","is_active":true},
            )
            .await?;
        memberships.retain(|m| active.iter().any(|id| id.as_str() == Some(&m.org_user_id)));
    }
    let visible = user_service_service::list_user_services_with_sources_selected(
        db,
        owner,
        false,
        true,
        &memberships,
        Some(&ids),
    )
    .await?;
    let mut rows: Vec<_> = visible
        .into_iter()
        .map(|item| item.service)
        .filter(|row| {
            row.deleted_at.is_none()
                && (owner_grant(agent, row).is_some()
                    || (row.user_id != *owner && agent.grants.service_ids.contains(&row.id)))
        })
        .collect();
    assistant_connection_service::retain_existing_connections(db, &mut rows).await?;
    Ok(rows)
}

async fn classified_grants(db: &Database, agent: &AssistantAgent) -> AppResult<Vec<Grant>> {
    let services = visible_grants(db, agent).await?;
    let catalog_ids: Vec<_> = services
        .iter()
        .filter_map(|s| s.catalog_service_id.as_ref())
        .collect();
    let catalogs: HashMap<_, _> = db
        .collection::<Document>("downstream_services")
        .find(doc! {"_id":{"$in":catalog_ids}})
        .projection(doc! {"is_active":1, "service_category":1})
        .await?
        .try_collect::<Vec<_>>()
        .await?
        .into_iter()
        .filter_map(|row| Some((row.get_str("_id").ok()?.to_owned(), row)))
        .collect();
    Ok(services
        .into_iter()
        .map(|service| {
            let reason = classify(agent, &service, &catalogs);
            // Editable rows use the existing policy key, which may be a platform catalog ID.
            let id = if reason.is_none() {
                owner_grant(agent, &service)
                    .unwrap_or(&service.id)
                    .to_owned()
            } else {
                service.id
            };
            Grant {
                id,
                name: service.slug,
                reason,
            }
        })
        .collect())
}

pub(crate) async fn dialog_grants(
    db: &Database,
    agent: &AssistantAgent,
) -> AppResult<(Vec<Grant>, Vec<Grant>)> {
    let (mut services, mut unavailable): (Vec<_>, Vec<_>) = classified_grants(db, agent)
        .await?
        .into_iter()
        .partition(|row| row.reason.is_none());
    services.sort_by(|a, b| a.id.cmp(&b.id));
    services.dedup_by(|a, b| a.id == b.id);
    unavailable.sort_by(|a, b| a.id.cmp(&b.id));
    Ok((services, unavailable))
}

impl RequestAccess {
    pub(crate) async fn selection_refusal(
        &self,
        db: &Database,
        reference: &str,
    ) -> AppResult<Option<AppError>> {
        let grants = classified_grants(db, self.agent()).await?;
        let row = grants.iter().find(|row| row.id == reference).or_else(|| {
            let mut matching = grants.iter().filter(|row| row.name == reference);
            let first = matching.next()?;
            matching.next().is_none().then_some(first)
        });
        Ok(row
            .and_then(|row| row.reason)
            .map(UnavailableReason::refusal))
    }
}

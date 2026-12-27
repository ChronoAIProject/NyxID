//! Resolve platform services for NyxAgent, Direct Chat and channel gateways.
//! Personal service connections must never override the admin catalog entry.

use crate::errors::{AppError, AppResult};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
};
use mongodb::bson::doc;

/// Resolve an active admin-managed service by its platform catalog slug.
///
/// Deliberately reads `downstream_services` (the admin catalog) directly:
/// this is the "admin service" path, and it must resolve identically for
/// every caller. See the module invariants.
pub async fn resolve_admin_service_by_slug(
    db: &mongodb::Database,
    slug: &str,
) -> AppResult<DownstreamService> {
    let service = db
        .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .find_one(doc! { "slug": slug, "is_active": true })
        .await?
        // Absent/inactive is a platform provisioning fault, not a caller
        // error: `Internal` keeps the detail server-side.
        .ok_or_else(|| {
            AppError::Internal(format!(
                "assistant: no active downstream service with slug '{slug}'"
            ))
        })?;

    // Guard the provisioning contract: a service that demands a per-user
    // credential cannot back a platform surface, and misconfiguring it that
    // way would degrade into per-user connections without any visible error.
    if service.requires_user_credential {
        return Err(AppError::Internal(format!(
            "assistant: service '{slug}' requires a user credential and cannot back the platform assistant surface"
        )));
    }

    Ok(service)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn admin_service_by_slug_rejects_inactive_and_user_credential_rows() {
        let Some(db) =
            crate::test_utils::connect_test_database("assistant_admin_service_guard").await
        else {
            eprintln!("skipping assistant service guard test: no local MongoDB available");
            return;
        };
        let collection = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);

        let mut inactive = crate::models::downstream_service::test_helpers::dummy_service();
        inactive.id = uuid::Uuid::new_v4().to_string();
        inactive.slug = "inactive-assistant".to_string();
        inactive.is_active = false;
        collection.insert_one(&inactive).await.unwrap();
        assert!(matches!(
            resolve_admin_service_by_slug(&db, &inactive.slug).await,
            Err(AppError::Internal(_))
        ));

        let mut user_credential = crate::models::downstream_service::test_helpers::dummy_service();
        user_credential.id = uuid::Uuid::new_v4().to_string();
        user_credential.slug = "credentialed-assistant".to_string();
        user_credential.requires_user_credential = true;
        collection.insert_one(&user_credential).await.unwrap();
        assert!(matches!(
            resolve_admin_service_by_slug(&db, &user_credential.slug).await,
            Err(AppError::Internal(_))
        ));

        let mut active = crate::models::downstream_service::test_helpers::dummy_service();
        active.id = uuid::Uuid::new_v4().to_string();
        active.slug = "active-assistant".to_string();
        collection.insert_one(&active).await.unwrap();
        assert_eq!(
            resolve_admin_service_by_slug(&db, &active.slug)
                .await
                .unwrap()
                .id,
            active.id
        );
    }
}

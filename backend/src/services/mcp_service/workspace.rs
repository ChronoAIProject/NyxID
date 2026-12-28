//! Read-only availability checks for workspace setup. Use the same owner,
//! provider, route and catalog snapshots as the grant resolver.
use super::*;
use crate::{
    models::{provider_config::ProviderConfig, service_provider_requirement, user_provider_token},
    services::{
        assistant_connection_service, platform_key_service as platform, unified_key_service,
    },
};
use mongodb::{
    Database,
    bson::{self, Document},
};

/// Legacy catalog calls use delegated credentials. A required provider is
/// checked by owner and provider ID, never by a similar slug or another
/// connection's API key. Match provider_token_for_dispatch without refreshing,
/// touching last_used_at, or loading any token bytes.
async fn connected_providers(
    db: &Database,
    owner: &str,
    providers: &HashMap<String, ProviderConfig>,
    requirements: &[service_provider_requirement::ServiceProviderRequirement],
) -> AppResult<HashSet<String>> {
    let ids: HashSet<_> = requirements
        .iter()
        .filter(|r| r.required)
        .filter_map(|r| providers.get(&r.provider_config_id))
        .filter(|p| p.is_active && p.apex_profile.is_none())
        .map(|p| p.id.as_str())
        .collect();
    if ids.is_empty() {
        return Ok(HashSet::new());
    }
    let now = bson::DateTime::now();
    let live = doc! {"status":"active", "$or":[{"expires_at":null},{"expires_at":{"$gt":now}}]};
    // Legacy records use arrays. Current writers store BSON binary.
    let empty = bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: vec![],
    };
    let material = doc! {"$type":["binData","array"], "$nin":[empty,[]]};
    let mut rows = db
        .collection::<Document>(user_provider_token::COLLECTION_NAME)
        .find(
            doc! {"user_id":owner,"provider_config_id":{"$in":ids.into_iter().collect::<Vec<_>>()},
            "$or":[
                {"$and":[live, {"$or":[
                    {"token_type":"api_key","api_key_encrypted":material.clone()},
                    {"token_type":"oauth2","access_token_encrypted":material.clone()}
                ]}]},
                {"token_type":"oauth2","refresh_token_encrypted":material,"$or":[
                    {"status":"expired"},
                    {"status":"active","expires_at":{"$lte":now}}
                ]}
            ]},
        )
        .projection(doc! {"_id":0,"provider_config_id":1,
        "gateway":{"$and":[{"$eq":["$status","active"]},{"$gt":["$gateway_url",""]}]}})
        .await?;
    let mut connected = HashSet::new();
    while let Some(row) = rows.try_next().await? {
        if let Ok(id) = row.get_str("provider_config_id")
            && providers.get(id).is_some_and(|p| {
                !p.requires_gateway_url || matches!(row.get_bool("gateway"), Ok(true))
            })
        {
            connected.insert(id.to_owned());
        }
    }
    Ok(connected)
}

pub(super) async fn connected(
    db: &Database,
    owner: &str,
    grants: &platform::OwnerGrants,
    providers: &HashMap<String, ProviderConfig>,
    routes: &HashSet<&str>,
    catalog: &mut Vec<(&DownstreamService, bool)>,
    connections: &mut CallableUserServices,
) -> AppResult<()> {
    use crate::models::user_service::AUTO_PROVISION_SOURCE;
    connections
        .selected
        .retain(|r| grants.active_owner_ids().contains(&r.effective_owner_id));
    let ids: Vec<_> = catalog
        .iter()
        .map(|(s, _)| s.id.as_str())
        .chain(
            connections
                .selected
                .iter()
                .filter(|r| r.service.source.as_deref() == Some(AUTO_PROVISION_SOURCE))
                .filter_map(|r| r.service.catalog_service_id.as_deref()),
        )
        .collect();
    if ids.is_empty() {
        return Ok(());
    }

    // A disabled instance does not enter the active grant catalog, so the
    // ordinary slug deduplication alone would offer its platform copy.
    let disabled_filter = doc! {
        "user_id":owner, "catalog_service_id":{"$in":&ids}, "is_active":false, "deleted_at":null,
    };
    let mut disabled: Vec<_> =
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .find(disabled_filter)
            .await?
            .try_collect()
            .await?;
    assistant_connection_service::retain_existing_connections(db, &mut disabled).await?;
    let disabled: HashSet<_> = disabled
        .iter()
        .filter_map(|s| s.catalog_service_id.as_deref())
        .collect();

    let requirements: Vec<_> = db
        .collection::<service_provider_requirement::ServiceProviderRequirement>(
            service_provider_requirement::COLLECTION_NAME,
        )
        .find(doc! {"service_id":{"$in":ids}})
        .await?
        .try_collect()
        .await?;
    let connected = connected_providers(db, owner, providers, &requirements).await?;
    let mut by_service = HashMap::<_, Vec<_>>::new();
    for r in &requirements {
        by_service.entry(r.service_id.as_str()).or_default().push(r);
    }
    let requirements_for = |id: &str| by_service.get(id).into_iter().flatten().copied();

    // Explicit connections supply their own credentials. Only automatic rows
    // inherit provisioning conditions. Keep unavailable rows in the slug
    // competition so a catalog copy cannot take over their identity.
    for row in &mut connections.selected {
        let s = &row.service;
        if s.source.as_deref() != Some(AUTO_PROVISION_SOURCE) {
            continue;
        }
        row.executable &= s
            .catalog_service_id
            .as_ref()
            .and_then(|id| connections.catalogs.get(id))
            .is_some_and(|c| {
                if c.platform_key.is_some() {
                    return platform::auto_provisionable_with_grants(
                        c,
                        c.provider_config_id
                            .as_ref()
                            .and_then(|id| providers.get(id)),
                        &s.user_id,
                        grants,
                    );
                }
                let id = c.id.as_str();
                unified_key_service::is_legacy_auto_provisionable(
                    c,
                    by_service.contains_key(id),
                    requirements_for(id).any(|r| r.required),
                ) && unified_key_service::auto_provision_auth_snapshot(c)
                    == (s.auth_method.as_str(), s.auth_key_name.as_str())
                    && (c.visibility != "private"
                        || catalog.iter().any(|(authorized, _)| authorized.id == c.id))
            });
    }

    catalog.retain(|(s, executable)| {
        let id = s.id.as_str();
        if !executable || disabled.contains(id) {
            return false;
        }
        // A dispatchable node may inject the delegated credential locally.
        if !routes.contains(id)
            && requirements_for(id)
                .any(|r| r.required && !connected.contains(&r.provider_config_id))
        {
            return false;
        }
        // The grant loader has already checked explicit platform ACLs and
        // personal legacy credentials. A bare template proves neither.
        s.platform_key.is_some()
            || s.requires_user_credential
            || platform::legacy_master_credential(s)
            || (s.auth_method == "none"
                && (s.provider_config_id.is_none() || by_service.contains_key(id)))
    });
    Ok(())
}

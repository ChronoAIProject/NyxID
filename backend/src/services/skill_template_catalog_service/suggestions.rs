use super::{
    projection,
    reader::{self, PublicCatalogOrnnReader},
};
use crate::{
    models::skill_template_catalog::{CatalogPublisher, ReaderLane, SourceBinding},
    services::agent_skill_service::{self as skills, Preview},
};
use mongodb::Database;
use std::collections::HashSet;

#[derive(Clone)]
pub(crate) struct Suggestion {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub publisher: CatalogPublisher,
}

pub(crate) async fn preview_publisher(
    db: &Database,
    preview: &Preview,
) -> Option<CatalogPublisher> {
    let author = preview.author.as_ref()?;
    reader::publisher(
        db,
        reader::PublisherInput {
            created_by: author.id.clone(),
            created_by_display_name: Some(author.name.clone()),
            is_system_skill: author.system_skill,
        },
    )
    .await
    .ok()
}

async fn suggestion(
    db: &Database,
    catalog: &PublicCatalogOrnnReader,
    id: String,
    name: &str,
) -> Option<Suggestion> {
    let versions: reader::Versions =
        reader::data(catalog, &format!("/api/v1/skills/{id}/versions"))
            .await
            .ok()?;
    let version = versions
        .items
        .into_iter()
        .map(|v| v.version)
        .filter(|v| skills::literal(&id, v).is_ok())
        .max_by_key(|v| {
            let (major, minor) = v.split_once('.')?;
            Some((major.parse::<u128>().ok()?, minor.parse::<u128>().ok()?))
        })?;
    let (source, view) = projection::inspect(
        db,
        catalog,
        catalog.origin(),
        "skill",
        &id,
        &version,
        None,
        ReaderLane::Write,
    )
    .await
    .ok()?;
    let SourceBinding::Skill { sha256, .. } = source else {
        return None;
    };
    (view.name == name).then_some(Suggestion {
        sha256,
        id,
        version,
        publisher: view.publisher,
    })
}

pub(crate) async fn suggestions(
    db: &Database,
    catalog: &PublicCatalogOrnnReader,
    name: &str,
) -> Vec<Suggestion> {
    let mut seen = HashSet::new();
    let mut found = Vec::new();
    let query = name.replace(' ', "+");
    for page in 1..=1000 {
        let path = format!("/api/v1/skill-search?q={query}&scope=public&page={page}");
        let Ok(result) = reader::data::<reader::Search>(catalog, &path).await else {
            break;
        };
        let count = result.items.len();
        for item in result.items {
            if item.name == name
                && uuid::Uuid::parse_str(&item.guid).is_ok()
                && seen.insert(item.guid.clone())
                && let Some(hit) = suggestion(db, catalog, item.guid, name).await
            {
                found.push(hit);
                if found.len() == 5 {
                    return found;
                }
            }
        }
        if count < 20 {
            break;
        }
    }
    found
}

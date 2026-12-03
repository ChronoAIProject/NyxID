//! DB-backed Learn catalog. A projection is display data, never execution authority.
use crate::models::skill_template_catalog::{COLLECTION_NAME, SkillTemplateEntry};
use mongodb::{Database, IndexModel, bson::doc, options::IndexOptions};

mod seed;
pub use seed::seed_if_needed;

pub const READINESS: &str = "assistant:skill-template-catalog-v1";
pub const MAX_ENTRIES: usize = 64;
pub const PROJECTION_SCHEMA_VERSION: u32 = 1;

pub async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    let collection = db.collection::<SkillTemplateEntry>(COLLECTION_NAME);
    for (name, keys, unique) in [
        ("skill_template_catalog_slug", doc! {"slug":1}, true),
        (
            "skill_template_catalog_listing",
            doc! {"status":1,"reconcile.mechanical.state":1,"reconcile.editorial.state":1,"curated.featured":1,"curated.category":1,"curated.rank":1},
            false,
        ),
        (
            "skill_template_catalog_due",
            doc! {"reconcile.reconcile_due_at":1},
            false,
        ),
    ] {
        collection
            .create_index(
                IndexModel::builder()
                    .keys(keys)
                    .options(
                        IndexOptions::builder()
                            .name(name.to_owned())
                            .unique(unique)
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    Ok(())
}

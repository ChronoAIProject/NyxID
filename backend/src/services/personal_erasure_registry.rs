//! Ownership registry for erasure bookkeeping. Provider receipts survive the
//! local inventory phase and are deleted only after every obligation settles.
use bson::{Document, doc};

pub(crate) const REVOCATION_RECEIPTS: &str = "personal_erasure_revocation_receipts";

pub(crate) async fn ensure_indexes(db: &mongodb::Database) -> crate::errors::AppResult<()> {
    db.collection::<Document>(REVOCATION_RECEIPTS)
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"user_id":1,"_id":1})
                .build(),
        )
        .await?;
    Ok(())
}

/// Delete: personal owner is the exact user_id. Final-source cleanup is the
/// only phase allowed to remove dedup receipts; source absence is not evidence.
pub(crate) fn final_metadata(owner: &str) -> [(&'static str, Document); 2] {
    [
        (REVOCATION_RECEIPTS, doc! {"user_id":owner}),
        (
            crate::models::node_credential_desired::COLLECTION_NAME,
            doc! {"owner_id":owner},
        ),
    ]
}

/// Skill cards and runs (#2331) are conversation-scoped records of the
/// person: local inventory deletes them with the rest of their assistant data.
pub(crate) fn assistant_skill_records(owner: &str) -> [(&'static str, Document); 2] {
    [
        (
            crate::models::assistant_skill_card::COLLECTION_NAME,
            doc! {"user_id":owner},
        ),
        (
            crate::models::assistant_skill_run::COLLECTION_NAME,
            doc! {"user_id":owner},
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_records_are_exact_owner_local_inventory() {
        assert_eq!(
            assistant_skill_records("person"),
            [
                ("assistant_skill_cards", doc! {"user_id":"person"}),
                ("assistant_skill_runs", doc! {"user_id":"person"}),
            ]
        );
    }

    #[test]
    fn revocation_receipts_have_an_exact_owner_and_final_cleanup_phase() {
        assert_eq!(
            final_metadata("person"),
            [
                (REVOCATION_RECEIPTS, doc! {"user_id":"person"}),
                (
                    crate::models::node_credential_desired::COLLECTION_NAME,
                    doc! {"owner_id":"person"}
                )
            ]
        );
    }
}

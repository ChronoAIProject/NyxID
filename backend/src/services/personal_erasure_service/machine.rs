//! Read-only personal-erasure check for retained `managed_machines` rows.
//!
//! Hosted Remote Machines are retired: no background lifecycle controller runs
//! to delete volumes or transition `managed_machines`. Accounts with no rows
//! (or only rows already marked `deleted` + `complete` with cleanup evidence)
//! pass cleanly. Any remaining non-deleted row stops owner-initiated deletion
//! in `operator_action` (`machine_lifecycle_reconciliation_required`) until an
//! operator removes the machine's storage volume and updates the record;
//! admin-initiated deletion completes with the retained-workspace exception.
use super::*;

pub(super) enum Pass {
    Complete,
    Retained,
    Progress(String),
    Action,
}

const MANAGED_MACHINES: &str = "managed_machines";

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Progress {
    after: String,
    retained: bool,
}

fn is_deleted_complete(machine: &Document) -> bool {
    machine.get_str("resource_state").ok() == Some("deleted")
        && machine.get_str("cleanup_state").ok() == Some("complete")
        && machine
            .get_str("cleanup_evidence_digest")
            .ok()
            .is_some_and(|digest| !digest.is_empty())
        && machine.get_str("authorization_state").ok() == Some("revoked")
        && machine.get_bool("writer_admitted").ok() == Some(false)
}

pub(super) async fn pass(state: &crate::AppState, job: &PersonalErasureJob) -> AppResult<Pass> {
    let db = super::super::transaction_service::durable_database(&state.db);
    let cursor = job
        .domains
        .iter()
        .find(|d| d.domain == "machine")
        .and_then(|d| d.cursor.as_deref());
    inspect_page(
        &db,
        &job.user_id,
        job.owner_deletion_policy.is_some(),
        cursor,
    )
    .await
}

async fn inspect_page(
    db: &Database,
    owner: &str,
    destroy: bool,
    cursor: Option<&str>,
) -> AppResult<Pass> {
    use futures::TryStreamExt;
    let mut progress: Progress = cursor
        .map(serde_json::from_str)
        .transpose()
        .map_err(|_| AppError::Internal("Invalid Machine erasure cursor".into()))?
        .unwrap_or_default();
    let machines: Vec<Document> = db
        .collection::<Document>(MANAGED_MACHINES)
        .find(doc! {"owner_id": owner, "_id": {"$gt": &progress.after}})
        .sort(doc! {"_id": 1})
        .limit(32)
        .await?
        .try_collect()
        .await?;
    let count = machines.len();
    for machine in machines {
        progress.after = machine
            .get_str("_id")
            .map_err(|_| AppError::Internal("Invalid Machine erasure row identity".into()))?
            .to_owned();
        if is_deleted_complete(&machine) {
            continue;
        }
        if destroy {
            return Ok(Pass::Action);
        }
        progress.retained = true;
    }
    if count == 32 {
        return Ok(Pass::Progress(serde_json::to_string(&progress).map_err(
            |_| AppError::Internal("Machine erasure cursor encoding failed".into()),
        )?));
    }
    Ok(if progress.retained {
        Pass::Retained
    } else {
        Pass::Complete
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn deleted_row(id: &str, owner: &str) -> Document {
        doc! {
            "_id": id,
            "owner_id": owner,
            "resource_state": "deleted",
            "cleanup_state": "complete",
            "cleanup_evidence_digest": "verified-cleanup",
            "authorization_state": "revoked",
            "writer_admitted": false,
        }
    }

    #[tokio::test]
    async fn absent_or_deleted_rows_complete_and_reconciling_rows_gate_by_policy() {
        let db =
            crate::test_utils::connect_transaction_test_database("machine_erasure_retired").await;
        let owner = uuid::Uuid::new_v4().to_string();
        assert!(matches!(
            inspect_page(&db, &owner, true, None).await.unwrap(),
            Pass::Complete
        ));

        db.collection::<Document>(MANAGED_MACHINES)
            .insert_one(deleted_row("m-01", &owner))
            .await
            .unwrap();
        assert!(matches!(
            inspect_page(&db, &owner, true, None).await.unwrap(),
            Pass::Complete
        ));
        assert!(matches!(
            inspect_page(&db, &owner, false, None).await.unwrap(),
            Pass::Complete
        ));

        db.collection::<Document>(MANAGED_MACHINES)
            .insert_one(doc! {
                "_id": "m-02",
                "owner_id": &owner,
                "resource_state": "deleting",
                "cleanup_state": "pending",
                "authorization_state": "revoked",
                "writer_admitted": false,
            })
            .await
            .unwrap();
        assert!(matches!(
            inspect_page(&db, &owner, true, None).await.unwrap(),
            Pass::Action
        ));
        assert!(matches!(
            inspect_page(&db, &owner, false, None).await.unwrap(),
            Pass::Retained
        ));

        db.collection::<Document>(MANAGED_MACHINES)
            .replace_one(doc! {"_id": "m-02"}, deleted_row("m-02", &owner))
            .await
            .unwrap();
        assert!(matches!(
            inspect_page(&db, &owner, true, None).await.unwrap(),
            Pass::Complete
        ));
        db.drop().await.unwrap();
    }
}

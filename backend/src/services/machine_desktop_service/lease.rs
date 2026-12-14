use super::*;
use chrono::DateTime;
use nyxid_machine::desktop::DesktopControlWait;

const LEASE: Duration = Duration::seconds(40);
const PROTECTED: [&str; 3] = ["owner", "taking", "returning"];

pub(crate) fn control_wait(
    row: &MachineDesktop,
    viewer: &str,
    now: DateTime<Utc>,
) -> DesktopControlWait {
    if !PROTECTED.contains(&row.status.as_str())
        || (row.status == "owner" && row.controller.as_deref() == Some(viewer))
    {
        return DesktopControlWait::None;
    }
    let Some(expires) = row.controller_expires_at else {
        return DesktopControlWait::Unavailable;
    };
    if expires <= now {
        return DesktopControlWait::None;
    }
    let remaining = (expires - now).min(LEASE).to_std().expect("positive lease");
    DesktopControlWait::LeaseActive {
        retry_after_ms: remaining.as_nanos().div_ceil(1_000_000) as u64,
    }
}

pub(crate) async fn take(
    db: &Database,
    row: &MachineDesktop,
    viewer: &str,
) -> AppResult<MachineDesktop> {
    let now = Utc::now();
    let result = transition(
        db,
        row,
        doc! {
            "$or":[
                {"status":{"$in":["agent","requested"]}},
                {"status":{"$in":PROTECTED.to_vec()},
                 "controller_expires_at":{"$not":{"$type":"array"}},
                 "$or":[
                     {"controller_expires_at":{"$lte":bson::DateTime::from_chrono(now)}},
                     {"controller_expires_at":{"$gt":bson::DateTime::from_chrono(DateTime::<Utc>::MAX_UTC)}}
                 ]},
                {"status":"owner","controller":viewer}
            ]
        },
        doc! {
            "status":"taking",
            "reason":bson::Bson::Null,
            "controller":viewer,
            "controller_expires_at":bson::DateTime::from_chrono(now + LEASE)
        },
    )
    .await;
    if matches!(result, Err(AppError::Conflict(_)))
        && let Some(current) = current_row(db, row).await?
        && let DesktopControlWait::LeaseActive { retry_after_ms } =
            control_wait(&current, viewer, Utc::now())
    {
        return Err(AppError::MachineDesktopLeaseActive { retry_after_ms });
    }
    result
}

pub(crate) async fn refresh(
    db: &Database,
    row: &MachineDesktop,
    viewer: &str,
) -> AppResult<Option<DateTime<Utc>>> {
    let now = Utc::now();
    Ok(db
        .collection::<MachineDesktop>(COLLECTION_NAME)
        .find_one_and_update(
            doc! {
                "_id": &row.id,
                "session_id": &row.session_id,
                "controller": viewer,
                "status": "owner"
            },
            doc! {
                "$set": {
                    "updated_at": bson::DateTime::from_chrono(now),
                    "controller_expires_at": bson::DateTime::from_chrono(now + LEASE)
                }
            },
        )
        .return_document(ReturnDocument::After)
        .await?
        .and_then(|current| current.controller_expires_at))
}

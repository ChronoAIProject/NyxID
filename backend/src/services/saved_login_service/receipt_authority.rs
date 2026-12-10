use bson::{DateTime, Document, doc};
use futures::TryStreamExt;
use mongodb::{ClientSession, Database};

use crate::{
    errors::{AppError, AppResult},
    models::{org_membership::COLLECTION_NAME as MEMBERSHIPS, user::COLLECTION_NAME as USERS},
    services::{erasure_admission, org_membership_authority},
};

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_CLOCK: std::sync::Arc<std::sync::atomic::AtomicI64>;
}

fn denied() -> AppError {
    AppError::Forbidden(
        "Saved login creation requires an active owner or organization admin".into(),
    )
}

fn person(actor: &str) -> Document {
    doc! {"_id":actor,"user_type":{"$ne":"org"},"is_active":true,"platform_personal_deleting":{"$ne":true}}
}

fn organization(owner: &str) -> Document {
    doc! {"_id":owner,"user_type":"org","is_active":true,"platform_personal_deleting":{"$ne":true}}
}

fn admin(actor: &str, owner: &str) -> Document {
    doc! {"org_user_id":owner,"member_user_id":actor,"role":"admin","revoked_at":null}
}

// A receipt is an operation identity, not a snapshot of the user's authority.
pub(super) async fn authorize(db: &Database, actor: &str, owner: &str) -> AppResult<()> {
    super::authorize(db, actor, owner).await?;
    let users = db.collection::<Document>(USERS);
    if users
        .find_one(person(actor))
        .projection(doc! {"_id":1})
        .await?
        .is_none()
        || erasure_admission::is_erasure_accepted(db, actor).await?
    {
        return Err(denied());
    }
    if actor != owner
        && (users
            .find_one(organization(owner))
            .projection(doc! {"_id":1})
            .await?
            .is_none()
            || erasure_admission::is_erasure_accepted(db, owner).await?)
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) async fn fence(
    db: &Database,
    actor: &str,
    owner: &str,
    tx: &mut ClientSession,
) -> AppResult<()> {
    erasure_admission::fence_in_session(db, actor, tx).await?;
    org_membership_authority::fence_live_member(db, actor, tx).await?;
    if actor == owner {
        return Ok(());
    }
    erasure_admission::fence_in_session(db, owner, tx).await?;
    org_membership_authority::fence_org(db, owner, tx).await?;
    if db
        .collection::<Document>(USERS)
        .find_one(organization(owner))
        .projection(doc! {"_id":1})
        .session(&mut *tx)
        .await?
        .is_none()
        || db
            .collection::<Document>(MEMBERSHIPS)
            .find_one(admin(actor, owner))
            .projection(doc! {"_id":1})
            .session(tx)
            .await?
            .is_none()
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) async fn database_now(
    db: &Database,
    actor: &str,
    tx: Option<&mut ClientSession>,
) -> AppResult<DateTime> {
    let users = db.collection::<Document>(USERS);
    let query = users.aggregate([
        doc! {"$match":person(actor)},
        doc! {"$project":{"_id":0,"now":"$$NOW"}},
    ]);
    let row = if let Some(tx) = tx {
        query.session(&mut *tx).await?.next(tx).await.transpose()?
    } else {
        query.await?.try_next().await?
    };
    let row = row.ok_or_else(denied)?;
    #[cfg(test)]
    if let Ok(now) = TEST_CLOCK.try_with(|clock| clock.load(std::sync::atomic::Ordering::SeqCst)) {
        return Ok(DateTime::from_millis(now));
    }
    row.get_datetime("now")
        .copied()
        .map_err(|_| AppError::SavedLoginCreateRetry)
}

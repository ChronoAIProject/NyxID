use std::time::Duration;

use bson::doc;
use mongodb::{Database, IndexModel, options::IndexOptions};

use crate::models::saved_login_create_receipt::{COLLECTION_NAME, SavedLoginCreateReceipt};

pub(super) const SCOPE_INDEX: &str = "saved_login_create_scope";

pub(crate) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<SavedLoginCreateReceipt>(COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id":1,"actor_user_id":1,"request_id":1})
                .options(
                    IndexOptions::builder()
                        .name(SCOPE_INDEX.to_owned())
                        .unique(true)
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"actor_user_id":1,"_id":1})
                .options(
                    IndexOptions::builder()
                        .name("saved_login_create_actor".to_owned())
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"purge_after":1})
                .options(
                    IndexOptions::builder()
                        .name("saved_login_create_purge".to_owned())
                        .expire_after(Duration::ZERO)
                        .build(),
                )
                .build(),
        ])
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::TryStreamExt;

    #[tokio::test]
    async fn receipt_indexes_cover_scope_actor_and_ttl() {
        let db = crate::test_utils::connect_transaction_test_database("saved_login_indexes").await;
        ensure_indexes(&db).await.unwrap();
        ensure_indexes(&db).await.unwrap();
        let indexes: Vec<IndexModel> = db
            .collection::<SavedLoginCreateReceipt>(COLLECTION_NAME)
            .list_indexes()
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(indexes.len(), 4, "including the MongoDB identity index");
        let index = |name: &str| {
            indexes
                .iter()
                .find(|index| {
                    index
                        .options
                        .as_ref()
                        .and_then(|options| options.name.as_deref())
                        == Some(name)
                })
                .unwrap()
        };
        let scope = index(SCOPE_INDEX);
        assert_eq!(
            scope.keys.keys().map(String::as_str).collect::<Vec<_>>(),
            ["user_id", "actor_user_id", "request_id"]
        );
        assert_eq!(scope.options.as_ref().unwrap().unique, Some(true));
        assert_eq!(
            index("saved_login_create_actor").keys,
            doc! {"actor_user_id":1,"_id":1}
        );
        let ttl = index("saved_login_create_purge");
        assert_eq!(ttl.keys, doc! {"purge_after":1});
        assert_eq!(
            ttl.options.as_ref().unwrap().expire_after,
            Some(Duration::ZERO)
        );
        db.drop().await.unwrap();
    }
}

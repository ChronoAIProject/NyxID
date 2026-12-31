//! A journal crossing is a candidate, never permission to pause or waive.
use super::*;

#[derive(serde::Deserialize, serde::Serialize)]
pub(in crate::services::billing) struct Crossing {
    pub at_ms: i64,
    pub token: String,
    #[serde(default)]
    retry_at_ms: i64,
    #[serde(default)]
    attempts: u32,
}

impl Crossing {
    fn new(at_ms: i64) -> Self {
        Self {
            at_ms,
            token: uuid::Uuid::new_v4().to_string(),
            retry_at_ms: 0,
            attempts: 0,
        }
    }

    async fn save(&self, db: &Database, tx: &mut ClientSession, owner: &str) -> AppResult<()> {
        let value = bson::to_document(self).map_err(|_| unknown())?;
        if db
            .collection::<Document>(WALLETS)
            .update_one(
                doc! {"owner_id":owner},
                doc! {"$set":{"cma_crossing":value}},
            )
            .session(tx)
            .await?
            .matched_count
            != 1
        {
            return Err(unknown());
        }
        Ok(())
    }
}

impl RestrictionHistory {
    pub(in crate::services::billing) async fn remember(
        db: &Database,
        tx: &mut ClientSession,
        owner: &str,
        at_ms: i64,
    ) -> AppResult<()> {
        let history = Self::read(db, Some(&mut *tx), owner).await?;
        if history.crossing.is_none() && !history.periods.last().is_some_and(|p| p.end_ms.is_none())
        {
            Crossing::new(at_ms).save(db, tx, owner).await?;
        }
        Ok(())
    }
}

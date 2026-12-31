use std::collections::BTreeMap;

use mongodb::{
    Collection,
    bson::{DateTime, Document, doc},
};

use super::{Error, EventRecord};

#[derive(Default)]
pub(in crate::services::billing) struct ApplicationPass {
    first_attempts: usize,
    producers: BTreeMap<Option<String>, usize>,
    owners: BTreeMap<Option<String>, usize>,
    first_drained: bool,
    retries_drained: bool,
}

impl ApplicationPass {
    pub(in crate::services::billing) const LIMIT: usize = 32;
    const HALF: usize = Self::LIMIT / 2;

    pub(in crate::services::billing) async fn next(
        &mut self,
        events: &Collection<EventRecord>,
    ) -> Result<Option<EventRecord>, Error> {
        let first = self.first_attempts < Self::HALF;
        for initial in [first, !first] {
            if initial {
                if self.first_drained {
                    continue;
                }
                let mut row = due(events, doc! {"financial_status":"pending"}).await?;
                if row.is_none() {
                    row = due(
                        events,
                        doc! {"financial_status":"held","untried_siblings":true},
                    )
                    .await?;
                }
                if row.is_some() {
                    self.first_attempts += 1;
                    return Ok(row);
                }
                self.first_drained = true;
            } else if !self.retries_drained {
                let mut filter = doc! {"financial_status":"held","untried_siblings":{"$ne":true}};
                for (key, counts) in [
                    ("producer_namespace", &self.producers),
                    ("owner_id", &self.owners),
                ] {
                    let full: Vec<_> = counts
                        .iter()
                        .filter(|(_, n)| **n >= Self::HALF)
                        .map(|(id, _)| id.clone())
                        .collect();
                    if !full.is_empty() {
                        filter.insert(key, doc! {"$nin":full});
                    }
                }
                if let Some(row) = due(events, filter).await? {
                    *self
                        .producers
                        .entry(Some(row.producer_namespace.clone()))
                        .or_default() += 1;
                    *self.owners.entry(row.owner_id.clone()).or_default() += 1;
                    return Ok(Some(row));
                }
                self.retries_drained = true;
            }
        }
        Ok(None)
    }
}

async fn due(
    events: &Collection<EventRecord>,
    mut filter: Document,
) -> Result<Option<EventRecord>, Error> {
    filter
        .extend(doc! {"validation_status":"validated","next_attempt_at":{"$lte":DateTime::now()}});
    Ok(events
        .find_one(filter)
        .sort(doc! {"next_attempt_at":1,"_id":1})
        .await?)
}

use std::collections::BTreeMap;

use mongodb::{
    Collection,
    bson::{self, Bson, DateTime, Document, doc},
};

use super::{Error, EventRecord};

#[derive(Default)]
pub(in crate::services::billing) struct ApplicationPass {
    first_attempts: usize,
    producers: BTreeMap<Option<String>, usize>,
    owners: BTreeMap<Option<String>, usize>,
    failed_ids: Vec<Bson>,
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
                let mut row = self
                    .due(events, doc! {"financial_status":"pending"})
                    .await?;
                if row.is_none() {
                    row = self
                        .due(
                            events,
                            doc! {"financial_status":"held","untried_siblings":true},
                        )
                        .await?;
                }
                if let Some(row) = row {
                    self.first_attempts += 1;
                    return self.decode(row).map(Some);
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
                if let Some(row) = self.due(events, filter).await? {
                    let key = |field| row.get_str(field).ok().map(str::to_owned);
                    *self.producers.entry(key("producer_namespace")).or_default() += 1;
                    *self.owners.entry(key("owner_id")).or_default() += 1;
                    return self.decode(row).map(Some);
                }
                self.retries_drained = true;
            }
        }
        Ok(None)
    }

    async fn due(
        &self,
        events: &Collection<EventRecord>,
        mut filter: Document,
    ) -> Result<Option<Document>, Error> {
        filter.extend(
            doc! {"validation_status":"validated","next_attempt_at":{"$lte":DateTime::now()}},
        );
        if !self.failed_ids.is_empty() {
            filter.insert("_id", doc! {"$nin":&self.failed_ids});
        }
        Ok(events
            .clone_with_type::<Document>()
            .find_one(filter)
            .sort(doc! {"next_attempt_at":1,"_id":1})
            .await?)
    }

    fn decode(&mut self, row: Document) -> Result<EventRecord, Error> {
        let id = row.get("_id").cloned().ok_or(Error::Invalid)?;
        bson::from_document(row).map_err(|error| {
            self.failed_ids.push(id);
            Error::Database(error.into())
        })
    }
}

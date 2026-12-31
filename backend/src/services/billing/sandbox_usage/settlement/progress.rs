use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{DateTime, Document, doc},
    options::Hint,
};

use crate::models::sandbox_usage::{
    application::COLLECTION_NAME as APPLICATIONS, event::EventRecord,
};

use super::super::{Error, contract::ParsedEvent, hold::Retry, sandbox_runtime::METRICS};

#[derive(Clone, Default)]
struct Completion {
    metrics: [bool; METRICS.len()],
    identity: Option<(String, String, bool)>,
    conflict: bool,
}

impl Completion {
    fn observe(&mut self, row: &EventRecord, application: &Document) {
        self.conflict |= self.add(row, application).is_none();
    }

    fn add(&mut self, row: &EventRecord, application: &Document) -> Option<()> {
        let metric = METRICS.iter().position(|metric| {
            application
                .get_str("metric")
                .is_ok_and(|value| value == metric.as_str())
        })?;
        let owner = row.owner_id.as_deref()?;
        let service = application.get_str("service_id").ok()?;
        let epoch = application.get_str("policy_epoch").ok()?;
        let applied = match application.get_str("status").ok()? {
            "applied" => true,
            "shadow" => false,
            _ => return None,
        };
        if self.metrics[metric]
            || application.get_str("event_digest").ok()? != row.payload_digest
            || application.get_str("owner_id").ok()? != owner
            || service.is_empty()
            || epoch.is_empty()
        {
            return None;
        }
        let (saved_service, saved_epoch, saved_applied) = self
            .identity
            .get_or_insert_with(|| (service.to_owned(), epoch.to_owned(), applied));
        if saved_service != service || saved_epoch != epoch || *saved_applied != applied {
            return None;
        }
        self.metrics[metric] = true;
        Some(())
    }

    fn applied(&self) -> Option<bool> {
        if self.conflict || !self.metrics.iter().all(|&seen| seen) {
            return None;
        }
        self.identity.as_ref().map(|(_, _, applied)| *applied)
    }
}

pub(super) struct Progress {
    pub(super) count: u32,
    pub(super) has_applied: bool,
    pub(super) attempt: Option<Attempt>,
}

pub(super) struct Attempt {
    pub(super) retry: Retry,
    pub(super) incomplete_triple: bool,
    pub(super) last: bool,
}

impl Progress {
    pub(super) fn success_update(&self, attempt: Option<&Attempt>, applied: bool) -> Document {
        let has_applied = self.has_applied || applied;
        let mut fields = doc! {
            "has_applied_facts":has_applied,
            "next_attempt_at":DateTime::now(),
        };
        if let Some(attempt) = attempt.filter(|attempt| !attempt.last) {
            fields.insert(
                "next_application_fact",
                i64::from(attempt.retry.next_cursor),
            );
            let mut clear = doc! {"hold_delay_ms":""};
            if !attempt.retry.more_above {
                clear.insert("untried_siblings", "");
            }
            doc! {"$set":fields,"$unset":clear}
        } else {
            fields.insert("next_application_fact", i64::from(self.count));
            fields.insert(
                "financial_status",
                if has_applied { "applied" } else { "shadow" },
            );
            doc! {"$set":fields,"$unset":{"hold_reason":"","hold_delay_ms":"","untried_siblings":""}}
        }
    }

    pub(super) async fn read(
        db: &Database,
        row: &EventRecord,
        parsed: &ParsedEvent,
    ) -> Result<Self, Error> {
        let facts = &parsed.facts;
        let mut completion = vec![Completion::default(); facts.len()];
        let pairs = facts
            .iter()
            .map(|fact| {
                doc! {"fact_id":fact.id(),"evidence_revision":fact.evidence_revision.bson()}
            })
            .collect::<Vec<_>>();
        let mut applications = db.collection::<Document>(APPLICATIONS)
            .find(doc! {"producer_namespace":&parsed.event.producer_namespace,"$or":pairs})
            .hint(Hint::Name("fact_revision_application".into()))
            .projection(doc! {"_id":0,"fact_id":1,"metric":1,"event_digest":1,"owner_id":1,"service_id":1,"policy_epoch":1,"status":1})
            .await?;
        while let Some(application) = applications.try_next().await? {
            let id = application
                .get_str("fact_id")
                .map_err(|_| Error::Unavailable)?;
            let index = facts
                .binary_search_by(|fact| fact.id().cmp(id))
                .map_err(|_| Error::Unavailable)?;
            completion[index].observe(row, &application);
        }

        let unfinished: Vec<_> = completion
            .iter()
            .enumerate()
            .filter_map(|(index, fact)| fact.applied().is_none().then_some(index))
            .collect();
        let count = u32::try_from(facts.len()).map_err(|_| Error::Unavailable)?;
        let hint = row.next_application_fact as usize;
        let start = unfinished.partition_point(|&index| index < hint);
        let attempt = unfinished
            .get(start)
            .or_else(|| unfinished.first())
            .map(|&index| {
                let fact = &completion[index];
                let index = index as u32;
                Attempt {
                    retry: Retry {
                        fact_index: index,
                        next_cursor: (index + 1) % count,
                        more_above: unfinished.last().is_some_and(|&last| last > index as usize),
                    },
                    incomplete_triple: fact.conflict || fact.identity.is_some(),
                    last: unfinished.len() == 1,
                }
            });
        Ok(Self {
            count,
            has_applied: completion.iter().any(|fact| fact.applied() == Some(true)),
            attempt,
        })
    }
}

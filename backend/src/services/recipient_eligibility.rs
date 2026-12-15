//! Exact-subject grant admission observations for operator-enrolled services.
use crate::{
    errors::{AppError, AppResult},
    models::{
        service_account::{COLLECTION_NAME as ACCOUNTS, ServiceAccount, ServiceAccountPurpose},
        user::COLLECTION_NAME as USERS,
    },
};
use chrono::{DateTime, Utc};
use mongodb::{
    Database,
    bson::doc,
    options::{Collation, CollectionOptions, ReadConcern, ReadPreference, SelectionCriteria},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const READ_SCOPE: &str = "identity:recipients:read";
pub const ROUTE: &str = "/identity/recipient-eligibility";

#[derive(Deserialize, utoipa::ToSchema)]
#[schema(as = RecipientEligibilityRequest)]
#[serde(deny_unknown_fields)]
pub struct Query {
    pub version: u32,
    pub issuer: String,
    pub subject: String,
    pub purpose: String,
}
impl Query {
    pub fn validate(&self, issuer: &str) -> AppResult<()> {
        if self.version != 1
            || self.issuer != issuer
            || self.purpose != "grant_recipient"
            || self.subject.is_empty()
            || self.subject.len() > 256
            || self.subject.chars().any(char::is_control)
        {
            return Err(AppError::ValidationError(
                "A supported version, issuer, purpose and exact subject are required".into(),
            ));
        }
        Ok(())
    }
}

pub fn parse_enrollment(raw: &str) -> Result<Vec<String>, &'static str> {
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids = Vec::new();
    for value in raw.split(',').map(str::trim) {
        let id =
            uuid::Uuid::parse_str(value).map_err(|_| "Expected canonical UUID v4 account IDs")?;
        if id.get_version_num() != 4
            || id.get_variant() != uuid::Variant::RFC4122
            || id.to_string() != value
            || ids.iter().any(|v| v == value)
        {
            return Err("Expected distinct canonical UUID v4 account IDs");
        }
        ids.push(value.to_owned());
        if ids.len() > 64 {
            return Err("At most 64 accounts may be enrolled");
        }
    }
    Ok(ids)
}

#[derive(Serialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Eligibility {
    Eligible,
    Ineligible,
}

pub struct Observation {
    pub eligibility: Eligibility,
    pub observed_at: DateTime<Utc>,
    pub valid_until: DateTime<Utc>,
}

#[derive(Deserialize)]
struct Recipient {
    is_active: bool,
    #[serde(default)]
    user_type: crate::models::user::UserType,
    #[serde(default)]
    platform_personal_deleting: bool,
}

fn primary_options() -> CollectionOptions {
    CollectionOptions::builder()
        .read_concern(ReadConcern::linearizable())
        .selection_criteria(SelectionCriteria::ReadPreference(ReadPreference::Primary))
        .build()
}

pub async fn observe(
    db: &Database,
    account_id: &str,
    token_scope: &str,
    query: &Query,
) -> AppResult<Observation> {
    let started = Utc::now();
    let account = db
        .collection_with_options::<ServiceAccount>(ACCOUNTS, primary_options())
        .find_one(doc! {"_id":account_id})
        .max_time(Duration::from_secs(1))
        .await?
        .filter(|a| a.is_active && a.purpose == ServiceAccountPurpose::General)
        .ok_or_else(|| AppError::Forbidden("Enrolled service account authority required".into()))?;
    crate::services::curation_grant_service::require_scope(&account, token_scope, READ_SCOPE)?;
    if !crate::services::coordination_service::RateWindowStore::admit(
        db,
        "recipient_eligibility",
        account_id,
        60,
        Duration::from_secs(60),
    )
    .await?
    .allowed
    {
        return Err(AppError::RateLimited);
    }
    let recipient = db
        .collection_with_options::<Recipient>(USERS, primary_options())
        .find_one(doc! {"_id": &query.subject})
        .projection(doc! {"_id":0,"is_active":1,"user_type":1,"platform_personal_deleting":1})
        .collation(Collation::builder().locale("simple").build())
        .max_time(Duration::from_secs(1))
        .await?;
    let eligible = recipient.is_some_and(|row| {
        row.is_active
            && row.user_type == crate::models::user::UserType::Person
            && !row.platform_personal_deleting
    });
    Ok(Observation {
        eligibility: if eligible {
            Eligibility::Eligible
        } else {
            Eligibility::Ineligible
        },
        observed_at: Utc::now(),
        valid_until: started + chrono::Duration::seconds(5),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn enrollment_requires_distinct_bounded_canonical_v4_identities() {
        let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_owned();
        assert!(parse_enrollment("").unwrap().is_empty());
        assert_eq!(parse_enrollment(&id).unwrap(), vec![id.clone()]);
        for raw in [
            format!("{id},{id}"),
            format!("{id},"),
            id.to_uppercase(),
            "00000000-0000-0000-0000-000000000000".into(),
            "not-an-id".into(),
            "aaaaaaaa-aaaa-4aaa-0aaa-aaaaaaaaaaaa".into(),
            (0..65)
                .map(|_| uuid::Uuid::new_v4().to_string())
                .collect::<Vec<_>>()
                .join(","),
        ] {
            assert!(parse_enrollment(&raw).is_err());
        }
    }
}

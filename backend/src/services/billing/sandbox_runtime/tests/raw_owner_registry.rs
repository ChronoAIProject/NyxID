use futures::TryStreamExt;

use super::{
    raw_custody::{ISSUER, NAMESPACE, header, opening_event, usage_fact},
    raw_finance::{allocated_v2, completeness_statement},
    *,
};
use crate::{
    db::SCHEMA_MIGRATIONS,
    models::{
        personal_erasure::{ErasureStatus, PersonalErasureJob},
        sandbox_usage::{
            application::COLLECTION_NAME as APPLICATIONS,
            completeness::COLLECTION_NAME as COMPLETENESS, event::COLLECTION_NAME as EVENTS,
            fact_head::COLLECTION_NAME as FACT_HEADS,
            policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
            prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
            stream::COLLECTION_NAME as STREAMS,
        },
    },
    services::{
        account_export_service,
        billing::sandbox_usage::{
            self, Config, Error, Producer, WRITE_SCOPE, custody, schema, validation,
        },
        personal_data_registry::{
            self, Erasure, ExclusionReason, Export, ExportSelector, OwnerSelector, RetainedCategory,
        },
    },
};

async fn writer(f: &Fixture) -> Producer {
    let actor = f.producer.id();
    let jti = &f.producer.token_jti;
    f.db.collection::<Document>(crate::models::service_account::COLLECTION_NAME)
        .update_one(
            doc! {"_id": actor},
            doc! {"$set": {"allowed_scopes": WRITE_SCOPE}},
        )
        .await
        .unwrap();
    f.db.collection::<Document>(crate::models::service_account_token::COLLECTION_NAME)
        .update_one(doc! {"jti": jti}, doc! {"$set": {"scope": WRITE_SCOPE}})
        .await
        .unwrap();
    let config = AppConfig {
        sandbox_usage: Config::test_ingest(NAMESPACE),
        jwt_issuer: ISSUER.into(),
        ..crate::test_utils::test_app_config()
    };
    sandbox_usage::authorize(&f.db, &config, actor, WRITE_SCOPE, jti, WRITE_SCOPE)
        .await
        .unwrap()
}

async fn accept_opening(db: &Database, writer: &Producer, owner: &str, stream: &str) -> Vec<u8> {
    let bytes = serde_json::to_vec(&opening_event(owner, stream)).unwrap();
    assert!(custody::accept(db, writer, &bytes).await.unwrap().0);
    bytes
}

async fn stream(db: &Database, id: &str) -> Document {
    db.collection::<Document>(STREAMS)
        .find_one(doc! {"_id": id})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn raw_stream_registry_finds_only_validated_resolved_owners() {
    let f = fixture("sandbox_raw_owner_registry").await;
    let writer = writer(&f).await;
    let stream_id = Uuid::new_v4().to_string();
    let opening = accept_opening(&f.db, &writer, &f.owner, &stream_id).await;
    assert!(!stream(&f.db, &stream_id).await.contains_key("owner_id"));
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
    assert_eq!(
        stream(&f.db, &stream_id).await.get_str("owner_id"),
        Ok(f.owner.as_str())
    );

    let mut usage = header(
        &f.owner,
        &stream_id,
        2,
        Some(sandbox_usage::contract::digest(&opening)),
    );
    usage["kind"] = serde_json::json!("usage");
    usage["facts"] = serde_json::json!([usage_fact()]);
    custody::accept(&f.db, &writer, &serde_json::to_vec(&usage).unwrap())
        .await
        .unwrap();
    assert_eq!(
        stream(&f.db, &stream_id).await.get_str("owner_id"),
        Ok(f.owner.as_str())
    );
    let users =
        f.db.collection::<Document>(crate::models::user::COLLECTION_NAME);
    users
        .update_one(doc! {"_id": &f.owner}, doc! {"$set": {"is_active": false}})
        .await
        .unwrap();
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
    let retained = stream(&f.db, &stream_id).await;
    assert_eq!(retained.get_str("owner_id"), Ok(f.owner.as_str()));
    assert_eq!(retained.get_i64("validated"), Ok(1));

    let bystander = Uuid::new_v4().to_string();
    let unresolved = Uuid::new_v4().to_string();
    accept_opening(&f.db, &writer, &bystander, &unresolved).await;
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
    assert!(!stream(&f.db, &unresolved).await.contains_key("owner_id"));

    let org = Uuid::new_v4().to_string();
    users
        .insert_one(bson::to_document(&crate::test_utils::test_user(&org, UserType::Org)).unwrap())
        .await
        .unwrap();
    let rejected = Uuid::new_v4().to_string();
    accept_opening(&f.db, &writer, &org, &rejected).await;
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
    assert!(!stream(&f.db, &rejected).await.contains_key("owner_id"));
    let rejected_event =
        f.db.collection::<Document>(EVENTS)
            .find_one(doc! {"stream_id": &rejected})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(rejected_event.get_str("owner_status"), Ok("rejected"));

    let entry = personal_data_registry::find(STREAMS).unwrap();
    let OwnerSelector::Fields([owner_field]) = entry.owner else {
        panic!("expected a single stream owner selector");
    };
    let streams = f.db.collection::<Document>(STREAMS);
    assert_eq!(
        streams
            .count_documents(doc! {*owner_field: &f.owner})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        streams
            .count_documents(doc! {*owner_field: &bystander})
            .await
            .unwrap(),
        0
    );
    let indexes: Vec<mongodb::IndexModel> = streams
        .list_indexes()
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(indexes.iter().any(|index| {
        index
            .keys
            .keys()
            .next()
            .is_some_and(|field| field == *owner_field)
            && index
                .options
                .as_ref()
                .is_none_or(|options| options.partial_filter_expression.is_none())
    }));

    for name in [
        EVENTS,
        STREAMS,
        COMPLETENESS,
        APPLICATIONS,
        FACT_HEADS,
        POLICY_EPOCHS,
    ] {
        let entry = personal_data_registry::find(name).unwrap();
        assert_eq!(
            entry.erasure,
            Erasure::Retained(RetainedCategory::FinancialBilling)
        );
        assert_eq!(
            entry.export,
            Export::Excluded(ExclusionReason::RetainedRecord)
        );
        assert_eq!(entry.export_selector, ExportSelector::None);
    }
    assert_eq!(
        personal_data_registry::find(PREPAID_POLICIES)
            .unwrap()
            .owner,
        OwnerSelector::NotPersonal
    );
    let export =
        account_export_service::build_admitted(&f.db, &f.owner, tokio::time::Instant::now())
            .await
            .unwrap();
    assert!(!serde_json::to_string(&export).unwrap().contains(&stream_id));
    assert!(
        export
            .sections
            .values()
            .all(|section| !section.contains_key(STREAMS))
    );

    let now = Utc::now();
    let erasure = crate::handlers::users::DeleteAccountResponse::from_job(
        &f.db,
        PersonalErasureJob {
            id: Uuid::new_v4().to_string(),
            user_id: f.owner.clone(),
            requested_by: f.owner.clone(),
            owner_deletion_policy: None,
            status: ErasureStatus::Accepted,
            inventory_version: 1,
            local_inventory_revision: 0,
            domains: Vec::new(),
            lease_token: None,
            lease_expires_at: None,
            retry_at: None,
            accepted_at: now,
            updated_at: now,
            completed_at: None,
        },
        true,
    )
    .await
    .unwrap();
    let reported = serde_json::to_value(erasure).unwrap();
    assert!(reported["retained"].as_array().unwrap().iter().any(|row| {
        row["collection"] == STREAMS && row["reason"] == "financial and billing records"
    }));
    assert_eq!(stream(&f.db, &stream_id).await, retained);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_stream_validation_refuses_to_replace_a_conflicting_owner() {
    let f = fixture("sandbox_raw_owner_conflict").await;
    let writer = writer(&f).await;
    let healthy = Uuid::new_v4().to_string();
    let opening = accept_opening(&f.db, &writer, &f.owner, &healthy).await;
    assert!(validation::process(&f.db, ISSUER).await.unwrap());

    let stream_id = Uuid::new_v4().to_string();
    accept_opening(&f.db, &writer, &f.owner, &stream_id).await;
    let usage = allocated_v2(
        &f.owner,
        &healthy,
        sandbox_usage::contract::digest(&opening),
    );
    let bytes = serde_json::to_vec(&usage).unwrap();
    assert!(custody::accept(&f.db, &writer, &bytes).await.unwrap().0);
    let statement = completeness_statement(&usage, &bytes);
    let statement_bytes = serde_json::to_vec(&statement).unwrap();
    assert!(
        sandbox_usage::completeness::accept(&f.db, &writer, &statement_bytes)
            .await
            .unwrap()
            .0
    );
    let statements = f.db.collection::<Document>(COMPLETENESS);
    let statement_key = doc! {"statement_id": statement["statement_id"].as_str().unwrap()};
    let earliest = bson::DateTime::from_millis(0);
    statements
        .update_one(
            statement_key.clone(),
            doc! {"$set": {"next_attempt_at": earliest}},
        )
        .await
        .unwrap();

    let conflicting_owner = Uuid::new_v4().to_string();
    let streams = f.db.collection::<Document>(STREAMS);
    streams
        .update_one(
            doc! {"_id": &stream_id},
            doc! {"$set": {"owner_id": &conflicting_owner, "next_attempt_at": earliest}},
        )
        .await
        .unwrap();
    streams
        .update_one(
            doc! {"_id": &healthy},
            doc! {"$set": {"next_attempt_at": bson::DateTime::from_millis(1)}},
        )
        .await
        .unwrap();
    let mut before = stream(&f.db, &stream_id).await;
    let events = f.db.collection::<Document>(EVENTS);
    let event_key = doc! {"stream_id": &stream_id};
    let event = events.find_one(event_key.clone()).await.unwrap().unwrap();
    assert_eq!(event.get_str("validation_status"), Ok("pending"));
    assert!(matches!(event.get("owner_id"), Some(bson::Bson::Null)));

    assert!(validation::process(&f.db, ISSUER).await.unwrap());
    let deferred = stream(&f.db, &stream_id).await;
    assert!(*deferred.get_datetime("next_attempt_at").unwrap() > earliest);
    assert_eq!(stream(&f.db, &healthy).await.get_i64("validated"), Ok(1));
    let pending = statements
        .find_one(statement_key.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.get_str("status"), Ok("pending"));
    assert!(*pending.get_datetime("next_attempt_at").unwrap() > earliest);

    statements
        .update_one(
            statement_key.clone(),
            doc! {"$set": {"next_attempt_at": earliest}},
        )
        .await
        .unwrap();
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
    assert_eq!(stream(&f.db, &healthy).await.get_i64("validated"), Ok(2));
    let validated = statements.find_one(statement_key).await.unwrap().unwrap();
    assert_eq!(validated.get_str("status"), Ok("validated"));

    streams
        .update_one(
            doc! {"_id": &stream_id},
            doc! {"$set": {"next_attempt_at": earliest}},
        )
        .await
        .unwrap();
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
    let after = stream(&f.db, &stream_id).await;
    let retry = *after.get_datetime("next_attempt_at").unwrap();
    assert!(retry > earliest);
    before.insert("next_attempt_at", retry);
    assert_eq!(after, before);
    assert_eq!(events.find_one(event_key).await.unwrap(), Some(event));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_stream_migration_resumes_after_conflicting_evidence_and_is_idempotent() {
    let f = fixture("sandbox_raw_owner_backfill").await;
    let writer = writer(&f).await;
    let mut ids: Vec<String> = (0..33).map(|_| Uuid::new_v4().to_string()).collect();
    ids.sort();
    let first = ids.first().unwrap();
    let last = ids.last().unwrap();
    for id in &ids {
        accept_opening(&f.db, &writer, &f.owner, id).await;
        assert!(validation::process(&f.db, ISSUER).await.unwrap());
    }
    let missing_owner = Uuid::new_v4().to_string();
    let unresolved = Uuid::new_v4().to_string();
    accept_opening(&f.db, &writer, &missing_owner, &unresolved).await;
    assert!(validation::process(&f.db, ISSUER).await.unwrap());
    f.db.collection::<Document>(crate::models::user::COLLECTION_NAME)
        .update_one(doc! {"_id": &f.owner}, doc! {"$set": {"is_active": false}})
        .await
        .unwrap();
    let streams = f.db.collection::<Document>(STREAMS);
    streams
        .update_many(doc! {}, doc! {"$unset": {"owner_id": ""}})
        .await
        .unwrap();
    streams.drop_index("stream_owner").await.unwrap();
    let markers = f.db.collection::<Document>(SCHEMA_MIGRATIONS);
    markers
        .delete_one(doc! {"_id": schema::VERSION})
        .await
        .unwrap();
    markers
        .insert_one(doc! {"_id": "sandbox_raw_usage_custody_v1"})
        .await
        .unwrap();
    assert!(matches!(
        schema::require_ready(&f.db).await,
        Err(Error::Unavailable)
    ));

    let events = f.db.collection::<Document>(EVENTS);
    events
        .update_one(
            doc! {"stream_id": last},
            doc! {"$set": {"owner_id": &missing_owner}},
        )
        .await
        .unwrap();
    assert!(matches!(
        schema::migrate(&f.db).await,
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        schema::require_ready(&f.db).await,
        Err(Error::Unavailable)
    ));
    let first_bound = stream(&f.db, first).await;
    assert_eq!(first_bound.get_str("owner_id"), Ok(f.owner.as_str()));
    assert!(!stream(&f.db, last).await.contains_key("owner_id"));

    events
        .update_one(
            doc! {"stream_id": last},
            doc! {"$set": {"owner_id": &f.owner}},
        )
        .await
        .unwrap();
    streams
        .update_one(
            doc! {"_id": last},
            doc! {"$set": {"owner_id": &missing_owner}},
        )
        .await
        .unwrap();
    assert!(matches!(
        schema::migrate(&f.db).await,
        Err(Error::Unavailable)
    ));
    assert!(matches!(
        schema::require_ready(&f.db).await,
        Err(Error::Unavailable)
    ));
    assert_eq!(
        stream(&f.db, last).await.get_str("owner_id"),
        Ok(missing_owner.as_str())
    );
    streams
        .update_one(doc! {"_id": last}, doc! {"$unset": {"owner_id": ""}})
        .await
        .unwrap();

    schema::migrate(&f.db).await.unwrap();
    schema::require_ready(&f.db).await.unwrap();
    let last_bound = stream(&f.db, last).await;
    assert_eq!(last_bound.get_str("owner_id"), Ok(f.owner.as_str()));
    assert!(!stream(&f.db, &unresolved).await.contains_key("owner_id"));
    let marker = markers
        .find_one(doc! {"_id": schema::VERSION})
        .await
        .unwrap()
        .unwrap();
    schema::migrate(&f.db).await.unwrap();
    assert_eq!(stream(&f.db, first).await, first_bound);
    assert_eq!(stream(&f.db, last).await, last_bound);
    assert_eq!(
        markers
            .find_one(doc! {"_id": schema::VERSION})
            .await
            .unwrap(),
        Some(marker)
    );
    f.db.drop().await.unwrap();
}

//! Private provider function-call state. The Chat DTOs never serialize this map.
use super::{Context, Plan, Request, adapters};
use crate::{
    crypto::{
        aes::EncryptionKeys,
        record_field::{self, RecordContext},
    },
    errors::{AppError, AppResult},
    models::{
        gemini_call_signature::{COLLECTION_NAME, GeminiCallSignature},
        platform_model::ModelFamily,
    },
    services::{erasure_admission, record_storage, transaction_service},
};
use bson::{Document, doc};
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{Database, IndexModel, options::IndexOptions};
use std::{collections::HashMap, time::Duration};
use zeroize::Zeroizing;

#[derive(Default)]
pub(super) struct Signatures(HashMap<String, Zeroizing<String>>);

impl Signatures {
    pub(super) fn insert(&mut self, call_id: String, value: String) {
        self.0.insert(call_id, Zeroizing::new(value));
    }
    pub(super) fn get(&self, call_id: &str) -> Option<&str> {
        self.0.get(call_id).map(|value| value.as_str())
    }
}

pub(crate) fn field_path(row: &GeminiCallSignature) -> [&str; 3] {
    ["signature_encrypted", &row.public_model, &row.call_id]
}

pub(super) async fn retain(
    ctx: &Context<'_>,
    model: &str,
    signatures: &Signatures,
) -> AppResult<()> {
    if signatures.0.is_empty() {
        return Ok(());
    }

    let expires_at = Utc::now() + chrono::Duration::hours(1);
    let mut rows = Vec::with_capacity(signatures.0.len());
    for (call_id, signature) in &signatures.0 {
        let mut row = GeminiCallSignature {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: ctx.actor.to_owned(),
            public_model: model.to_owned(),
            call_id: call_id.clone(),
            signature_encrypted: Vec::new(),
            encryption_version: ctx.keys.contextual_record_writes().then_some(3),
            expires_at,
        };
        let path = field_path(&row);
        let context = RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &path)?;
        row.signature_encrypted =
            record_field::encrypt_context(ctx.keys, &context, signature.as_bytes()).await?;
        rows.push(row);
    }
    let write = (ctx.db, ctx.actor, rows);
    transaction_service::run_db_only(ctx.db, &write, |tx, (db, actor, rows)| {
        Box::pin(async move {
            erasure_admission::fence_in_session(db, actor, tx).await?;
            db.collection::<GeminiCallSignature>(COLLECTION_NAME)
                .insert_many(rows)
                .session(tx)
                .await?;
            Ok(())
        })
    })
    .await
}

pub(super) async fn load(
    ctx: &Context<'_>,
    plan: &Plan,
    request: &Request,
) -> AppResult<Signatures> {
    let mut signatures = Signatures::default();
    if !(plan.model.family == ModelFamily::Gemini
        || plan.model.family == ModelFamily::Claude
            && super::certification::family_contract(&plan.tariff.tariff().contract))
    {
        return Ok(signatures);
    }
    let ids: Vec<_> = request.body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .filter_map(|call| call["id"].as_str())
        .collect();
    if ids.is_empty() {
        return Ok(signatures);
    }
    let limit = ids.len() as i64;
    let db = transaction_service::durable_database(ctx.db);
    let mut rows = db.collection::<GeminiCallSignature>(COLLECTION_NAME)
        .find(doc! {"user_id":ctx.actor,"public_model":&plan.model.public_id,"call_id":{"$in":ids},"expires_at":{"$gt":bson::DateTime::now()}})
        .limit(limit).await.map_err(|_| unavailable())?;
    let mut remaining = plan.tariff.tariff().bounds.max_request_bytes as usize;
    while let Some(row) = rows.try_next().await.map_err(|_| unavailable())? {
        let plain = decrypt(ctx.keys, &row).await?;
        remaining = remaining
            .checked_sub(plain.len())
            .ok_or_else(adapters::unsupported)?;
        signatures.insert(
            row.call_id,
            std::str::from_utf8(&plain)
                .map_err(|_| unavailable())?
                .to_owned(),
        );
    }
    Ok(signatures)
}

fn unavailable() -> AppError {
    AppError::BillingProviderUnavailable("model_response_unavailable".into())
}

async fn decrypt(
    keys: &EncryptionKeys,
    row: &GeminiCallSignature,
) -> AppResult<Zeroizing<Vec<u8>>> {
    let path = field_path(row);
    let context = RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &path)?;
    record_field::decrypt_context(
        keys,
        &context,
        row.encryption_version,
        &row.signature_encrypted,
    )
    .await
    .map_err(|_| unavailable())
}

pub(crate) async fn verify(keys: &EncryptionKeys, source: &Document) -> AppResult<()> {
    let row: GeminiCallSignature =
        bson::from_document(source.clone()).map_err(|_| unavailable())?;
    if row.encryption_version != Some(3) {
        return Err(unavailable());
    }
    let path = field_path(&row);
    let context = RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &path)?;
    keys.authenticate_current_record(&row.signature_encrypted, &context)
        .await
}

pub(crate) async fn rewrap(
    db: &Database,
    keys: &EncryptionKeys,
    source: &Document,
) -> AppResult<bool> {
    if verify(keys, source).await.is_ok() {
        return Ok(false);
    }
    let row: GeminiCallSignature =
        bson::from_document(source.clone()).map_err(|_| unavailable())?;
    let plain = decrypt(keys, &row).await?;
    let path = field_path(&row);
    let context = RecordContext::new(COLLECTION_NAME, &row.id, &row.user_id, &path)?;
    let encrypted = keys.encrypt_record(&plain, &context).await?;
    keys.authenticate_current_record(&encrypted, &context)
        .await?;
    let bytes = bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes: encrypted,
    };
    let result = transaction_service::durable_database(db)
        .collection::<Document>(COLLECTION_NAME)
        .update_one(
            record_storage::exact_document_predicate(source),
            doc! {"$set":{"signature_encrypted": bytes, "encryption_version":3}},
        )
        .await?;
    Ok(result.matched_count == 1)
}

pub(super) async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<GeminiCallSignature>(COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id":1,"public_model":1,"call_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        ])
        .await?;
    Ok(())
}

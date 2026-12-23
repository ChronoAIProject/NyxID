//! Guild uses only contextual envelopes. Both replay phases share one field.
use crate::{
    crypto::aes::{EncryptionKeys, RecordContext},
    errors::{AppError, AppResult},
    models::guild_run::COLLECTION_NAME,
    services::{record_storage, transaction_service},
};
use bson::{Bson, Document, doc};
use mongodb::Database;

pub(crate) fn path<'a>(purpose: &'a str, generation: &'a str) -> [&'a str; 3] {
    ["sealed", purpose, generation]
}

pub(crate) struct Material<'a> {
    id: &'a str,
    pub owner: &'a str,
    pub purpose: &'static str,
    pub generation: String,
    pub bytes: &'a [u8],
}

pub(crate) fn material(row: &Document) -> AppResult<Option<Material<'_>>> {
    let invalid = || AppError::AssistantTurnRequired;
    let purpose = match row.get_str("phase") {
        Ok("held") => "briefing",
        Ok("finishing") => "finish",
        Ok("offered" | "claiming" | "running" | "settled" | "ended")
            if matches!(row.get("sealed"), None | Some(Bson::Null)) =>
        {
            return Ok(None);
        }
        _ => return Err(invalid()),
    };
    Ok(Some(Material {
        id: row.get_str("_id").map_err(|_| invalid())?,
        owner: row.get_str("user_id").map_err(|_| invalid())?,
        generation: row
            .get_i64("generation")
            .map_err(|_| invalid())?
            .to_string(),
        purpose,
        bytes: row.get_binary_generic("sealed").map_err(|_| invalid())?,
    }))
}

pub(crate) async fn verify(keys: &EncryptionKeys, source: &Document) -> AppResult<()> {
    let Some(data) = material(source)? else {
        return Ok(());
    };
    let parts = path(data.purpose, &data.generation);
    let context = RecordContext::new(COLLECTION_NAME, data.id, data.owner, &parts)?;
    keys.authenticate_current_record(data.bytes, &context).await
}

pub(crate) async fn rewrap(
    db: &Database,
    keys: &EncryptionKeys,
    source: &Document,
) -> AppResult<bool> {
    let Some(data) = material(source)? else {
        return Ok(false);
    };
    let parts = path(data.purpose, &data.generation);
    let context = RecordContext::new(COLLECTION_NAME, data.id, data.owner, &parts)?;
    if keys
        .authenticate_current_record(data.bytes, &context)
        .await
        .is_ok()
    {
        return Ok(false);
    }
    let plain = keys.decrypt_record(data.bytes, &context).await?;
    let bytes = keys.encrypt_record(&plain, &context).await?;
    keys.authenticate_current_record(&bytes, &context).await?;
    let sealed = bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic,
        bytes,
    };
    let result = transaction_service::durable_database(db)
        .collection::<Document>(COLLECTION_NAME)
        .update_one(
            record_storage::exact_document_predicate(source),
            doc! {"$set":{"sealed":sealed}},
        )
        .await?;
    Ok(result.matched_count == 1)
}

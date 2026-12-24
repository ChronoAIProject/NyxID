//! Guild uses only contextual envelopes. Both replay phases share one field.
use crate::{
    crypto::aes::{EncryptionKeys, RecordContext},
    errors::{AppError, AppResult},
    models::{guild_answer, guild_link, guild_run},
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

pub(crate) fn material<'a>(collection: &str, row: &'a Document) -> AppResult<Option<Material<'a>>> {
    let invalid = || AppError::AssistantTurnRequired;
    let phase = row.get_str("phase").map_err(|_| invalid())?;
    let purpose = match (collection, phase) {
        (crate::models::workspace_proposal::COLLECTION_NAME, "head")
            if row.get("sealed").is_none() =>
        {
            return Ok(None);
        }
        (crate::models::workspace_proposal::COLLECTION_NAME, "proposal") => "proposal",
        (guild_answer::COLLECTION_NAME, "sending") => "answer",
        (guild_answer::COLLECTION_NAME, "pending" | "running" | "ended")
            if matches!(row.get("sealed"), None | Some(Bson::Null)) =>
        {
            return Ok(None);
        }
        (guild_link::COLLECTION_NAME, "creating") => "create",
        (guild_link::COLLECTION_NAME, "linked" | "ended")
            if matches!(row.get("sealed"), None | Some(Bson::Null)) =>
        {
            return Ok(None);
        }
        (guild_run::COLLECTION_NAME, "held") => "briefing",
        (guild_run::COLLECTION_NAME, "finishing") => "finish",
        (
            guild_run::COLLECTION_NAME,
            "offered" | "claiming" | "running" | "settled" | "waiting" | "ended",
        ) if matches!(row.get("sealed"), None | Some(Bson::Null)) => {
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

pub(crate) async fn verify(
    collection: &str,
    keys: &EncryptionKeys,
    source: &Document,
) -> AppResult<()> {
    let Some(data) = material(collection, source)? else {
        return Ok(());
    };
    let parts = path(data.purpose, &data.generation);
    let context = RecordContext::new(collection, data.id, data.owner, &parts)?;
    keys.authenticate_current_record(data.bytes, &context).await
}

pub(crate) async fn rewrap(
    collection: &str,
    db: &Database,
    keys: &EncryptionKeys,
    source: &Document,
) -> AppResult<bool> {
    let Some(data) = material(collection, source)? else {
        return Ok(false);
    };
    let parts = path(data.purpose, &data.generation);
    let context = RecordContext::new(collection, data.id, data.owner, &parts)?;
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
        .collection::<Document>(collection)
        .update_one(
            record_storage::exact_document_predicate(source),
            doc! {"$set":{"sealed":sealed}},
        )
        .await?;
    Ok(result.matched_count == 1)
}

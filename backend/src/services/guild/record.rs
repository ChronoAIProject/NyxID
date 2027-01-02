//! Guild uses only contextual envelopes. Replay phases share one field.
use crate::{
    crypto::aes::{EncryptionKeys, RecordContext},
    errors::{AppError, AppResult},
    models::{guild_answer, guild_link, guild_run, workspace_request},
    services::{record_storage, transaction_service},
};
use bson::{Bson, Document, doc};
use mongodb::Database;

pub(crate) fn path<'a>(purpose: &'a str, generation: &'a str) -> [&'a str; 3] {
    ["sealed", purpose, generation]
}

pub(crate) fn request_purpose(state: workspace_request::State) -> &'static str {
    use workspace_request::State;
    match state {
        State::Waiting | State::Expired => "request",
        State::Sending => "approved",
        State::Declined => "declined",
        State::Failed => "failed",
        State::Sent => "sent",
    }
}

pub(crate) fn material<'a>(collection: &str, row: &'a Document) -> AppResult<Option<Envelope<'a>>> {
    let invalid = || AppError::AssistantTurnRequired;
    let phase = if collection == workspace_request::COLLECTION_NAME {
        "state"
    } else {
        "phase"
    };
    let phase = row.get_str(phase).map_err(|_| invalid())?;
    let purpose = match (collection, phase) {
        (workspace_request::COLLECTION_NAME, _) => {
            request_purpose(bson::from_bson(Bson::String(phase.to_owned())).map_err(|_| invalid())?)
        }
        (crate::models::workspace_proposal::COLLECTION_NAME, "head" | "cma_create")
            if row.get("sealed").is_none() =>
        {
            return Ok(None);
        }
        (crate::models::workspace_template::COLLECTION_NAME, "template") => "template",
        (crate::models::workspace_template::COLLECTION_NAME, "vacancies") => "vacancies",
        (
            crate::models::workspace_template::COLLECTION_NAME,
            crate::services::assistant_workspaces::setup::templates::role::PHASE,
        ) => phase,
        (crate::models::workspace_proposal::COLLECTION_NAME, "proposal") => "proposal",
        (crate::models::guild_review::COLLECTION_NAME, "pending") => "review",
        (crate::models::guild_review::COLLECTION_NAME, "decided")
            if matches!(row.get("sealed"), None | Some(Bson::Null)) =>
        {
            return Ok(None);
        }
        (guild_answer::COLLECTION_NAME, "sending") => "answer",
        (
            guild_answer::COLLECTION_NAME,
            "pending" | "running" | super::asks::ORG_ANSWER | "ended",
        ) if matches!(row.get("sealed"), None | Some(Bson::Null)) => {
            return Ok(None);
        }
        (guild_link::COLLECTION_NAME, "creating") => "create",
        (guild_link::COLLECTION_NAME, "linked" | "ended")
            if matches!(row.get("sealed"), None | Some(Bson::Null)) =>
        {
            return Ok(None);
        }
        (guild_run::COLLECTION_NAME, "held") => "briefing",
        (guild_run::COLLECTION_NAME, "running" | "settled")
            if row.get_bool("question_pending").ok() == Some(true) =>
        {
            "question"
        }
        (guild_run::COLLECTION_NAME, "settled")
            if matches!(row.get("sealed"), Some(Bson::Binary(_))) =>
        {
            "correction"
        }
        (guild_run::COLLECTION_NAME, "finishing") => "finish",
        (
            guild_run::COLLECTION_NAME,
            "offered" | "claiming" | "running" | "settled" | "waiting" | "ended",
        ) if matches!(row.get("sealed"), None | Some(Bson::Null)) => {
            return Ok(None);
        }
        _ => return Err(invalid()),
    };
    Ok(Some(Envelope {
        id: row.get_str("_id").map_err(|_| invalid())?,
        owner: row.get_str("user_id").map_err(|_| invalid())?,
        path: [
            "sealed".into(),
            purpose.into(),
            row.get_i64(if row.contains_key("record_generation") {
                "record_generation"
            } else {
                "generation"
            })
            .map_err(|_| invalid())?
            .to_string()
            .into(),
        ],
        bytes: row.get_binary_generic("sealed").map_err(|_| invalid())?,
    }))
}

pub(crate) const ARGUMENTS: &str = "pending_arguments";

pub(crate) fn arguments_path<'a>(card: &'a str, digest: &'a str) -> [&'a str; 3] {
    [ARGUMENTS, card, digest]
}

pub(crate) struct Envelope<'a> {
    id: &'a str,
    pub owner: &'a str,
    pub path: [std::borrow::Cow<'a, str>; 3],
    pub bytes: &'a [u8],
}

impl Envelope<'_> {
    pub fn parts(&self) -> [&str; 3] {
        self.path.each_ref().map(|s| s.as_ref())
    }
}

pub(crate) fn envelope<'a>(
    collection: &str,
    source: &'a Document,
    field: &str,
) -> AppResult<Option<Envelope<'a>>> {
    if field == "sealed" {
        return material(collection, source);
    }
    let invalid = || AppError::AssistantTurnRequired;
    if collection != guild_run::COLLECTION_NAME || field != ARGUMENTS {
        return Err(invalid());
    }
    if matches!(source.get(field), None | Some(Bson::Null)) {
        return Ok(None);
    }
    let text = |key| source.get_str(key).map_err(|_| invalid());
    let (card, digest) = if matches!(source.get("card"), None | Some(Bson::Null)) {
        (text("resumed_card")?, text("approved_call")?)
    } else {
        (text("card")?, text("pending_call")?)
    };
    Ok(Some(Envelope {
        id: text("_id")?,
        owner: text("user_id")?,
        path: arguments_path(card, digest).map(Into::into),
        bytes: source.get_binary_generic(field).map_err(|_| invalid())?,
    }))
}

fn fields(collection: &str) -> &'static [&'static str] {
    if collection == guild_run::COLLECTION_NAME {
        &["sealed", ARGUMENTS]
    } else {
        &["sealed"]
    }
}

pub(crate) async fn verify(
    collection: &str,
    keys: &EncryptionKeys,
    source: &Document,
) -> AppResult<()> {
    for &field in fields(collection) {
        if let Some(data) = envelope(collection, source, field)? {
            let parts = data.parts();
            let context = RecordContext::new(collection, data.id, data.owner, &parts)?;
            keys.authenticate_current_record(data.bytes, &context)
                .await?;
        }
    }
    Ok(())
}

pub(crate) async fn rewrap(
    collection: &str,
    db: &Database,
    keys: &EncryptionKeys,
    source: &Document,
) -> AppResult<bool> {
    let mut update = Document::new();
    for &field in fields(collection) {
        let Some(data) = envelope(collection, source, field)? else {
            continue;
        };
        let parts = data.parts();
        let context = RecordContext::new(collection, data.id, data.owner, &parts)?;
        if keys
            .authenticate_current_record(data.bytes, &context)
            .await
            .is_ok()
        {
            continue;
        }
        let plain = keys.decrypt_record(data.bytes, &context).await?;
        let bytes = keys.encrypt_record(&plain, &context).await?;
        keys.authenticate_current_record(&bytes, &context).await?;
        update.insert(
            field,
            bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes,
            },
        );
    }
    if update.is_empty() {
        return Ok(false);
    }
    let result = transaction_service::durable_database(db)
        .collection::<Document>(collection)
        .update_one(
            record_storage::exact_document_predicate(source),
            doc! {"$set":update},
        )
        .await?;
    Ok(result.matched_count == 1)
}

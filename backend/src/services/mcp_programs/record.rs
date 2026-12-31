//! The migration walk and retirement census use the same field identities
//! as the journal. Array offsets in BSON are zero based, positions are not.
use super::{EncryptionKeys, MAX_BSON, RUNS, RecordContext, transaction_service};
use crate::errors::{AppError, AppResult};
use bson::{Binary, Bson, Document, doc, spec::BinarySubtype};
use mongodb::Database;

pub(crate) const FIELDS: &[&str] = &[
    "program.ciphertext",
    "input.ciphertext",
    "checkpoint.ciphertext",
    "replays[].ciphertext",
    "journal[].payload.ciphertext",
    "final_answer.ciphertext",
];

pub(crate) struct Envelope<'a> {
    pub id: &'a str,
    pub owner: &'a str,
    field: &'static str,
    position: String,
    revision: String,
    location: String,
    pub bytes: &'a [u8],
}

impl Envelope<'_> {
    pub fn parts(&self) -> [&str; 4] {
        [self.field, self.id, &self.position, &self.revision]
    }
}

fn invalid() -> AppError {
    AppError::Internal("Invalid encrypted program record".into())
}

pub(crate) fn envelopes<'a>(row: &'a Document, label: &str) -> AppResult<Vec<Envelope<'a>>> {
    let mut items = Vec::new();
    let mut add =
        |field, position: usize, location: String, sealed: &'a Document| -> AppResult<()> {
            let revision = sealed.get_i64("revision").map_err(|_| invalid())?;
            if revision < 1 {
                return Err(invalid());
            }
            items.push(Envelope {
                id: row.get_str("_id").map_err(|_| invalid())?,
                owner: row.get_str("owner_id").map_err(|_| invalid())?,
                field,
                position: position.to_string(),
                revision: revision.to_string(),
                location,
                bytes: sealed
                    .get_binary_generic("ciphertext")
                    .map_err(|_| invalid())?,
            });
            Ok(())
        };
    let optional = |value: Option<&'a Bson>| match value {
        None | Some(Bson::Null) => Ok(None),
        Some(Bson::Document(d)) => Ok(Some(d)),
        _ => Err(invalid()),
    };
    match label {
        "journal[].payload.ciphertext" | "replays[].ciphertext" => {
            let journal = label.starts_with("journal");
            let key = if journal { "journal" } else { "replays" };
            if let Some(array) = row.get(key) {
                for (i, element) in array.as_array().ok_or_else(invalid)?.iter().enumerate() {
                    let item = element.as_document().ok_or_else(invalid)?;
                    if journal {
                        if let Some(sealed) = optional(item.get("payload"))? {
                            add(
                                "journal",
                                i + 1,
                                format!("journal.{i}.payload.ciphertext"),
                                sealed,
                            )?;
                        }
                    } else {
                        add("replay", i + 1, format!("replays.{i}.ciphertext"), item)?;
                    }
                }
            }
        }
        _ => {
            let field = FIELDS
                .iter()
                .copied()
                .find(|s| *s == label)
                .and_then(|s| s.strip_suffix(".ciphertext"))
                .ok_or_else(invalid)?;
            if let Some(sealed) = optional(row.get(field))? {
                add(field, 0, label.to_owned(), sealed)?;
            }
        }
    }
    Ok(items)
}

pub(crate) async fn verify(keys: &EncryptionKeys, row: &Document) -> AppResult<()> {
    for field in FIELDS {
        for data in envelopes(row, field)? {
            let path = data.parts();
            let context = RecordContext::new(RUNS, data.id, data.owner, &path)?;
            keys.authenticate_current_record(data.bytes, &context)
                .await?;
        }
    }
    Ok(())
}

pub(crate) async fn rewrap(
    db: &Database,
    keys: &EncryptionKeys,
    row: &Document,
) -> AppResult<bool> {
    let mut update = Document::new();
    let source = bson::to_vec(row).map_err(|_| invalid())?;
    let mut size = source.len();
    for field in FIELDS {
        for data in envelopes(row, field)? {
            let path = data.parts();
            let context = RecordContext::new(RUNS, data.id, data.owner, &path)?;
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
            size = size - data.bytes.len() + bytes.len();
            update.insert(
                data.location,
                Binary {
                    subtype: BinarySubtype::Generic,
                    bytes,
                },
            );
        }
    }
    if update.is_empty() {
        return Ok(false);
    }
    if size > MAX_BSON {
        return Err(invalid());
    }
    // A full source predicate plus the replacement can exceed MongoDB's
    // command size. Compare the exact BSON under snapshot isolation. A
    // concurrent lease, sweep or erasure conflicts with this same-row write.
    let runs = db.collection::<Document>(RUNS);
    let id = doc! {"_id":row.get_str("_id").map_err(|_|invalid())?};
    transaction_service::run_db_only(
        db,
        &(runs, id, source, update),
        |tx, (runs, id, source, update)| {
            Box::pin(async move {
                let Some(current) = runs.find_one(id.clone()).session(&mut *tx).await? else {
                    return Ok(false);
                };
                if bson::to_vec(&current).map_err(|_| invalid())? != *source {
                    return Ok(false);
                }
                let result = runs
                    .update_one(id.clone(), doc! {"$set":update.clone()})
                    .session(&mut *tx)
                    .await?;
                if current.get_str("operation_digest").is_ok() {
                    let marked = db_row(runs, id, tx).await?;
                    super::journal::bounded(&marked).map_err(|_| invalid())?;
                }
                Ok(result.matched_count == 1)
            })
        },
    )
    .await
}

async fn db_row(
    runs: &mongodb::Collection<Document>,
    id: &Document,
    tx: &mut mongodb::ClientSession,
) -> AppResult<super::McpProgramRun> {
    let row = runs
        .find_one(id.clone())
        .session(tx)
        .await?
        .ok_or_else(invalid)?;
    bson::from_document(row).map_err(|_| invalid())
}

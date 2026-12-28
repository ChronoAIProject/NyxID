//! Write-only website credentials. All access uses the polymorphic owner ACL.
mod preparation;
mod receipt_authority;
pub(crate) mod receipt_create;
mod receipt_identity;
pub(crate) mod receipt_indexes;
#[cfg(test)]
mod setup_key_tests;
#[cfg(test)]
pub(crate) use receipt_authority::TEST_CLOCK as receipt_test_clock;

use crate::crypto::record_field;
use chrono::Utc;
use futures::TryStreamExt;
use mongodb::{
    Database,
    bson::{self, doc},
};
use serde::Deserialize;
use totp_rs::{Algorithm, Builder, Secret, Totp, TotpError};
use zeroize::Zeroizing;

use crate::{
    crypto::aes::EncryptionKeys,
    errors::{AppError, AppResult},
    models::saved_login::{COLLECTION_NAME, SavedLogin},
    services::{
        audit_service::{
            AuditActor,
            required::{self, TextField},
        },
        org_service, security_effect_service,
    },
};

#[derive(Deserialize)]
pub struct Input {
    pub label: String,
    pub allowed_origins: Vec<String>,
    pub username: Zeroizing<String>,
    pub password: Option<Zeroizing<String>>,
    pub totp_secret: Option<Zeroizing<String>>,
    #[serde(default)]
    pub confirm_each_sign_in: bool,
}
impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SavedLoginInput { [REDACTED] }")
    }
}

pub async fn authorize(db: &Database, actor: &str, owner: &str) -> AppResult<()> {
    if !org_service::resolve_owner_access(db, actor, owner)
        .await?
        .can_write()
    {
        return Err(AppError::Forbidden(
            "Saved logins require owner or organization admin access".into(),
        ));
    }
    Ok(())
}

fn invalid() -> AppError {
    AppError::ValidationError(
        "Invalid saved login: use a label, exact HTTPS origins and bounded credential values"
            .into(),
    )
}

/// Return the storage form separately. The creation receipt needs the original input.
fn validate(input: &Input) -> AppResult<Option<Zeroizing<String>>> {
    if input.label.trim().is_empty()
        || input.label.len() > 100
        || input.allowed_origins.is_empty()
        || input.allowed_origins.len() > 16
        || input.username.is_empty()
        || input.username.len() > 1024
        || input
            .password
            .as_ref()
            .is_some_and(|v| v.is_empty() || v.len() > 16384)
    {
        return Err(invalid());
    }
    for origin in &input.allowed_origins {
        let url = url::Url::parse(origin).map_err(|_| invalid())?;
        if url.scheme() != "https"
            || url.host_str().is_none_or(|host| host.contains('*'))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || url.origin().ascii_serialization() != *origin
        {
            return Err(invalid());
        }
    }
    input
        .totp_secret
        .as_ref()
        .map(|text| parse_totp(text).map(|(_, normalized)| normalized))
        .transpose()
}

const MAX_TOTP_BYTES: usize = 4096;

fn invalid_totp() -> AppError {
    AppError::ValidationError(
        "Paste the setup key or the otpauth:// address that the site shows.".into(),
    )
}

fn setup_key(text: &str) -> AppResult<(Secret, Zeroizing<String>)> {
    let mut key = Zeroizing::new(String::with_capacity(text.len()));
    key.extend(text.chars().filter(|c| !c.is_whitespace() && *c != '-'));
    let end = key.trim_end_matches('=').len();
    key.truncate(end);
    key.make_ascii_uppercase();
    let secret = Secret::try_from_base32(key.as_str()).map_err(|_| invalid_totp())?;
    // The decoder can discard incomplete trailing bits. Keep accepting legacy
    // keys, but require a complete Base32 encoding for newly supported sizes.
    let bytes = secret.as_bytes().len();
    if bytes < 10 || (bytes < 16 && Zeroizing::new(secret.to_base32()) != key) {
        return Err(invalid_totp());
    }
    Ok((secret, key))
}

fn parse_totp(value: &str) -> AppResult<(Totp, Zeroizing<String>)> {
    if value.len() > MAX_TOTP_BYTES {
        return Err(invalid_totp());
    }
    let value = value.trim_start();
    if !value.starts_with("otpauth://") {
        let (secret, normalized) = setup_key(value)?;
        // The site controls the key length. All other parameters are fixed here.
        let totp = Builder::new()
            .with_algorithm(Algorithm::SHA1)
            .with_digits(6)
            .with_step_duration(30)
            .with_secret(secret)
            .build_noncompliant();
        return Ok((totp, normalized));
    }

    // Keep every URI the previous server accepted, including its escaping.
    if let Ok(totp) = Totp::from_url(value) {
        return Ok((totp, Zeroizing::new(value.to_owned())));
    }

    // Rewrite only the secret. Re-encoding the label or other parameters can
    // change the issuer or expand a previously accepted URI past the byte cap.
    let value = value.trim_end();
    let (address, fragment) = value.split_once('#').unwrap_or((value, ""));
    let (prefix, query) = address.split_once('?').ok_or_else(invalid_totp)?;
    let mut normalized = Zeroizing::new(String::with_capacity(value.len()));
    normalized.push_str(prefix);
    let mut found = false;
    for (index, pair) in query.split('&').enumerate() {
        normalized.push(if index == 0 { '?' } else { '&' });
        if let Some((name, text)) = url::form_urlencoded::parse(pair.as_bytes()).next()
            && name == "secret"
        {
            if found {
                return Err(invalid_totp());
            }
            found = true;
            let text = Zeroizing::new(text.into_owned());
            let (_, key) = setup_key(&text)?;
            normalized.push_str("secret=");
            normalized.push_str(&key);
        } else {
            normalized.push_str(pair);
        }
    }
    if !found {
        return Err(invalid_totp());
    }
    if !fragment.is_empty() {
        normalized.push('#');
        normalized.push_str(fragment);
    }
    let totp = match Totp::from_url(normalized.as_str()) {
        Ok(totp) => totp,
        Err(TotpError::SecretTooShort { bits: 80.. }) => {
            // totp-rs checks the period *after* key length. Never generate
            // with a zero step, even when all the earlier URI checks passed.
            let totp = Totp::from_url_unchecked(normalized.as_str()).map_err(|_| invalid_totp())?;
            if totp.step() == 0 || !(6..=8).contains(&totp.digits()) {
                return Err(invalid_totp());
            }
            totp
        }
        _ => return Err(invalid_totp()),
    };
    Ok((totp, normalized))
}

pub fn one_time_code(value: &str, time: u64) -> AppResult<Zeroizing<String>> {
    // Both Totp and Token zeroize on drop with the zeroize feature.
    let (totp, _) = parse_totp(value)?;
    Ok(Zeroizing::new(totp.generate(time).to_string()))
}

pub async fn list(db: &Database, actor: &str, owner: &str) -> AppResult<Vec<SavedLogin>> {
    authorize(db, actor, owner).await?;
    Ok(db
        .collection::<SavedLogin>(COLLECTION_NAME)
        .find(doc! {"user_id":owner})
        .sort(doc! {"label":1,"_id":1})
        .limit(500)
        .await?
        .try_collect()
        .await?)
}

pub async fn get(db: &Database, actor: &str, id: &str) -> AppResult<SavedLogin> {
    let login = db
        .collection::<SavedLogin>(COLLECTION_NAME)
        .find_one(doc! {"_id":id})
        .await?
        .ok_or_else(|| AppError::NotFound("Saved login not found".into()))?;
    authorize(db, actor, &login.user_id).await?;
    Ok(login)
}

#[cfg(test)]
pub async fn put(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &str,
    owner: &str,
    id: Option<&str>,
    input: Input,
) -> AppResult<SavedLogin> {
    put_for_actor(
        db,
        keys,
        &AuditActor {
            user_id: actor.to_owned(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        owner,
        id,
        input,
    )
    .await
}

pub async fn put_for_actor(
    db: &Database,
    keys: &EncryptionKeys,
    actor: &AuditActor,
    owner: &str,
    id: Option<&str>,
    input: Input,
) -> AppResult<SavedLogin> {
    let actor_id = actor.user_id.as_str();
    authorize(db, actor_id, owner).await?;
    let mut input = input;
    input.totp_secret = validate(&input)?;
    let existing_source = if let Some(id) = id {
        Some(
            db.collection::<bson::Document>(COLLECTION_NAME)
                .find_one(doc! {"_id":id})
                .await?
                .ok_or_else(|| AppError::NotFound("Saved login not found".into()))?,
        )
    } else {
        None
    };
    let existing = if let Some(source) = &existing_source {
        let row: SavedLogin = bson::from_document(source.clone())
            .map_err(|_| AppError::Internal("Invalid saved login storage".into()))?;
        if row.user_id != owner {
            return Err(AppError::Forbidden(
                "A saved login cannot change owners".into(),
            ));
        }
        Some(row)
    } else {
        None
    };
    let record_id = existing
        .as_ref()
        .map(|row| row.id.clone())
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let login =
        preparation::prepare_login(keys, record_id, owner, existing.as_ref(), input).await?;
    let intent = preparation::write_intent(actor, &login, id.is_some())?;
    let mut session = db.client().start_session().await?;
    let db = db.clone();
    let actor_id = actor_id.to_owned();
    let owner = owner.to_owned();
    let is_replace = id.is_some();
    let replace_filter = if is_replace {
        Some(secret_predicate(
            existing_source.as_ref().ok_or_else(invalid)?,
        ))
    } else {
        None
    };
    let stored = login.clone();
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .and_run2(async move |session| {
            let result: AppResult<()> = async {
                super::erasure_admission::fence_in_session(&db, &actor_id, session).await?;
                if owner != actor_id {
                    super::erasure_admission::fence_in_session(&db, &owner, session).await?;
                }
                if !super::org_membership_authority::fence_owner_write_in_session(
                    &db, session, &actor_id, &owner,
                )
                .await?
                {
                    return Err(AppError::Forbidden(
                        "Saved logins require owner or organization admin access".into(),
                    ));
                }
                if let Some(filter) = replace_filter.as_ref() {
                    let result = db
                        .collection::<SavedLogin>(COLLECTION_NAME)
                        .replace_one(filter.clone(), &stored)
                        .session(&mut *session)
                        .await?;
                    if result.matched_count != 1 {
                        return Err(AppError::NotFound("Saved login not found".into()));
                    }
                } else {
                    db.collection::<SavedLogin>(COLLECTION_NAME)
                        .insert_one(&stored)
                        .session(&mut *session)
                        .await?;
                }
                security_effect_service::enqueue_in_session(
                    &db,
                    session,
                    std::slice::from_ref(&intent),
                )
                .await?;
                Ok(())
            }
            .await;
            super::api_key_mutation_service::transaction_result(result)
        })
        .await
        .map_err(super::api_key_mutation_service::map_transaction_error)?;
    Ok(login)
}

#[cfg(test)]
pub async fn delete(db: &Database, actor: &str, id: &str) -> AppResult<()> {
    delete_for_actor(
        db,
        &AuditActor {
            user_id: actor.to_owned(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        id,
    )
    .await
}

pub async fn delete_for_actor(db: &Database, actor: &AuditActor, id: &str) -> AppResult<()> {
    let login = get(db, &actor.user_id, id).await?;
    let intent = required::intent_preserving_actor(
        actor,
        "saved_login_deleted",
        Some(serde_json::json!({
            "login_id": required::text(TextField::Identifier, id),
        })),
    )?;
    let db = db.clone();
    let actor_id = actor.user_id.clone();
    let id = id.to_owned();
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .write_concern(mongodb::options::WriteConcern::majority())
        .and_run2(async move |session| {
            let result = Box::pin(async {
                let deleted = db
                    .collection::<SavedLogin>(COLLECTION_NAME)
                    .delete_one(doc! {"_id":&id,"user_id":&login.user_id})
                    .session(&mut *session)
                    .await?;
                if deleted.deleted_count != 1 {
                    return Err(AppError::NotFound("Saved login not found".into()));
                }
                if !super::org_membership_authority::fence_owner_write_in_session(
                    &db,
                    session,
                    &actor_id,
                    &login.user_id,
                )
                .await?
                {
                    return Err(AppError::Forbidden(
                        "Saved logins require owner or organization admin access".into(),
                    ));
                }
                Box::pin(super::machine_access_service::quarantine_login_in_session(
                    &db, &id, session,
                ))
                .await?;
                db.collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
                    .update_many(
                        doc! {"saved_login_ids":&id},
                        doc! {"$pull":{"saved_login_ids":&id}},
                    )
                    .session(&mut *session)
                    .await?;
                db.collection::<bson::Document>(
                    crate::models::assistant_acknowledgement::COLLECTION_NAME,
                )
                .update_many(
                    doc! {"kind":"saved_login","service_id":&id,"status":"pending"},
                    doc! {"$set":{"status":"expired"}},
                )
                .session(&mut *session)
                .await?;
                security_effect_service::enqueue_in_session(
                    &db,
                    session,
                    std::slice::from_ref(&intent),
                )
                .await?;
                Ok(())
            })
            .await;
            super::api_key_mutation_service::transaction_result(result)
        })
        .await
        .map_err(super::api_key_mutation_service::map_transaction_error)
}

async fn encrypt_field(
    keys: &EncryptionKeys,
    id: &str,
    owner: &str,
    field: &str,
    value: &[u8],
) -> AppResult<Vec<u8>> {
    let path = [field];
    record_field::encrypt_with_context(keys, value, || {
        crate::crypto::aes::RecordContext::new(COLLECTION_NAME, id, owner, &path)
    })
    .await
}
async fn decrypt_field(
    keys: &EncryptionKeys,
    login: &SavedLogin,
    field: &str,
    value: &[u8],
) -> AppResult<Zeroizing<Vec<u8>>> {
    let path = [field];
    let plaintext = record_field::decrypt_with_context(
        keys,
        value,
        login.secret_context_version,
        || {
            crate::crypto::aes::RecordContext::new(
                COLLECTION_NAME,
                &login.id,
                &login.user_id,
                &path,
            )
        },
        || AppError::Internal("Saved login format is unavailable".into()),
    )
    .await?;
    validate_plaintext(field, &plaintext)?;
    Ok(plaintext)
}
pub(super) fn validate_plaintext(field: &str, value: &[u8]) -> AppResult<()> {
    let text = std::str::from_utf8(value)
        .map_err(|_| AppError::Internal("Saved login encoding unavailable".into()))?;
    let max = match field {
        "username_encrypted" => 1024,
        "password_encrypted" => 16384,
        "totp_secret_encrypted" => MAX_TOTP_BYTES,
        _ => return Err(invalid()),
    };
    if text.is_empty() || text.len() > max {
        return Err(AppError::Internal("Saved login secret is invalid".into()));
    }
    if field == "totp_secret_encrypted" {
        parse_totp(text)?;
    }
    Ok(())
}
fn secret_predicate(source: &bson::Document) -> bson::Document {
    super::record_storage::source_predicate(
        source,
        &[
            "user_id",
            "username_encrypted",
            "password_encrypted",
            "totp_secret_encrypted",
            "secret_context_version",
            "updated_at",
        ],
    )
}
/// The runner supplies the authoritative snapshot. Every field is authenticated
/// and validated before a single exact-source CAS; no credential epoch changes.
pub(crate) async fn migrate_secret_snapshot(
    db: &Database,
    keys: &EncryptionKeys,
    source: &bson::Document,
) -> AppResult<bool> {
    if !keys.contextual_record_writes() {
        return Err(AppError::Conflict(
            "Contextual writer cutover is required before migration".into(),
        ));
    }
    let login: SavedLogin = bson::from_document(source.clone())
        .map_err(|_| AppError::Internal("Invalid saved login storage".into()))?;
    let mut set = doc! {"secret_context_version":3_i32};
    for (field, ciphertext) in [
        ("username_encrypted", Some(&login.username_encrypted)),
        ("password_encrypted", login.password_encrypted.as_ref()),
        (
            "totp_secret_encrypted",
            login.totp_secret_encrypted.as_ref(),
        ),
    ] {
        if let Some(ciphertext) = ciphertext {
            let plaintext = decrypt_field(keys, &login, field, ciphertext).await?;
            let target = encrypt_field(keys, &login.id, &login.user_id, field, &plaintext).await?;
            keys.authenticate_current_record(
                &target,
                &crate::crypto::aes::RecordContext::new(
                    COLLECTION_NAME,
                    &login.id,
                    &login.user_id,
                    &[field],
                )?,
            )
            .await?;
            set.insert(
                field,
                bson::Binary {
                    subtype: bson::spec::BinarySubtype::Generic,
                    bytes: target,
                },
            );
        }
    }
    let durable = super::transaction_service::durable_database(db);
    let mut tx = super::erasure_admission::begin_write(&durable, &login.user_id).await?;
    let result = durable
        .collection::<bson::Document>(COLLECTION_NAME)
        .update_one(secret_predicate(source), doc! {"$set":set})
        .session(&mut tx)
        .await
        .map(|result| result.matched_count == 1)
        .map_err(AppError::from);
    super::org_membership_authority::finish(tx, result).await
}
pub(crate) async fn verify_current_secrets(
    keys: &EncryptionKeys,
    login: &SavedLogin,
) -> AppResult<()> {
    if login.secret_context_version != Some(3) {
        return Err(AppError::Conflict(
            "Saved login requires contextual migration".into(),
        ));
    }
    for (field, ciphertext) in [
        ("username_encrypted", Some(&login.username_encrypted)),
        ("password_encrypted", login.password_encrypted.as_ref()),
        (
            "totp_secret_encrypted",
            login.totp_secret_encrypted.as_ref(),
        ),
    ] {
        if let Some(ciphertext) = ciphertext {
            keys.authenticate_current_record(
                ciphertext,
                &crate::crypto::aes::RecordContext::new(
                    COLLECTION_NAME,
                    &login.id,
                    &login.user_id,
                    &[field],
                )?,
            )
            .await?;
            drop(decrypt_field(keys, login, field, ciphertext).await?);
        }
    }
    Ok(())
}

pub async fn materialize(
    keys: &EncryptionKeys,
    login: &SavedLogin,
    field: &str,
    time: u64,
) -> AppResult<Zeroizing<String>> {
    let ciphertext = match field {
        "username" => &login.username_encrypted,
        "password" => login.password_encrypted.as_ref().ok_or_else(invalid)?,
        "one_time_code" => login.totp_secret_encrypted.as_ref().ok_or_else(invalid)?,
        _ => return Err(invalid()),
    };
    let storage_field = match field {
        "username" => "username_encrypted",
        "password" => "password_encrypted",
        _ => "totp_secret_encrypted",
    };
    let bytes = decrypt_field(keys, login, storage_field, ciphertext).await?;
    let value = std::str::from_utf8(&bytes)
        .map_err(|_| AppError::Internal("Saved login encoding unavailable".into()))?;
    if field == "one_time_code" {
        one_time_code(value, time)
    } else {
        Ok(Zeroizing::new(value.to_owned()))
    }
}

pub async fn record_use(db: &Database, id: &str) -> AppResult<()> {
    db.collection::<SavedLogin>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":id},
            doc! {"$set":{"last_used_at":bson::DateTime::now()}},
        )
        .await?;
    Ok(())
}

pub async fn available(db: &Database, actor: &str) -> AppResult<Vec<SavedLogin>> {
    let owners = super::machine_service::usable_owners(db, actor).await?;
    Ok(db
        .collection::<SavedLogin>(COLLECTION_NAME)
        .find(doc! {"user_id":{"$in":owners}})
        .sort(doc! {"label":1,"_id":1})
        .limit(500)
        .await?
        .try_collect()
        .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn input(username: &str) -> Input {
        Input {
            label: "Context fixture".into(),
            allowed_origins: vec!["https://example.com".into()],
            username: Zeroizing::new(username.into()),
            password: Some(Zeroizing::new("distinctive-password".into())),
            totp_secret: Some(Zeroizing::new("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ".into())),
            confirm_each_sign_in: true,
        }
    }

    #[tokio::test]
    async fn contextual_login_rejects_row_owner_field_swaps_and_authenticated_invalid_values() {
        let db = crate::test_utils::connect_transaction_test_database("saved_login_context").await;
        let keys = crate::test_utils::test_encryption_keys();
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let login = put(
            &db,
            &keys,
            &owner,
            &owner,
            None,
            input("distinctive-username"),
        )
        .await
        .unwrap();
        assert_eq!(login.secret_context_version, Some(3));
        assert_eq!(
            materialize(&keys, &login, "username", 59)
                .await
                .unwrap()
                .as_str(),
            "distinctive-username"
        );
        assert_eq!(
            materialize(&keys, &login, "one_time_code", 59)
                .await
                .unwrap()
                .as_str(),
            "287082"
        );
        verify_current_secrets(&keys, &login).await.unwrap();
        let mut swapped = login.clone();
        swapped.id = uuid::Uuid::new_v4().to_string();
        assert!(materialize(&keys, &swapped, "username", 59).await.is_err());
        swapped = login.clone();
        swapped.user_id = "other-owner".into();
        assert!(materialize(&keys, &swapped, "username", 59).await.is_err());
        swapped = login.clone();
        swapped.username_encrypted = login.password_encrypted.clone().unwrap();
        assert!(materialize(&keys, &swapped, "username", 59).await.is_err());
        for invalid in [b"".as_slice(), &[0xff], &vec![b'a'; 1025]] {
            let mut malformed = login.clone();
            malformed.username_encrypted =
                encrypt_field(&keys, &login.id, &owner, "username_encrypted", invalid)
                    .await
                    .unwrap();
            assert!(verify_current_secrets(&keys, &malformed).await.is_err());
            assert!(
                migrate_secret_snapshot(&db, &keys, &bson::to_document(&malformed).unwrap())
                    .await
                    .is_err()
            );
        }
        let mut malformed = login.clone();
        malformed.totp_secret_encrypted = Some(
            encrypt_field(
                &keys,
                &login.id,
                &owner,
                "totp_secret_encrypted",
                b"invalid-base32!",
            )
            .await
            .unwrap(),
        );
        assert!(verify_current_secrets(&keys, &malformed).await.is_err());
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn staged_writer_legacy_migration_and_stale_snapshot_preserve_successor() {
        let db =
            crate::test_utils::connect_transaction_test_database("saved_login_migration").await;
        let mut keys = crate::test_utils::test_encryption_keys();
        keys.set_contextual_record_writes(false);
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let legacy = put(&db, &keys, &owner, &owner, None, input("legacy-username"))
            .await
            .unwrap();
        assert_eq!(legacy.secret_context_version, None);
        assert_eq!(
            materialize(&keys, &legacy, "username", 0)
                .await
                .unwrap()
                .as_str(),
            "legacy-username"
        );
        assert!(
            migrate_secret_snapshot(&db, &keys, &bson::to_document(&legacy).unwrap())
                .await
                .is_err()
        );
        keys.set_contextual_record_writes(true);
        assert!(
            migrate_secret_snapshot(&db, &keys, &bson::to_document(&legacy).unwrap())
                .await
                .unwrap()
        );
        let migrated = get(&db, &owner, &legacy.id).await.unwrap();
        verify_current_secrets(&keys, &migrated).await.unwrap();
        assert_eq!(
            migrated.created_at.timestamp_millis(),
            legacy.created_at.timestamp_millis()
        );
        assert_eq!(
            migrated.updated_at.timestamp_millis(),
            legacy.updated_at.timestamp_millis()
        );
        assert_eq!(migrated.allowed_origins, legacy.allowed_origins);
        keys.set_allow_legacy_record_reads(false);
        assert!(materialize(&keys, &legacy, "username", 59).await.is_err());
        assert_eq!(
            materialize(&keys, &migrated, "username", 59)
                .await
                .unwrap()
                .as_str(),
            "legacy-username"
        );
        let successor = put(
            &db,
            &keys,
            &owner,
            &owner,
            Some(&migrated.id),
            input("successor-username"),
        )
        .await
        .unwrap();
        assert!(
            !migrate_secret_snapshot(&db, &keys, &bson::to_document(&migrated).unwrap())
                .await
                .unwrap()
        );
        let live = get(&db, &owner, &migrated.id).await.unwrap();
        assert_eq!(live.username_encrypted, successor.username_encrypted);
        assert_eq!(
            materialize(&keys, &live, "username", 59)
                .await
                .unwrap()
                .as_str(),
            "successor-username"
        );
        // Current-format authentication is terminal, including a mutable downgrade marker.
        let mut corrupted = live.clone();
        *corrupted.username_encrypted.last_mut().unwrap() ^= 1;
        assert!(
            materialize(&keys, &corrupted, "username", 59)
                .await
                .is_err()
        );
        corrupted.secret_context_version = None;
        assert!(
            materialize(&keys, &corrupted, "username", 59)
                .await
                .is_err()
        );
        db.drop().await.unwrap();
    }
    #[tokio::test]
    async fn legacy_array_fields_support_raw_snapshot_migration_and_explicit_replacement() {
        let db = crate::test_utils::connect_transaction_test_database("saved_login_arrays").await;
        let mut keys = crate::test_utils::test_encryption_keys();
        keys.set_contextual_record_writes(false);
        let owner = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        for migrate in [false, true] {
            let legacy = put(&db, &keys, &owner, &owner, None, input("array-username"))
                .await
                .unwrap();
            let mut source = db
                .collection::<bson::Document>(COLLECTION_NAME)
                .find_one(doc! {"_id":&legacy.id})
                .await
                .unwrap()
                .unwrap();
            source.remove("secret_context_version");
            for field in [
                "username_encrypted",
                "password_encrypted",
                "totp_secret_encrypted",
            ] {
                let bytes = source.get_binary_generic(field).unwrap().clone();
                source.insert(
                    field,
                    bytes
                        .into_iter()
                        .map(|b| bson::Bson::Int32(b.into()))
                        .collect::<Vec<_>>(),
                );
            }
            db.collection::<bson::Document>(COLLECTION_NAME)
                .replace_one(doc! {"_id":&legacy.id}, &source)
                .await
                .unwrap();
            keys.set_contextual_record_writes(true);
            if migrate {
                assert!(migrate_secret_snapshot(&db, &keys, &source).await.unwrap());
                assert!(!migrate_secret_snapshot(&db, &keys, &source).await.unwrap());
                let live = get(&db, &owner, &legacy.id).await.unwrap();
                verify_current_secrets(&keys, &live).await.unwrap();
                assert_eq!(
                    materialize(&keys, &live, "username", 59)
                        .await
                        .unwrap()
                        .as_str(),
                    "array-username"
                );
            } else {
                // Authorized replacement also compares the exact historical
                // representation rather than reconstructing Binary from it.
                let replacement = put(
                    &db,
                    &keys,
                    &owner,
                    &owner,
                    Some(&legacy.id),
                    input("replacement-username"),
                )
                .await
                .unwrap();
                verify_current_secrets(&keys, &replacement).await.unwrap();
                assert_eq!(
                    materialize(&keys, &replacement, "username", 59)
                        .await
                        .unwrap()
                        .as_str(),
                    "replacement-username"
                );
            }
            keys.set_contextual_record_writes(false);
        }
        db.drop().await.unwrap();
    }

    #[test]
    fn exact_https_origins_only_and_debug_redacts_all_values() {
        let mut input = Input {
            label: "Test".into(),
            allowed_origins: vec!["https://example.com".into()],
            username: Zeroizing::new("synthetic-username".into()),
            password: Some(Zeroizing::new("synthetic-password".into())),
            totp_secret: None,
            confirm_each_sign_in: false,
        };
        assert!(validate(&input).is_ok());
        assert!(!format!("{input:?}").contains("synthetic"));
        for origin in [
            "http://example.com",
            "https://example.com/path",
            "https://example.com/",
            "https://a@example.com",
            "https://example.com?x=1",
            "https://example.com#f",
            "https://*.example.com",
        ] {
            input.allowed_origins = vec![origin.into()];
            assert!(validate(&input).is_err(), "{origin}");
        }
    }
    #[test]
    fn rfc6238_vector_and_uri_parameters() {
        let secret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
        assert_eq!(one_time_code(secret, 59).unwrap().as_str(), "287082");
        let uri = format!("otpauth://totp/test?secret={secret}&algorithm=SHA1&digits=8&period=30");
        assert_eq!(one_time_code(&uri, 59).unwrap().as_str(), "94287082");
    }
}

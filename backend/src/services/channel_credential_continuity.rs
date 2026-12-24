//! A retained pin identifies one credential generation. Its authentication covers
//! the exact producer envelopes while the pin's dependencies survive a rewrap.
use crate::crypto::hmac_keys::HmacKeyInit;
use crate::{
    errors::{AppError, AppResult},
    models::channel_bot::{ChannelBot, CredentialContinuity, RetainedCredentialPin},
};
use bson::{Bson, Document, doc};
use hmac::{Hmac, Mac};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) const TOKEN: &str = "bot_token_encrypted";
pub(super) const APP: &str = "app_secret_encrypted";
pub(super) const VERIFIED: [&str; 4] = [
    TOKEN,
    APP,
    "lark_verification_token_encrypted",
    "lark_encrypt_key_encrypted",
];
const FIELDS: [&str; 6] = [
    TOKEN,
    APP,
    VERIFIED[2],
    VERIFIED[3],
    "registration_pin_encrypted",
    "webhook_secret_encrypted",
];

fn invalid() -> AppError {
    AppError::Conflict("Bot credentials or verification changed. Run verification again.".into())
}

fn digest(material: &impl Serialize) -> AppResult<String> {
    Ok(hex::encode(Sha256::digest(
        serde_json::to_vec(material).map_err(|_| invalid())?,
    )))
}

fn authentication(bot: &ChannelBot, evidence: &CredentialContinuity) -> AppResult<Hmac<Sha256>> {
    let version = if evidence.shared_producers.is_empty() {
        1
    } else {
        2
    };
    if evidence.version != version || evidence.generations.len() != FIELDS.len() {
        return Err(invalid());
    }
    let mut fields = Vec::new();
    for field in FIELDS {
        let generation = evidence.generations.get(field).ok_or_else(invalid)?;
        let bytes = super::channel_registration::stored_secret(bot, field)?;
        fields.push((
            field,
            generation,
            bot.secret_context_versions.get(field),
            bytes.map(Sha256::digest).map(hex::encode),
        ));
    }
    let material = serde_json::to_vec(&(
        1,
        "channel_bots",
        &bot.id,
        &bot.user_id,
        bot.ownership_version,
        fields,
        &evidence.pins,
    ))
    .map_err(|_| invalid())?;
    if evidence.version == 2 {
        let mut mac = continuity_mac(b"nyxid-channel-credential-continuity:v2", &material)?;
        mac.update(&serde_json::to_vec(&evidence.shared_producers).map_err(|_| invalid())?);
        return Ok(mac);
    }
    continuity_mac(b"nyxid-channel-credential-continuity:v1", &material)
}

pub(super) fn continuity_mac(domain: &[u8], material: &[u8]) -> AppResult<Hmac<Sha256>> {
    let key = super::audit_service::audit_chain_hmac_key().ok_or_else(invalid)?;
    let mut derive = Hmac::<Sha256>::new_from_slice(key).map_err(|_| invalid())?;
    derive.update(domain);
    let subkey = zeroize::Zeroizing::new(<[u8; 32]>::from(derive.finalize().into_bytes()));
    let mut mac = Hmac::<Sha256>::new_from_slice(subkey.as_slice()).map_err(|_| invalid())?;
    mac.update(material);
    Ok(mac)
}

pub(super) fn verified(bot: &ChannelBot) -> AppResult<Option<&CredentialContinuity>> {
    let Some(evidence) = &bot.credential_continuity else {
        return Ok(None);
    };
    let tag = hex::decode(&evidence.authentication).map_err(|_| invalid())?;
    authentication(bot, evidence)?
        .verify_slice(&tag)
        .map_err(|_| invalid())?;
    Ok(Some(evidence))
}

pub(super) fn dependencies(
    bot: &ChannelBot,
    purpose: &str,
    fields: &[&str],
    other: &impl Serialize,
    evidence: &CredentialContinuity,
) -> AppResult<String> {
    let gens = fields
        .iter()
        .map(|f| evidence.generations.get(*f).ok_or_else(invalid))
        .collect::<AppResult<Vec<_>>>()?;
    digest(&(
        "nyxid-channel-credential-generation:v1",
        purpose,
        &bot.id,
        &bot.user_id,
        bot.ownership_version,
        &bot.platform,
        &bot.platform_bot_id,
        gens,
        other,
    ))
}

pub(super) fn select(
    evidence: &CredentialContinuity,
    purpose: &str,
    dependencies: String,
) -> String {
    evidence
        .pins
        .get(purpose)
        .filter(|pin| pin.dependencies == dependencies)
        .map(|pin| pin.value.clone())
        .unwrap_or(dependencies)
}

/// A token can live outside this record or have been retired by the Meta worker.
/// A live managed token and every context-marked token must still authenticate.
pub(super) fn has_empty_token(bot: &ChannelBot) -> bool {
    bot.bot_token_encrypted.is_empty()
        && !bot.secret_context_versions.contains_key(TOKEN)
        && (matches!(
            bot.credential_source.as_str(),
            "connection" | "telegram_manager"
        ) || (super::channel_adapters::meta::is_meta(&bot.platform)
            && bot.meta_binding.as_ref().is_some_and(|binding| {
                binding.provider_revoked || (!bot.is_active && binding.subscription == "removed")
            })))
}

pub(super) fn field_pin(bot: &ChannelBot, field: &str) -> AppResult<String> {
    let bytes = super::channel_registration::stored_secret(bot, field)?.ok_or_else(invalid)?;
    if let Some(evidence) = verified(bot)? {
        return Ok(select(
            evidence,
            field,
            dependencies(bot, field, &[field], &(), evidence)?,
        ));
    }
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub(super) fn physical_filter(bot: &ChannelBot) -> AppResult<Document> {
    let mut filter = doc! {"credential_continuity":bson::to_bson(&bot.credential_continuity).map_err(|_|invalid())?,
    "ownership_version":if bot.ownership_version==0 { Bson::Document(doc!{"$in":[0_i64,Bson::Null]}) } else {bot.ownership_version.into()}};
    for field in FIELDS {
        if bot.credential_continuity.is_some() {
            filter.insert(
                field,
                super::channel_registration::stored_secret(bot, field)?.map(|bytes| bson::Binary {
                    subtype: bson::spec::BinarySubtype::Generic,
                    bytes: bytes.to_vec(),
                }),
            );
        }
        filter.insert(
            format!("secret_context_versions.{field}"),
            bot.secret_context_versions
                .get(field)
                .map(|n| i32::from(*n)),
        );
    }
    Ok(filter)
}

fn sign(bot: &ChannelBot, evidence: &mut CredentialContinuity) -> AppResult<()> {
    evidence.authentication = hex::encode(authentication(bot, evidence)?.finalize().into_bytes());
    Ok(())
}

fn fresh() -> CredentialContinuity {
    CredentialContinuity {
        version: 1,
        generations: FIELDS
            .iter()
            .map(|name| (name.to_string(), uuid::Uuid::new_v4().to_string()))
            .collect(),
        pins: BTreeMap::new(),
        shared_producers: BTreeMap::new(),
        authentication: String::new(),
    }
}

pub(super) fn initialize(bot: &mut ChannelBot) -> AppResult<()> {
    let mut evidence = fresh();
    sign(bot, &mut evidence)?;
    bot.credential_continuity = Some(evidence);
    Ok(())
}

/// One prepared raw-record mutation. Both ordinary writers and Meta's
/// authorized transactions use this exact BSON predicate and source fence.
struct CredentialUpdate {
    filter: Document,
    update: Document,
    snapshot: Option<super::platform_entry_credentials::EntryCredentialSnapshot>,
}

#[allow(clippy::too_many_arguments)]
async fn prepare_update(
    db: &mongodb::Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    adapter: &dyn super::channel_platform::PlatformAdapter,
    bot: &ChannelBot,
    mut filter: Document,
    mut set: Document,
    mut unset: Document,
    tx: Option<&mut mongodb::ClientSession>,
) -> AppResult<Option<CredentialUpdate>> {
    let rows = db.collection::<Document>(crate::models::channel_bot::COLLECTION_NAME);
    let touches_secret = FIELDS
        .iter()
        .any(|field| set.contains_key(*field) || unset.contains_key(*field));
    let mut snapshot = None;
    if touches_secret {
        filter.extend(physical_filter(bot)?);
        // Read the actual representation (Binary or the legacy byte array).
        // Never compare a reserialized model to the stored BSON envelope.
        for field in FIELDS {
            filter.remove(field);
        }
        let query = rows.find_one(filter.clone());
        let raw = if let Some(tx) = tx {
            query.session(tx).await?
        } else {
            query.await?
        };
        let Some(raw) = raw else { return Ok(None) };
        let current = super::channel_bot_record::decode(&raw)?;
        if bson::to_document(&current).map_err(|_| invalid())?
            != bson::to_document(bot).map_err(|_| invalid())?
        {
            return Ok(None);
        }
        filter = super::record_storage::exact_document_predicate(&raw);
        // Secret null clears a column. Version markers are authored once as a
        // whole map below, avoiding overlapping parent/dotted Mongo updates.
        for field in FIELDS {
            if matches!(set.get(field), Some(Bson::Null)) {
                set.remove(field);
                unset.insert(field, "");
            }
            set.remove(format!("secret_context_versions.{field}"));
            unset.remove(format!("secret_context_versions.{field}"));
        }
        let evidence = match verified(bot)? {
            Some(previous) => Some(previous.clone()),
            None if keys.contextual_record_writes() || !bot.secret_context_versions.is_empty() => {
                let entry = super::platform_entry_credentials::EntryCredentialSnapshot::load(
                    db, adapter, bot,
                )
                .await?;
                let evidence = capture(&entry, None)?;
                snapshot = Some(entry);
                Some(evidence)
            }
            None => None,
        };
        if let Some(evidence) = evidence {
            replacement(keys, bot, evidence, &mut set, &mut unset)?;
        }
    }
    let mut update = doc! {"$set":set};
    if !unset.is_empty() {
        update.insert("$unset", unset);
    }
    Ok(Some(CredentialUpdate {
        filter,
        update,
        snapshot,
    }))
}

impl CredentialUpdate {
    async fn apply(
        &self,
        db: &mongodb::Database,
        tx: &mut mongodb::ClientSession,
    ) -> AppResult<bool> {
        let changed = db
            .collection::<Document>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(self.filter.clone(), self.update.clone())
            .session(&mut *tx)
            .await?
            .matched_count
            == 1;
        if changed
            && let Some(entry) = &self.snapshot
            && !entry.fence_sources_for_rewrap(db, tx).await?
        {
            return Err(invalid());
        }
        Ok(changed)
    }
}

/// Prepared rows remain writable with compatible envelopes after writer rollback.
pub(super) async fn update_credentials(
    db: &mongodb::Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    adapter: &dyn super::channel_platform::PlatformAdapter,
    bot: &ChannelBot,
    filter: Document,
    set: Document,
    unset: Document,
) -> AppResult<bool> {
    let Some(prepared) = prepare_update(db, keys, adapter, bot, filter, set, unset, None).await?
    else {
        return Ok(false);
    };
    if prepared.snapshot.is_some() {
        let db = super::transaction_service::durable_database(db);
        return super::transaction_service::run_db_only(
            &db,
            &(&db, prepared),
            |tx, (db, prepared)| Box::pin(prepared.apply(db, tx)),
        )
        .await;
    }
    Ok(db
        .collection::<Document>(crate::models::channel_bot::COLLECTION_NAME)
        .update_one(prepared.filter, prepared.update)
        .await?
        .matched_count
        == 1)
}

/// Join record preparation, the raw write and shared signer fence to the
/// caller's grant/owner transaction. Provider I/O stays outside its retries.
#[allow(clippy::too_many_arguments)]
pub(super) async fn update_credentials_in_session(
    db: &mongodb::Database,
    tx: &mut mongodb::ClientSession,
    keys: &crate::crypto::aes::EncryptionKeys,
    adapter: &dyn super::channel_platform::PlatformAdapter,
    bot: &ChannelBot,
    filter: Document,
    set: Document,
    unset: Document,
) -> AppResult<bool> {
    let Some(prepared) =
        prepare_update(db, keys, adapter, bot, filter, set, unset, Some(&mut *tx)).await?
    else {
        return Ok(false);
    };
    prepared.apply(db, tx).await
}

fn replacement(
    keys: &crate::crypto::aes::EncryptionKeys,
    bot: &ChannelBot,
    mut evidence: CredentialContinuity,
    set: &mut Document,
    unset: &mut Document,
) -> AppResult<()> {
    let mut versions = bot.secret_context_versions.clone();
    let mut target = bson::to_document(bot).map_err(|_| invalid())?;
    for field in FIELDS {
        if !set.contains_key(field) && !unset.contains_key(field) {
            continue;
        }
        if let Some(value) = set.get(field) {
            target.insert(field, value.clone());
        } else {
            target.remove(field);
        }
        evidence
            .generations
            .insert(field.into(), uuid::Uuid::new_v4().to_string());
        if keys.contextual_record_writes()
            && set.get(field).is_some_and(|value| {
                !(field == TOKEN && matches!(value,Bson::Binary(bytes) if bytes.bytes.is_empty()))
            })
        {
            versions.insert(field.to_owned(), 3);
        } else {
            versions.remove(field);
        }
    }
    let value = bson::to_bson(&versions).map_err(|_| invalid())?;
    target.insert("secret_context_versions", value.clone());
    set.remove("secret_context_versions");
    unset.remove("secret_context_versions");
    if versions.is_empty() {
        unset.insert("secret_context_versions", "");
    } else {
        set.insert("secret_context_versions", value);
    }
    let updated = bson::from_document(target).map_err(|_| invalid())?;
    sign(&updated, &mut evidence)?;
    set.insert(
        "credential_continuity",
        bson::to_bson(&evidence).map_err(|_| invalid())?,
    );
    Ok(())
}

/// Capture the values issued by the current readers before changing their dependencies.
pub(super) fn capture(
    entry: &super::platform_entry_credentials::EntryCredentialSnapshot,
    sources: Option<BTreeMap<String, String>>,
) -> AppResult<CredentialContinuity> {
    let verify = entry.channel_snapshot();
    let bot = verify.bot();
    let mut evidence = match verified(bot)? {
        Some(previous) => previous.clone(),
        None => {
            let mut evidence = fresh();
            for name in [TOKEN, APP] {
                if super::channel_registration::stored_secret(bot, name)?.is_some() {
                    evidence.pins.insert(
                        name.into(),
                        RetainedCredentialPin {
                            dependencies: dependencies(bot, name, &[name], &(), &evidence)?,
                            value: field_pin(bot, name)?,
                        },
                    );
                }
            }
            evidence
        }
    };
    let shared = sources.is_some();
    if let Some(sources) = sources {
        evidence.version = 2;
        evidence.shared_producers = sources;
    }
    if shared || bot.credential_continuity.is_none() {
        let verification = verify.fingerprint()?;
        let native = entry.fingerprint()?;
        let verification_key = verify.pin_name(shared);
        let native_key = entry.pin_name(shared);
        let vd = verify.dependencies(&evidence, verification_key)?;
        let nd = entry.pin_dependencies(&evidence, &verification, native_key)?;
        evidence.pins.insert(
            verification_key.into(),
            RetainedCredentialPin {
                dependencies: vd,
                value: verification,
            },
        );
        evidence.pins.insert(
            native_key.into(),
            RetainedCredentialPin {
                dependencies: nd,
                value: native,
            },
        );
    }
    sign(bot, &mut evidence)?;
    Ok(evidence)
}

/// Publish the captured identities with the rewrapped envelopes under the exact source fence.
pub(super) async fn publish_rewrap(
    db: &mongodb::Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    source: &Document,
    mut set: Document,
) -> AppResult<bool> {
    use super::platform_entry_credentials::EntryCredentialSnapshot;
    if !keys.contextual_record_writes()
        || set.keys().any(|field| {
            field != "secret_context_versions"
                && !super::channel_bot_record::FIELDS.contains(&field.as_str())
        })
    {
        return Err(invalid());
    }
    let bot: ChannelBot = bson::from_document(source.clone()).map_err(|_| invalid())?;
    let cache =
        std::sync::Arc::new(super::provider_token_exchange_service::TokenExchangeCache::new());
    let adapter = super::channel_adapters::resolve_adapter(&bot.platform, &cache)?;
    let entry = EntryCredentialSnapshot::load(db, adapter.as_ref(), &bot).await?;
    let db = super::transaction_service::durable_database(db);
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .await?;
    let result = async {
        let mut target = source.clone();
        target.extend(set.clone());
        let updated: ChannelBot = bson::from_document(target).map_err(|_| invalid())?;
        for &name in super::channel_bot_record::FIELDS {
            if super::channel_bot_record::external_token(&bot, name) && !set.contains_key(name) {
                continue;
            }
            let before = super::channel_registration::open_secret(keys, &bot, name).await?;
            if set.contains_key(name)
                && before != super::channel_registration::open_secret(keys, &updated, name).await?
            {
                return Err(invalid());
            }
        }
        let mut evidence = capture(&entry, None)?;
        sign(&updated, &mut evidence)?;
        set.insert(
            "credential_continuity",
            bson::to_bson(&evidence).map_err(|_| invalid())?,
        );
        let changed = db
            .collection::<Document>(crate::models::channel_bot::COLLECTION_NAME)
            .update_one(
                super::record_storage::exact_document_predicate(source),
                doc! {"$set":set},
            )
            .session(&mut session)
            .await?
            .matched_count
            == 1;
        if changed && !entry.fence_sources_for_rewrap(&db, &mut session).await? {
            return Err(invalid());
        }
        Ok(changed)
    }
    .await;
    super::org_membership_authority::finish(session, result).await
}

pub(super) async fn transfer(
    bot: &ChannelBot,
    destination: &str,
    keys: Option<&crate::crypto::aes::EncryptionKeys>,
) -> AppResult<Document> {
    let mut evidence = verified(bot)?.cloned();
    let keys = keys.ok_or_else(|| {
        AppError::Conflict("Credential encryption is required for this transfer".into())
    })?;
    let mut target = bson::to_document(bot).map_err(|_| invalid())?;
    target.insert("user_id", destination);
    target.insert(
        "ownership_version",
        bot.ownership_version.checked_add(1).ok_or_else(invalid)?,
    );
    let mut set = Document::new();
    let mut versions = Document::new();
    for &name in super::channel_bot_record::FIELDS {
        if let Some(plain) = super::channel_bot_record::plaintext(keys, bot, name).await? {
            let encrypted = crate::crypto::record_field::encrypt(
                keys,
                "channel_bots",
                &bot.id,
                destination,
                name,
                &plain,
            )
            .await?;
            set.insert(
                name,
                bson::Binary {
                    subtype: bson::spec::BinarySubtype::Generic,
                    bytes: encrypted,
                },
            );
            if keys.contextual_record_writes() {
                versions.insert(name, 3);
            }
        }
    }
    // A transfer retires every old generation, including currently absent fields.
    if keys.contextual_record_writes() || evidence.is_some() {
        let mut next = fresh();
        if let Some(previous) = evidence.take() {
            next.version = previous.version;
            next.shared_producers = previous.shared_producers;
        }
        set.insert("secret_context_versions", versions);
        target.extend(set.clone());
        sign(
            &bson::from_document(target).map_err(|_| invalid())?,
            &mut next,
        )?;
        set.insert(
            "credential_continuity",
            bson::to_bson(&next).map_err(|_| invalid())?,
        );
    } else if !bot.secret_context_versions.is_empty() {
        set.insert("secret_context_versions", versions);
    }
    Ok(set)
}

#[cfg(test)]
pub(super) async fn rewrap_fixture(
    db: &mongodb::Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    bot: &ChannelBot,
    fields: &[&str],
) -> ChannelBot {
    crate::test_utils::init_test_audit_chain_hmac_key();
    let coll = crate::models::channel_bot::COLLECTION_NAME;
    let rows = db.collection::<Document>(coll);
    let source = rows.find_one(doc! {"_id":&bot.id}).await.unwrap().unwrap();
    let current = super::channel_bot_record::decode(&source).unwrap();
    let mut fields: Vec<_> = fields
        .iter()
        .copied()
        .filter(|field| !super::channel_bot_record::external_token(&current, field))
        .collect();
    for field in current.secret_context_versions.keys() {
        if !fields.contains(&field.as_str()) {
            fields.push(field.as_str());
        }
    }
    assert!(
        super::record_field_service::migrate_snapshot(
            db,
            keys,
            coll,
            &source,
            &bot.user_id,
            &fields
        )
        .await
        .unwrap()
    );
    super::channel_bot_service::get_bot(db, &bot.id)
        .await
        .unwrap()
}

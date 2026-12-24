use std::collections::{HashMap, HashSet};

use chrono::Utc;
use mongodb::bson::{self, doc};
use mongodb::options::ReturnDocument;
use rand::RngExt;
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::models::invite_code::{COLLECTION_NAME, InviteCode, InviteCodeUsage};
use crate::models::user::COLLECTION_NAME as USERS_COLLECTION;

use crate::services::audit_service::AuditActor;

mod audit;

/// Minimal user projection used to enrich invite code usage entries in admin
/// responses. Built from the `users` collection via a single batch lookup.
#[derive(Clone, Debug)]
pub struct InviteCodeUsageUser {
    pub email: String,
    pub display_name: Option<String>,
}

/// Narrow shape used by [`fetch_usage_users`] when it queries the `users`
/// collection. Deserializing into this instead of the full `User` model means:
///   1. Only `_id`, `email`, and `display_name` come over the wire (combined
///      with the `.projection(...)` call below).
///   2. Sensitive fields like `password_hash` and MFA secrets never get pulled
///      into admin process memory just to render a usage table.
///   3. Schema drift on unrelated `User` fields cannot crash the admin invite
///      code page — the projection is decoupled from the canonical model.
#[derive(Debug, serde::Deserialize)]
struct UserUsageProjection {
    #[serde(rename = "_id")]
    id: String,
    email: String,
    #[serde(default)]
    display_name: Option<String>,
}

/// Result of [`list_invite_codes`] — the codes themselves plus a lookup map
/// from `user_id` to minimal user details for every user referenced by any
/// `usages` entry. Users that have been deleted since the usage was recorded
/// will be absent from the map; callers should treat the mapping as optional.
pub struct InviteCodesWithUsers {
    pub codes: Vec<InviteCode>,
    pub users: HashMap<String, InviteCodeUsageUser>,
}

/// Fixed prefix used for all generated codes so admins can visually
/// distinguish an invite code from other credentials in logs / UI.
pub const CODE_PREFIX: &str = "NYX-";

/// Length (in characters) of the random suffix appended after `CODE_PREFIX`.
const CODE_SUFFIX_LEN: usize = 8;

/// Character set used to generate the random suffix. Excludes lowercase and
/// ambiguous characters to keep codes readable when shared verbally.
const CODE_CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Number of attempts when retrying `insert_one` on a unique-index collision.
/// 36^8 ≈ 2.8 trillion combinations so in practice the first attempt always
/// succeeds; the retry loop guards against the pathological case of repeated
/// collisions rather than leaking a raw DB error to the admin.
const CODE_INSERT_MAX_ATTEMPTS: usize = 5;

/// Generate a code like "NYX-XXXXXXXX" (8 random alphanumeric uppercase chars).
pub fn generate_code() -> String {
    let mut rng = crate::crypto::os_rng();
    let suffix: String = (0..CODE_SUFFIX_LEN)
        .map(|_| {
            let idx = rng.random_range(0..CODE_CHARSET.len());
            CODE_CHARSET[idx] as char
        })
        .collect();
    format!("{CODE_PREFIX}{suffix}")
}

/// Normalize an invite code to its canonical storage form.
///
/// Codes are stored uppercased and trimmed so that user input is matched
/// regardless of whitespace or casing. This pairs with the frontend's
/// uppercase-on-type behavior and the `nyxid` CLI's normalization.
pub fn normalize_code(input: &str) -> String {
    input.trim().to_uppercase()
}

/// Normalize an email to its canonical form for per-identity deduplication.
///
/// Trims surrounding whitespace and lowercases, matching the storage
/// convention used everywhere else in the auth layer.
pub fn normalize_email(input: &str) -> String {
    input.trim().to_lowercase()
}

/// Return true if the given MongoDB error represents a unique-index violation.
fn is_duplicate_key_error(e: &mongodb::error::Error) -> bool {
    matches!(
        e.kind.as_ref(),
        mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(we))
            if we.code == 11000
    )
}

/// Create a new invite code.
///
/// Retries on unique-index collision (extremely unlikely in practice but
/// possible in principle, and we never want to surface a raw DB error to the
/// admin for this branch).
pub async fn create_invite_code_as(
    db: &mongodb::Database,
    created_by: &str,
    max_uses: i32,
    note: Option<&str>,
    actor: &AuditActor,
) -> AppResult<InviteCode> {
    for attempt in 0..CODE_INSERT_MAX_ATTEMPTS {
        let now = Utc::now();
        let invite = InviteCode {
            id: Uuid::new_v4().to_string(),
            code: generate_code(),
            max_uses,
            used_count: 0,
            created_by: created_by.to_string(),
            note: note.map(String::from),
            is_active: true,
            created_at: now,
            updated_at: now,
            usages: Vec::new(),
            reservations: Vec::new(),
        };

        match audit::create(db, &invite, actor).await {
            Ok(_) => return Ok(invite),
            Err(AppError::DatabaseError(e)) if is_duplicate_key_error(&e) => {
                tracing::warn!(
                    attempt = attempt + 1,
                    "Invite code generation collision, retrying"
                );
                continue;
            }
            Err(e) => return Err(e),
        }
    }

    Err(AppError::Internal(
        "Failed to generate unique invite code after retries".to_string(),
    ))
}

/// Five minutes covers password hashing and the local signup writes. Social
/// provider I/O finishes before reservation. Expiry makes an abandoned slot
/// reclaimable by the next attempt; no background task is needed for capacity.
const RESERVATION_TTL_MS: i64 = 5 * 60 * 1_000;

/// Opaque authority for one signup, distinct from the invite's identity.
#[derive(Clone, Debug)]
pub struct InviteReservation {
    pub invite_code_id: String,
    reservation_id: String,
}

fn reservations_expiring(expired: bool) -> bson::Document {
    let comparison = if expired { "$lte" } else { "$gt" };
    doc! {"$filter": {
        "input": {"$ifNull": ["$reservations", []]}, "as": "r",
        "cond": {comparison: ["$$r.expires_at", "$$NOW"]},
    }}
}

fn used_after_reclaim() -> bson::Document {
    // Legacy increments are never inferred from usages or refunded. Only a
    // pending reservation created by this protocol can return its own slot.
    doc! {"$subtract": ["$used_count", {"$size": reservations_expiring(true)}]}
}

pub(super) async fn reserve_invite_id(
    db: &mongodb::Database,
    invite_id: &str,
    email: &str,
) -> AppResult<InviteReservation> {
    reserve_matching_invite(db, doc! {"_id": invite_id}, email).await
}

/// Atomically reclaim expired reservations and reserve one available slot.
/// The happy path remains one command. Server time decides expiry; old usages
/// and unowned legacy increments are treated as committed capacity.
pub async fn reserve_invite_code(
    db: &mongodb::Database,
    code: &str,
    email: &str,
) -> AppResult<InviteReservation> {
    reserve_matching_invite(db, doc! {"code": normalize_code(code)}, email).await
}

async fn reserve_matching_invite(
    db: &mongodb::Database,
    selector: bson::Document,
    email: &str,
) -> AppResult<InviteReservation> {
    let normalized_email = normalize_email(email);
    let reservation_id = Uuid::new_v4().to_string();
    let live = reservations_expiring(false);
    let collection = db.collection::<InviteCode>(COLLECTION_NAME);
    let mut filter = selector.clone();
    filter.extend(doc! {
        "is_active": true,
        "usages.email": {"$ne": &normalized_email},
        "$expr": {"$and": [
            {"$lt": [used_after_reclaim(), "$max_uses"]},
            {"$not": [{"$in": [
                {"$literal": &normalized_email},
                {"$map": {"input": &live, "as": "r", "in": "$$r.email"}},
            ]}]},
        ]},
    });
    let result = collection
        .find_one_and_update(
            filter,
            vec![doc! {"$set": {
                "used_count": {"$add": [used_after_reclaim(), 1]},
                "reservations": {"$concatArrays": [live, [{
                    "id": {"$literal": &reservation_id},
                    "email": {"$literal": &normalized_email},
                    "expires_at": {"$add": ["$$NOW", RESERVATION_TTL_MS]},
                }]]},
                "updated_at": "$$NOW",
            }}],
        )
        .return_document(ReturnDocument::After)
        .await?;
    if let Some(invite) = result {
        return Ok(InviteReservation {
            invite_code_id: invite.id,
            reservation_id,
        });
    }

    // Diagnose from the same server-clock projection, without changing a row
    // on a rejected request. Preserve deactivated/email/exhausted precedence.
    use futures::TryStreamExt;
    let diagnostic = collection.aggregate([
        doc! {"$match": selector},
        doc! {"$set": {"used_count": used_after_reclaim(), "reservations": reservations_expiring(false)}},
    ]).await?.try_next().await?;
    let invite: Option<InviteCode> = diagnostic
        .map(bson::from_document)
        .transpose()
        .map_err(|_| AppError::Internal("Invite code could not be read".into()))?;
    match invite {
        None => Err(AppError::InviteCodeInvalid),
        Some(invite) if !invite.is_active => Err(AppError::InviteCodeDeactivated),
        Some(invite)
            if invite
                .usages
                .iter()
                .any(|u| u.email.as_deref() == Some(normalized_email.as_str()))
                || invite
                    .reservations
                    .iter()
                    .any(|r| r.email == normalized_email) =>
        {
            Err(AppError::InviteCodeAlreadyRedeemed)
        }
        Some(invite) if invite.used_count >= invite.max_uses => Err(AppError::InviteCodeExhausted),
        Some(_) => Err(AppError::InviteCodeInvalid),
    }
}

/// Account insertion and redemption have one commit point. A reservation past
/// expiry may still commit until reclaimed: both paths write the invite, so
/// only one can remove the exact pending identity. Later releases are no-ops.
pub(super) async fn commit_signup(
    db: &mongodb::Database,
    reservation: &InviteReservation,
    user: &crate::models::user::User,
) -> AppResult<()> {
    let context = (db, reservation, user);
    super::transaction_service::run_db_only(db, &context, |session, &(db, reservation, user)| {
        Box::pin(commit_signup_in_session(db, session, reservation, user))
    })
    .await
}

async fn commit_signup_in_session(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    reservation: &InviteReservation,
    user: &crate::models::user::User,
) -> AppResult<()> {
    let email = normalize_email(&user.email);
    let usage = InviteCodeUsage {
        user_id: user.id.clone(),
        used_at: Utc::now(),
        email: Some(email.clone()),
    };
    let usage = bson::to_bson(&usage)
        .map_err(|_| AppError::Internal("Invite usage could not be serialized".into()))?;
    let result = db
        .collection::<InviteCode>(COLLECTION_NAME)
        .update_one(
            doc! {"_id": &reservation.invite_code_id,
            "reservations": {"$elemMatch": {"id": &reservation.reservation_id, "email": &email}},
            "usages.email": {"$ne": &email}},
            doc! {"$pull": {"reservations": {"id": &reservation.reservation_id}},
            "$push": {"usages": usage}, "$currentDate": {"updated_at": true}},
        )
        .session(&mut *session)
        .await?;
    if result.matched_count != 1 {
        return Err(AppError::InviteCodeInvalid);
    }
    db.collection::<crate::models::user::User>(USERS_COLLECTION)
        .insert_one(user)
        .session(&mut *session)
        .await?;
    super::billing::wallet_setup::record_signup(db, user, session).await?;
    Ok(())
}

/// Minimal projection of an invite code used by the telemetry layer to
/// enrich `invite.code_redeemed` events with the inviter user_id and
/// time-to-redemption. Best-effort: emit sites must tolerate `None`,
/// since invite codes may be deleted between reservation and the
/// telemetry queue draining.
#[derive(Clone, Debug)]
pub struct InviteCodeTelemetryMeta {
    pub created_by: String,
    pub created_at: chrono::DateTime<Utc>,
}

/// Best-effort lookup of the `(created_by, created_at)` pair for the
/// given invite code id, returning `None` on any miss or DB error.
/// Used only by the telemetry layer — never on the hot reservation
/// path — so swallowing errors does not affect correctness of the
/// signup flow.
pub async fn fetch_telemetry_meta(
    db: &mongodb::Database,
    invite_code_id: &str,
) -> Option<InviteCodeTelemetryMeta> {
    match db
        .collection::<InviteCode>(COLLECTION_NAME)
        .find_one(doc! { "_id": invite_code_id })
        .await
    {
        Ok(Some(invite)) => Some(InviteCodeTelemetryMeta {
            created_by: invite.created_by,
            created_at: invite.created_at,
        }),
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(
                error = %e,
                invite_code_id = %invite_code_id,
                "Failed to fetch invite code telemetry metadata"
            );
            None
        }
    }
}

/// Release only this pending signup. Safe to repeat, including after a commit,
/// lazy reclaim, or an uncertain transaction outcome. Failure leaves the durable
/// reservation available for expiry-based reclaim on the next signup attempt.
pub async fn release_reservation(db: &mongodb::Database, reservation: &InviteReservation) {
    if let Err(error) = db.collection::<InviteCode>(COLLECTION_NAME).update_one(
        doc! {"_id": &reservation.invite_code_id, "reservations.id": &reservation.reservation_id},
        doc! {"$inc": {"used_count": -1},
            "$pull": {"reservations": {"id": &reservation.reservation_id}},
            "$currentDate": {"updated_at": true}},
    ).await {
        tracing::error!(
            error_code = AppError::DatabaseError(error).error_code(),
            invite_code_id = %reservation.invite_code_id,
            "Failed to release invite code reservation; expiry will reclaim it"
        );
    }
}

/// Batch-fetch minimal user details for every user referenced by any code in
/// the input slice. Collects both the `usages[n].user_id` redemption set AND
/// `created_by` admin ids into a single `$in` query over the `users`
/// collection — one round-trip, de-duplicated via HashSet (cheap when an admin
/// both creates and redeems the same code). Users deleted since they appeared
/// in an invite code simply won't appear in the returned map — callers must
/// treat the mapping as best-effort for both redemption and creator resolution.
///
/// Uses an explicit projection + a tight [`UserUsageProjection`] struct so the
/// admin invite-code path never pulls password hashes or other sensitive User
/// fields into memory and is insulated from unrelated `User` schema drift.
pub async fn fetch_usage_users(
    db: &mongodb::Database,
    codes: &[InviteCode],
) -> AppResult<HashMap<String, InviteCodeUsageUser>> {
    use futures::TryStreamExt;

    let user_ids: HashSet<String> = codes
        .iter()
        .flat_map(|ic| {
            ic.usages
                .iter()
                .map(|u| u.user_id.clone())
                .chain(std::iter::once(ic.created_by.clone()))
        })
        .collect();

    if user_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let user_ids_vec: Vec<String> = user_ids.into_iter().collect();
    let cursor = db
        .collection::<UserUsageProjection>(USERS_COLLECTION)
        .find(doc! { "_id": { "$in": &user_ids_vec } })
        .projection(doc! { "_id": 1, "email": 1, "display_name": 1 })
        .await?;

    let fetched: Vec<UserUsageProjection> = cursor.try_collect().await?;
    Ok(fetched
        .into_iter()
        .map(|u| {
            (
                u.id,
                InviteCodeUsageUser {
                    email: u.email,
                    display_name: u.display_name,
                },
            )
        })
        .collect())
}

/// Read-only capacity at MongoDB's statement time. Pending identities/emails
/// stay out of the admin read result; the stored aggregate is unchanged.
fn admin_projection() -> bson::Document {
    doc! {
        "_id": 1,
        "code": 1,
        "max_uses": 1,
        "used_count": used_after_reclaim(),
        "created_by": 1,
        "note": 1,
        "is_active": 1,
        "created_at": 1,
        "updated_at": 1,
        "usages": 1,
    }
}

/// List all invite codes (admin) together with a lookup map of the users
/// referenced by any `usages` entry. See [`fetch_usage_users`] for the user
/// resolution strategy.
pub async fn list_invite_codes(db: &mongodb::Database) -> AppResult<InviteCodesWithUsers> {
    use futures::TryStreamExt;

    let cursor = db
        .collection::<InviteCode>(COLLECTION_NAME)
        .aggregate([
            doc! { "$sort": { "created_at": -1 } },
            doc! { "$project": admin_projection() },
        ])
        .with_type::<InviteCode>()
        .await?;

    let codes: Vec<InviteCode> = cursor.try_collect().await?;
    let users = fetch_usage_users(db, &codes).await?;

    Ok(InviteCodesWithUsers { codes, users })
}

/// Update the freeform `note` on an invite code.
///
/// The `note` argument is authoritative — whatever the caller passes becomes
/// the new value. `Some("text")` sets the note to that text; `Some("")` and
/// `None` both clear it (stored as `null` on the document). Returns the
/// freshly-updated `InviteCode` so the handler can render it back to the
/// admin without an extra read.
pub async fn update_invite_code_note_as(
    db: &mongodb::Database,
    id: &str,
    note: Option<String>,
    actor: &AuditActor,
) -> AppResult<InviteCode> {
    let now = bson::DateTime::from_chrono(Utc::now());

    let note_bson = match note.as_deref() {
        Some("") | None => bson::Bson::Null,
        Some(text) => bson::Bson::String(text.to_string()),
    };

    audit::update(
        db,
        id,
        doc! {"$set":{"note":note_bson,"updated_at":now}},
        actor,
    )
    .await
}

/// Deactivate an invite code by ID.
pub async fn deactivate_invite_code_as(
    db: &mongodb::Database,
    id: &str,
    actor: &AuditActor,
) -> AppResult<()> {
    let now = bson::DateTime::from_chrono(Utc::now());

    audit::deactivate(
        db,
        id,
        doc! {"$set":{"is_active":false,"updated_at":now}},
        actor,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn generate_code_has_expected_format() {
        for _ in 0..100 {
            let code = generate_code();
            assert!(code.starts_with(CODE_PREFIX));
            let suffix = &code[CODE_PREFIX.len()..];
            assert_eq!(suffix.len(), CODE_SUFFIX_LEN);
            assert!(
                suffix.chars().all(|c| CODE_CHARSET.contains(&(c as u8))),
                "suffix contained invalid character: {suffix}"
            );
        }
    }

    #[test]
    fn generate_code_is_sufficiently_random() {
        // With 36^8 combinations, 1000 samples should all be unique in practice.
        let mut seen = HashSet::new();
        for _ in 0..1000 {
            let code = generate_code();
            assert!(
                seen.insert(code.clone()),
                "duplicate code generated within 1000 samples: {code}"
            );
        }
    }

    #[test]
    fn normalize_code_uppercases_and_trims() {
        assert_eq!(normalize_code("nyx-abc123"), "NYX-ABC123");
        assert_eq!(normalize_code("  NYX-abc123  "), "NYX-ABC123");
        assert_eq!(normalize_code("Nyx-AbC123"), "NYX-ABC123");
    }

    #[test]
    fn normalize_code_handles_empty_input() {
        assert_eq!(normalize_code(""), "");
        assert_eq!(normalize_code("   "), "");
    }

    #[test]
    fn normalize_matches_generated_code() {
        let generated = generate_code();
        // A newly-generated code is already in canonical form; normalizing
        // should be a no-op.
        assert_eq!(normalize_code(&generated), generated);
        // Lowercase variant of the same code should normalize to the generated form.
        assert_eq!(normalize_code(&generated.to_lowercase()), generated);
    }

    #[test]
    fn normalize_email_lowercases_and_trims() {
        assert_eq!(normalize_email("Alice@Example.COM"), "alice@example.com");
        assert_eq!(normalize_email("  user@domain.io  "), "user@domain.io");
        assert_eq!(normalize_email("UPPER@CASE.NET"), "upper@case.net");
        assert_eq!(normalize_email(""), "");
        assert_eq!(normalize_email("   "), "");
        // Internal case is lowered; surrounding whitespace stripped
        assert_eq!(normalize_email(" Mixed.Case@X.Y "), "mixed.case@x.y");
    }

    #[test]
    fn normalize_email_idempotent() {
        let addr = "already@normalized.com";
        assert_eq!(normalize_email(addr), addr);
        assert_eq!(
            normalize_email(&normalize_email("USER@HOST.ORG")),
            "user@host.org"
        );
    }

    // ── Integration tests (require local MongoDB) ─────────────────────────────
    // These tests use `connect_test_database`. If no MongoDB is reachable they
    // skip cleanly. Each test uses a unique DB name so tests are isolated.

    #[tokio::test]
    async fn reserve_rejects_already_redeemed_email() {
        let Some(db) = crate::test_utils::connect_test_database("invite_already_redeemed").await
        else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let code = create_invite_code(&db, "admin", 10, None).await.unwrap();

        // First reservation for this email succeeds.
        let id = reserve_invite_code(&db, &code.code, "alice@example.com")
            .await
            .unwrap();

        // Record the usage so the email is persisted on the document.
        crate::services::auth_service::register_user(
            &db,
            "alice@example.com",
            &crate::crypto::token::generate_random_token(),
            None,
            Some(&id),
            true,
        )
        .await
        .unwrap();

        // Second reservation for the same email (case-insensitive) is rejected.
        let err = reserve_invite_code(&db, &code.code, "Alice@Example.COM")
            .await
            .unwrap_err();
        assert!(
            matches!(err, crate::errors::AppError::InviteCodeAlreadyRedeemed),
            "expected InviteCodeAlreadyRedeemed, got: {err:?}"
        );
    }

    #[tokio::test]
    async fn reserve_allows_distinct_email_on_same_code() {
        let Some(db) = crate::test_utils::connect_test_database("invite_distinct_email").await
        else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let code = create_invite_code(&db, "admin", 10, None).await.unwrap();

        let id1 = reserve_invite_code(&db, &code.code, "alice@example.com")
            .await
            .unwrap();
        crate::services::auth_service::register_user(
            &db,
            "alice@example.com",
            &crate::crypto::token::generate_random_token(),
            None,
            Some(&id1),
            true,
        )
        .await
        .unwrap();

        // Different email on the same code — should succeed.
        let result = reserve_invite_code(&db, &code.code, "bob@example.com").await;
        assert!(
            result.is_ok(),
            "distinct email must be allowed; got: {result:?}"
        );
    }

    #[tokio::test]
    async fn reserve_legacy_usage_without_email_does_not_block() {
        use crate::models::invite_code::InviteCodeUsage;

        let Some(db) = crate::test_utils::connect_test_database("invite_legacy_no_email").await
        else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let code = create_invite_code(&db, "admin", 10, None).await.unwrap();

        // Manually push a legacy usage with no `email` field (simulates records
        // written before per-identity enforcement).
        let legacy_usage = InviteCodeUsage {
            user_id: "legacy-user".to_string(),
            used_at: chrono::Utc::now(),
            email: None, // absent on old records
        };
        let usage_bson = bson::to_bson(&legacy_usage).unwrap();
        db.collection::<InviteCode>(COLLECTION_NAME)
            .update_one(
                doc! { "_id": &code.id },
                doc! {
                    "$push": { "usages": usage_bson },
                    "$inc": { "used_count": 1 },
                },
            )
            .await
            .unwrap();

        // A new reservation for a real email must still succeed — legacy entry
        // must not block it.
        let result = reserve_invite_code(&db, &code.code, "newuser@example.com").await;
        assert!(
            result.is_ok(),
            "legacy usage without email must not block new reservation; got: {result:?}"
        );
    }

    #[tokio::test]
    async fn reserve_already_redeemed_ordering_vs_deactivated() {
        // A deactivated code reports Deactivated even if the email is also in usages.
        let Some(db) = crate::test_utils::connect_test_database("invite_order_deactivated").await
        else {
            eprintln!("skipping integration test: no local MongoDB available");
            return;
        };

        let code = create_invite_code(&db, "admin", 10, None).await.unwrap();
        // Record a usage for the email.
        let id = reserve_invite_code(&db, &code.code, "eve@example.com")
            .await
            .unwrap();
        crate::services::auth_service::register_user(
            &db,
            "eve@example.com",
            &crate::crypto::token::generate_random_token(),
            None,
            Some(&id),
            true,
        )
        .await
        .unwrap();

        // Now deactivate the code.
        deactivate_invite_code(&db, &code.id).await.unwrap();

        // Should report Deactivated, not AlreadyRedeemed.
        let err = reserve_invite_code(&db, &code.code, "eve@example.com")
            .await
            .unwrap_err();
        assert!(
            matches!(err, crate::errors::AppError::InviteCodeDeactivated),
            "deactivated must take precedence over already-redeemed; got: {err:?}"
        );
    }
}

#[cfg(test)]
#[path = "invite_reservation_tests.rs"]
mod durability_tests;

#[cfg(test)]
mod audit_tests;

// Existing fixtures go through the same preparation and source transaction.
#[cfg(test)]
pub async fn create_invite_code(
    db: &mongodb::Database,
    created_by: &str,
    max_uses: i32,
    note: Option<&str>,
) -> AppResult<InviteCode> {
    create_invite_code_as(db, created_by, max_uses, note, &fixture_actor(created_by)).await
}

#[cfg(test)]
pub async fn deactivate_invite_code(db: &mongodb::Database, id: &str) -> AppResult<()> {
    deactivate_invite_code_as(db, id, &fixture_actor(&Uuid::nil().to_string())).await
}
#[cfg(test)]
fn fixture_actor(user_id: &str) -> AuditActor {
    AuditActor {
        user_id: user_id.to_owned(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    }
}

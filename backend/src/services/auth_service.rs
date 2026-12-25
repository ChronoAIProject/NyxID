use chrono::{DateTime, Duration, Utc};
use mongodb::bson::{self, doc};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::crypto::password;
use crate::crypto::token::{generate_random_token, hash_token};
use crate::errors::{AppError, AppResult};
use crate::models::user::{COLLECTION_NAME as USERS, PlatformRole, User, UserType};
use crate::services::role_service;

/// Maximum password length to prevent Argon2 DoS via extremely long passwords.
const MAX_PASSWORD_LENGTH: usize = 128;

fn validate_new_password(password: &str) -> AppResult<()> {
    if !(8..=MAX_PASSWORD_LENGTH).contains(&password.len()) {
        return Err(AppError::ValidationError(
            "Password must be between 8 and 128 UTF-8 bytes".into(),
        ));
    }
    Ok(())
}

/// Replace an existing human credential and, in the same transaction, end
/// every other completed session with its refresh tokens and cancel pending
/// first factors (CASA 2.2.2). The identified current session stays signed in;
/// without one, all sessions end as on password reset. Returns the number of
/// completed sessions revoked.
pub async fn change_password(
    db: &mongodb::Database,
    user_id: &str,
    current_session_id: Option<&str>,
    current_password: Zeroizing<String>,
    new_password: Zeroizing<String>,
) -> AppResult<u64> {
    if current_password.is_empty() || current_password.len() > MAX_PASSWORD_LENGTH {
        return Err(AppError::ValidationError(
            "Current password must be between 1 and 128 UTF-8 bytes".into(),
        ));
    }
    validate_new_password(&new_password)?;
    let mut user = db
        .collection::<User>(USERS)
        .find_one(doc! { "_id": user_id, "platform_personal_deleting": {"$ne": true} })
        .await?
        .ok_or_else(|| AppError::Forbidden("Account is unavailable".into()))?;
    ensure_person_user(&user)?;
    if !user.is_active {
        return Err(AppError::Forbidden("Account is inactive".into()));
    }
    let old_hash =
        Zeroizing::new(user.password_hash.take().ok_or_else(|| {
            AppError::ValidationError("Account has no password to change".into())
        })?);
    let (old_hash, new_hash) = tokio::task::spawn_blocking(move || {
        if !password::verify_password(&current_password, &old_hash)? {
            return Err(AppError::ValidationError(
                "Current password is incorrect".into(),
            ));
        }
        let new_hash = Zeroizing::new(password::hash_password(&new_password)?);
        Ok((old_hash, new_hash))
    })
    .await
    .map_err(|_| AppError::Internal("Password hashing task failed".into()))??;
    replace_verified_password(db, user_id, current_session_id, &old_hash, &new_hash).await
}

async fn replace_verified_password(
    db: &mongodb::Database,
    user_id: &str,
    current_session_id: Option<&str>,
    old_hash: &str,
    new_hash: &str,
) -> AppResult<u64> {
    let context = (db, user_id, current_session_id, old_hash, new_hash);
    super::transaction_service::run_db_only(
        db,
        &context,
        |transaction, &(db, user_id, current_session_id, old_hash, new_hash)| {
            Box::pin(async move {
                let result = db
                    .collection::<User>(USERS)
                    .update_one(
                        doc! { "_id": user_id, "password_hash": old_hash,
                        "user_type": "person", "is_active": true,
                        "platform_personal_deleting": {"$ne": true} },
                        doc! { "$set": {
                            "password_hash": new_hash,
                            "password_reset_token": null,
                            "password_reset_expires_at": null,
                            "updated_at": bson::DateTime::from_chrono(Utc::now()),
                        }},
                    )
                    .session(&mut *transaction)
                    .await?;
                if result.matched_count != 1 {
                    return Err(AppError::Conflict(
                        "Account or password changed; retry with the current password".into(),
                    ));
                }
                // Password proof creation/completion also fences this user document.
                // Old first factors and every other completed session end here;
                // revoke_all also cancels pending first factors.
                match current_session_id {
                    Some(current) => {
                        super::session_authority::revoke_pending(db, user_id, transaction).await?;
                        super::session_authority::revoke_other_sessions_in_transaction(
                            db,
                            user_id,
                            Some(current),
                            transaction,
                        )
                        .await
                    }
                    None => {
                        super::session_authority::revoke_all_in_transaction(
                            db,
                            user_id,
                            transaction,
                        )
                        .await
                    }
                }
            })
        },
    )
    .await
}

#[cfg(test)]
#[path = "password_change_tests.rs"]
mod password_change_tests;

/// Reject any auth flow that lands on an org-type user.
///
/// Org users (`user_type = Org`) exist purely as the owner record for shared
/// resources. They have no password, no MFA, no email verification flow,
/// and must never be allowed to log in. This guard is called from every
/// path that loads a user during an authentication operation.
pub fn ensure_person_user(user: &User) -> AppResult<()> {
    match user.user_type {
        UserType::Person => Ok(()),
        UserType::Org => Err(AppError::OrgCannotAuthenticate),
    }
}

pub(crate) fn set_display_name(
    set_doc: &mut bson::Document,
    display_name: Option<&str>,
) -> AppResult<()> {
    if let Some(name) = display_name {
        if name.len() > 200 {
            return Err(AppError::ValidationError(
                "Display name must be 200 characters or less".to_string(),
            ));
        }
        set_doc.insert("display_name", name);
        set_doc.insert(crate::models::user::PROVIDER_DISPLAY_NAME, bson::Bson::Null);
    }

    Ok(())
}

pub(super) fn active_user_filter(id: impl Into<bson::Bson>) -> bson::Document {
    let id = id.into();
    doc! {"_id":id,"is_active":true,"platform_personal_deleting":{"$ne":true}}
}

/// Legacy user records without an explicit type are people.
pub(super) fn active_person_filter(id: impl Into<bson::Bson>) -> bson::Document {
    let mut filter = active_user_filter(id);
    filter.insert(
        "$or",
        vec![
            doc! {"user_type":"person"},
            doc! {"user_type":{"$exists":false}},
        ],
    );
    filter
}

/// Result of a successful registration.
pub struct RegisterResult {
    pub user_id: String,
    /// Delivery material for a newly created account that still needs verification.
    pub(crate) email_verification_token: Option<Zeroizing<String>>,
    /// `true` when a new user was actually inserted; `false` when the email
    /// already existed and a fake success was returned for email-enumeration
    /// protection. Callers that hold a reserved invite code must use this to
    /// know whether to release the reservation. Redemption commits with insertion.
    pub actually_created: bool,
}

/// Account creation owns the user insert; billing contributes only its durable
/// setup obligation to the same DB-only transaction. Provider work is external.
pub(super) async fn insert_user_with_wallet_setup(
    db: &mongodb::Database,
    user: &User,
) -> AppResult<()> {
    super::transaction_service::run_db_only(db, &(db, user), |tx, &(db, user)| {
        Box::pin(async move {
            db.collection::<User>(USERS)
                .insert_one(user)
                .session(&mut *tx)
                .await?;
            super::billing::wallet_setup::record_signup(db, user, tx).await
        })
    })
    .await
}

/// Register a new user with email and password.
///
/// Validates that the email is not already taken, hashes the password,
/// and generates an email verification token.
///
/// To prevent email enumeration, returns a generic success response
/// even if the email is already registered. The caller should always
/// show the same message to the user regardless of the outcome.
pub async fn register_user(
    db: &mongodb::Database,
    email: &str,
    password_raw: &str,
    display_name: Option<&str>,
    invite_reservation: Option<&super::invite_code_service::InviteReservation>,
    auto_verify_email: bool,
) -> AppResult<RegisterResult> {
    // Validate password length
    if password_raw.len() < 8 {
        return Err(AppError::ValidationError(
            "Password must be at least 8 characters".to_string(),
        ));
    }

    if password_raw.len() > MAX_PASSWORD_LENGTH {
        return Err(AppError::ValidationError(format!(
            "Password must be at most {} characters",
            MAX_PASSWORD_LENGTH
        )));
    }

    // Check for existing person user - return fake success to prevent email
    // enumeration. We deliberately scope to user_type=person so that an org
    // happening to share an email does not block person registration.
    let existing = db
        .collection::<User>(USERS)
        .find_one(doc! {
            "email": email.to_lowercase(),
            "user_type": "person",
        })
        .await?;

    if existing.is_some() {
        // Return a fake success result to prevent email enumeration.
        // In production, send an email to the existing user informing them
        // that someone attempted to register with their address.
        tracing::warn!(email = %email, "Registration attempt for existing email");
        return Ok(RegisterResult {
            user_id: Uuid::new_v4().to_string(), // Fake ID, not stored
            email_verification_token: None,
            actually_created: false,
        });
    }

    let password_hash = password::hash_password(password_raw)?;
    let verification_token = (!auto_verify_email).then(|| Zeroizing::new(generate_random_token()));
    // Store the hash of the verification token, not the raw token
    let verification_token_hash = verification_token.as_ref().map(|token| hash_token(token));
    let now = Utc::now();
    let user_id = Uuid::new_v4().to_string();

    // Auto-assign default roles to new users
    let default_role_ids = role_service::get_default_role_ids(db).await?;

    let new_user = User {
        execution_permission_enrollment: None,
        id: user_id.clone(),
        email: email.to_lowercase(),
        password_hash: Some(password_hash),
        display_name: display_name.map(String::from),
        slug: None,
        avatar_url: None,
        email_verified: auto_verify_email,
        email_verification_token: verification_token_hash,
        email_verification_expires_at: (!auto_verify_email).then_some(now + Duration::hours(24)),
        password_reset_token: None,
        password_reset_expires_at: None,
        is_active: true,
        is_admin: false,
        is_operator: false,
        role_ids: default_role_ids,
        group_ids: vec![],
        invite_code_id: invite_reservation.map(|r| r.invite_code_id.clone()),
        mfa_enabled: false,
        social_provider: None,
        social_provider_id: None,
        user_type: crate::models::user::UserType::Person,
        primary_org_id: None,
        created_at: now,
        updated_at: now,
        last_login_at: None,
        profile_config: Default::default(),
    };

    if let Some(reservation) = invite_reservation {
        super::invite_code_service::commit_signup(db, reservation, &new_user).await?;
    } else {
        Box::pin(insert_user_with_wallet_setup(db, &new_user)).await?;
    }
    super::billing::schedules::eligibility::after_user_created(db, &user_id, now).await;

    tracing::info!(user_id = %user_id, "User registered");

    Ok(RegisterResult {
        user_id,
        email_verification_token: verification_token,
        actually_created: true,
    })
}

/// Failed password verifications admitted per normalized account email in each
/// fixed one-hour window, shared across replicas. Two adjacent fixed windows can
/// both fill, so 50 keeps any rolling hour at or below 100 failures (CASA 1.1.1).
pub(crate) const PASSWORD_FAILURE_BUDGET: u64 = 50;
const PASSWORD_FAILURE_WINDOW: std::time::Duration = std::time::Duration::from_secs(3600);
const PASSWORD_FAILURE_NAMESPACE: &str = "password_login_account";

/// Authenticate a user with email and password.
///
/// Every password login, login-approval and MFA re-authentication attempt
/// reserves a slot in the account's shared failure budget before the account
/// is read, so unknown and known emails are throttled alike. A successful
/// verification returns its slot; failures keep it. An exhausted budget returns
/// `RateLimitedWithRetry` until the window resets.
///
/// Returns the user model on success, or an authentication error.
pub async fn authenticate_user(
    db: &mongodb::Database,
    email: &str,
    password_raw: &str,
) -> AppResult<User> {
    use super::coordination_service::RateWindowStore;
    let account = email.to_lowercase();
    let admission = RateWindowStore::admit(
        db,
        PASSWORD_FAILURE_NAMESPACE,
        &account,
        PASSWORD_FAILURE_BUDGET,
        PASSWORD_FAILURE_WINDOW,
    )
    .await?;
    if !admission.allowed {
        let retry_after = admission
            .reset_at
            .signed_duration_since(Utc::now())
            .num_seconds()
            .max(1) as u64;
        return Err(AppError::RateLimitedWithRetry { retry_after });
    }
    let user = verify_password_login(db, email, password_raw).await?;
    if let Err(error) = RateWindowStore::refund(
        db,
        PASSWORD_FAILURE_NAMESPACE,
        &account,
        admission.reset_at,
        PASSWORD_FAILURE_WINDOW,
    )
    .await
    {
        tracing::warn!(error = %error, "Password failure budget refund failed");
    }
    Ok(user)
}

async fn verify_password_login(
    db: &mongodb::Database,
    email: &str,
    password_raw: &str,
) -> AppResult<User> {
    // Enforce maximum password length to prevent DoS
    if password_raw.len() > MAX_PASSWORD_LENGTH {
        return Err(AppError::AuthenticationFailed(
            "Invalid email or password".to_string(),
        ));
    }

    let user = db
        .collection::<User>(USERS)
        .find_one(doc! {
            "email": email.to_lowercase(),
            "user_type": "person",
        })
        .await?
        .ok_or_else(|| AppError::AuthenticationFailed("Invalid email or password".to_string()))?;

    // Belt-and-suspenders: the partial-unique email index already excludes
    // org users, but we double-check here so any code path that bypassed
    // the index filter still gets blocked.
    ensure_person_user(&user)?;

    if !user.is_active {
        return Err(AppError::Forbidden("Account is deactivated".to_string()));
    }

    let password_hash = user.password_hash.as_deref().ok_or_else(|| {
        AppError::AuthenticationFailed(
            "This account uses social login. Please sign in with your social provider.".to_string(),
        )
    })?;

    let valid = password::verify_password(password_raw, password_hash)?;

    if !valid {
        return Err(AppError::AuthenticationFailed(
            "Invalid email or password".to_string(),
        ));
    }

    // Update last_login_at
    let now = Utc::now();
    db.collection::<User>(USERS)
        .update_one(
            doc! { "_id": &user.id },
            doc! { "$set": {
                "last_login_at": bson::DateTime::from_chrono(now),
                "updated_at": bson::DateTime::from_chrono(now),
            }},
        )
        .await?;

    Ok(user)
}

/// Verify a user's email with the verification token.
///
/// Hashes the incoming token and compares against stored hash.
pub async fn verify_email(
    db: &mongodb::Database,
    token: &str,
    legacy_cutoff: Option<DateTime<Utc>>,
) -> AppResult<String> {
    let token_hash = hash_token(token);
    let mut legacy = doc! { "email_verification_expires_at": null };
    if let Some(cutoff) = legacy_cutoff {
        legacy.insert(
            "$expr",
            doc! { "$lt": ["$$NOW", bson::DateTime::from_chrono(cutoff)] },
        );
    }
    let user = super::transaction_service::durable_database(db)
        .collection::<User>(USERS)
        .find_one_and_update(
            doc! {
                "email_verification_token": &token_hash,
                "email_verified": false,
                "platform_personal_deleting": { "$ne": true },
                "$and": [
                    { "$or": [{ "user_type": "person" }, { "user_type": { "$exists": false } }] },
                    { "$or": [
                        { "email_verification_expires_at": { "$type": "date" },
                          "$expr": { "$gt": ["$email_verification_expires_at", "$$NOW"] } },
                        legacy,
                    ] },
                ],
            },
            doc! {
                "$set": { "email_verified": true, "email_verification_token": null },
                "$unset": { "email_verification_expires_at": "" },
                "$currentDate": { "updated_at": true },
            },
        )
        .await?
        .ok_or_else(|| AppError::BadRequest("Invalid or expired verification token".into()))?;

    tracing::info!(user_id = %user.id, "Email verified");

    Ok(user.id)
}

/// Initiate a password reset by generating a reset token.
///
/// Stores the hash of the token, not the raw token.
pub async fn initiate_password_reset(
    db: &mongodb::Database,
    email: &str,
) -> AppResult<Option<String>> {
    let Some(reset) = prepare_password_reset(db, email).await? else {
        return Ok(None);
    };
    db.collection::<User>(USERS)
        .update_one(doc! { "_id": &reset.user_id }, reset.update)
        .await?;
    Ok(Some(reset.token))
}

// No Debug: the prepared token is credential material and is never audited.
pub(crate) struct PreparedPasswordReset {
    pub user_id: String,
    pub token: String,
    pub update: bson::Document,
}

/// Shared preparation; callers choose their existing write/transaction boundary.
pub(crate) async fn prepare_password_reset(
    db: &mongodb::Database,
    email: &str,
) -> AppResult<Option<PreparedPasswordReset>> {
    let user = db
        .collection::<User>(USERS)
        .find_one(doc! {
            "email": email.to_lowercase(),
            "user_type": "person",
        })
        .await?;

    // Always return Ok to prevent email enumeration
    let Some(user) = user else {
        return Ok(None);
    };

    // The query already filters to person, but be defensive against
    // hand-crafted documents that bypass the index filter.
    if user.user_type.is_org() {
        return Ok(None);
    }

    let reset_token = generate_random_token();
    let reset_token_hash = hash_token(&reset_token);
    let expires_at = Utc::now() + chrono::Duration::hours(1);
    let now = Utc::now();

    Ok(Some(PreparedPasswordReset {
        user_id: user.id,
        token: reset_token,
        update: doc! { "$set": {
            "password_reset_token": &reset_token_hash,
            "password_reset_expires_at": bson::DateTime::from_chrono(expires_at),
            "updated_at": bson::DateTime::from_chrono(now),
        }},
    }))
}

/// Bind a password already verified by authenticate_user to the live credential
/// and MFA requirement. The write serializes installation of its authority with
/// reset/deletion/enrollment. Never accept a stale verified User snapshot alone.
pub(crate) async fn fence_password_proof(
    db: &mongodb::Database,
    user: &User,
    transaction: &mut mongodb::ClientSession,
) -> AppResult<()> {
    let hash = user.password_hash.as_deref().ok_or_else(|| {
        AppError::AuthenticationFailed("Password authentication is unavailable".into())
    })?;
    let mut filter = doc! {"_id":&user.id,"password_hash":hash,"is_active":true,
    "user_type":{"$ne":"org"},"platform_personal_deleting":{"$ne":true}};
    filter.insert(
        "mfa_enabled",
        if user.mfa_enabled {
            bson::Bson::Boolean(true)
        } else {
            bson::Bson::Document(doc! {"$ne":true})
        },
    );
    let changed = db
        .collection::<bson::Document>(USERS)
        .update_one(
            filter,
            doc! {"$set":{"password_login_fence":Uuid::new_v4().to_string()}},
        )
        .session(transaction)
        .await
        .map_err(super::transaction_service::map_error)?;
    if changed.matched_count != 1 {
        return Err(AppError::AuthenticationFailed(
            "Authentication changed; sign in again".into(),
        ));
    }
    Ok(())
}

/// Complete a password reset with the token and new password.
///
/// Hashes the incoming token for comparison against stored hash.
pub async fn reset_password(
    db: &mongodb::Database,
    token: &str,
    new_password: &str,
) -> AppResult<()> {
    validate_new_password(new_password)?;

    let token_hash = hash_token(token);

    let user = db
        .collection::<User>(USERS)
        .find_one(doc! { "password_reset_token": &token_hash })
        .await?
        .ok_or_else(|| AppError::BadRequest("Invalid or expired reset token".to_string()))?;

    ensure_person_user(&user)?;

    if !user.is_active {
        return Err(AppError::BadRequest(
            "Invalid or expired reset token".into(),
        ));
    }

    // Check token expiration
    if let Some(expires_at) = user.password_reset_expires_at {
        if expires_at <= Utc::now() {
            return Err(AppError::BadRequest("Reset token has expired".to_string()));
        }
    } else {
        return Err(AppError::BadRequest("Invalid reset token".to_string()));
    }

    let new_password = Zeroizing::new(new_password.to_owned());
    let new_hash = tokio::task::spawn_blocking(move || {
        password::hash_password(&new_password).map(Zeroizing::new)
    })
    .await
    .map_err(|_| AppError::Internal("Password hashing task failed".into()))??;
    finish_password_reset(db, &user.id, &token_hash, &new_hash).await?;

    tracing::info!(user_id = %user.id, "Password reset completed");
    Ok(())
}

async fn finish_password_reset(
    db: &mongodb::Database,
    user_id: &str,
    token_hash: &str,
    new_hash: &str,
) -> AppResult<()> {
    let context = (db, user_id, token_hash, new_hash);
    super::transaction_service::run_db_only(
        db,
        &context,
        |transaction, &(db, user_id, token_hash, new_hash)| {
            Box::pin(async move {
                let result = db
                    .collection::<User>(USERS)
                    .update_one(
                        doc! { "_id": user_id, "user_type": "person", "is_active": true,
                        "platform_personal_deleting": {"$ne": true},
                        "password_reset_token": token_hash,
                        "$expr": {"$gt": ["$password_reset_expires_at", "$$NOW"]} },
                        doc! { "$set": {
                            "password_hash": new_hash,
                            "password_reset_token": null,
                            "password_reset_expires_at": null,
                            "updated_at": bson::DateTime::from_chrono(Utc::now()),
                        }},
                    )
                    .session(&mut *transaction)
                    .await?;
                if result.matched_count != 1 {
                    return Err(AppError::BadRequest(
                        "Invalid or expired reset token".into(),
                    ));
                }
                super::session_authority::revoke_all_in_transaction(db, user_id, transaction)
                    .await?;
                Ok(())
            })
        },
    )
    .await
}

/// Promote an existing user to admin by email address.
///
/// Assigns the platform admin RBAC role, mirrors `is_admin = true`, and sets
/// `email_verified = true` on the user.
/// Returns the user ID on success.
pub async fn promote_user_to_admin(db: &mongodb::Database, email: &str) -> AppResult<String> {
    let normalized = email.to_lowercase();

    let user = db
        .collection::<User>(USERS)
        .find_one(doc! {
            "email": &normalized,
            "user_type": "person",
        })
        .await?
        .ok_or_else(|| AppError::NotFound(format!("No user found with email: {}", normalized)))?;

    ensure_person_user(&user)?;

    if role_service::resolve_platform_role(db, &user)
        .await?
        .is_admin()
    {
        return Err(AppError::Conflict(format!(
            "User {} is already an admin",
            normalized
        )));
    }

    let platform_role_ids = role_service::get_platform_role_ids(db).await?;
    let mut pipeline = role_service::set_platform_role_update(
        PlatformRole::Admin,
        &platform_role_ids,
        bson::DateTime::from_chrono(Utc::now()),
    );
    pipeline.push(doc! { "$set": { "email_verified": true } });
    db.collection::<User>(USERS)
        .update_one(doc! { "_id": &user.id }, pipeline)
        .await?;

    tracing::info!(user_id = %user.id, email = %normalized, "User promoted to admin");

    Ok(user.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_person() -> User {
        let now = Utc::now();
        User {
            execution_permission_enrollment: None,
            id: Uuid::new_v4().to_string(),
            email: "alice@example.com".to_string(),
            password_hash: Some("$argon2id$hash".to_string()),
            display_name: Some("Alice".to_string()),
            slug: None,
            avatar_url: None,
            email_verified: true,
            email_verification_token: None,
            email_verification_expires_at: None,
            password_reset_token: None,
            password_reset_expires_at: None,
            is_active: true,
            is_admin: false,
            is_operator: false,
            role_ids: vec![],
            group_ids: vec![],
            invite_code_id: None,
            mfa_enabled: false,
            social_provider: None,
            social_provider_id: None,
            user_type: UserType::Person,
            primary_org_id: None,
            created_at: now,
            updated_at: now,
            last_login_at: None,
            profile_config: Default::default(),
        }
    }

    #[test]
    fn ensure_person_user_allows_person() {
        let user = make_person();
        assert!(ensure_person_user(&user).is_ok());
    }

    #[test]
    fn ensure_person_user_rejects_org() {
        let mut user = make_person();
        user.user_type = UserType::Org;
        let err = ensure_person_user(&user).expect_err("must reject org");
        assert!(matches!(err, AppError::OrgCannotAuthenticate));
    }

    // Regression tests for issue #424 — see docs/ORG_MODEL.md "Public vs
    // authenticated surfaces". Public auth endpoints (login, forgot-password)
    // must make org-owner emails indistinguishable from unknown emails so
    // unauthenticated callers cannot enumerate which emails belong to orgs.
    // `OrgCannotAuthenticate` is intentionally NOT surfaced on these paths.

    #[tokio::test]
    async fn authenticate_user_returns_generic_failure_for_org_email() {
        let Some(db) = crate::test_utils::connect_test_database("auth_org").await else {
            eprintln!("skipping auth_service integration test: no local MongoDB available");
            return;
        };

        let mut org = make_person();
        org.email = "org-owner@example.com".to_string();
        org.user_type = UserType::Org;
        db.collection::<User>(USERS).insert_one(&org).await.unwrap();

        let err = authenticate_user(&db, &org.email, "irrelevant-password")
            .await
            .expect_err("org email must not authenticate");

        match err {
            AppError::AuthenticationFailed(_) => {}
            other => panic!("expected AuthenticationFailed for anti-enumeration, got: {other:?}"),
        }
    }

    #[tokio::test]
    async fn initiate_password_reset_returns_none_for_org_email_and_persists_no_token() {
        let Some(db) = crate::test_utils::connect_test_database("auth_org").await else {
            eprintln!("skipping auth_service integration test: no local MongoDB available");
            return;
        };

        let mut org = make_person();
        org.email = "org-owner@example.com".to_string();
        org.user_type = UserType::Org;
        db.collection::<User>(USERS).insert_one(&org).await.unwrap();

        let result = initiate_password_reset(&db, &org.email)
            .await
            .expect("forgot-password must not error for org email");
        assert!(result.is_none(), "no reset token should be issued for org");

        let stored = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &org.id })
            .await
            .unwrap()
            .expect("org user still exists");
        assert!(
            stored.password_reset_token.is_none(),
            "no reset token should be persisted on the org user"
        );
        assert!(stored.password_reset_expires_at.is_none());
    }

    #[tokio::test]
    async fn register_user_happy_path() {
        let Some(db) = crate::test_utils::connect_test_database("auth_reg_ok").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        let result = register_user(
            &db,
            "new@example.com",
            "password123",
            Some("New"),
            None,
            false,
        )
        .await
        .expect("register");

        assert!(result.actually_created);
        assert!(!result.user_id.is_empty());
        assert!(result.email_verification_token.is_some());

        let stored = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &result.user_id })
            .await
            .unwrap()
            .expect("user in db");
        assert_eq!(stored.email, "new@example.com");
        assert!(stored.password_hash.is_some());
        assert!(!stored.email_verified);
        assert!(stored.email_verification_token.is_some());
    }

    #[tokio::test]
    async fn register_user_short_password_error() {
        let Some(db) = crate::test_utils::connect_test_database("auth_reg_short").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        match register_user(&db, "short@example.com", "1234567", None, None, false).await {
            Err(AppError::ValidationError(_)) => {}
            Err(other) => panic!("expected ValidationError, got: {other:?}"),
            Ok(_) => panic!("expected error for short password"),
        }
    }

    #[tokio::test]
    async fn register_user_long_password_error() {
        let Some(db) = crate::test_utils::connect_test_database("auth_reg_long").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        let long_pw = "a".repeat(129);
        match register_user(&db, "long@example.com", &long_pw, None, None, false).await {
            Err(AppError::ValidationError(_)) => {}
            Err(other) => panic!("expected ValidationError, got: {other:?}"),
            Ok(_) => panic!("expected error for long password"),
        }
    }

    #[tokio::test]
    async fn register_user_duplicate_email_returns_fake_success() {
        let Some(db) = crate::test_utils::connect_test_database("auth_reg_dup").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        register_user(&db, "dup@example.com", "password123", None, None, false)
            .await
            .expect("first register");

        let result = register_user(&db, "dup@example.com", "password456", None, None, false)
            .await
            .expect("duplicate should return fake success");

        assert!(!result.actually_created);
    }

    #[tokio::test]
    async fn register_user_auto_verify_sets_email_verified() {
        let Some(db) = crate::test_utils::connect_test_database("auth_reg_auto").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        let result = register_user(&db, "auto@example.com", "password123", None, None, true)
            .await
            .expect("register with auto-verify");

        let stored = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &result.user_id })
            .await
            .unwrap()
            .expect("user in db");
        assert!(stored.email_verified);
        assert!(stored.email_verification_token.is_none());
    }

    #[tokio::test]
    async fn authenticate_user_wrong_password() {
        let Some(db) = crate::test_utils::connect_test_database("auth_pw_wrong").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        register_user(&db, "user@example.com", "correct-pw-1", None, None, true)
            .await
            .expect("register");

        let err = authenticate_user(&db, "user@example.com", "wrong-password")
            .await
            .expect_err("wrong password");
        assert!(matches!(err, AppError::AuthenticationFailed(_)));
    }

    /// Over-length passwords fail before Argon2 yet still spend the budget,
    /// keeping these regressions fast.
    fn rejected_password() -> String {
        "x".repeat(MAX_PASSWORD_LENGTH + 1)
    }

    /// Runtime test credential; never a fixed password.
    fn test_password() -> String {
        crate::crypto::token::generate_random_token()
    }

    #[tokio::test]
    async fn authenticate_user_enforces_shared_account_failure_budget() {
        let db = crate::test_utils::connect_test_database("auth_pw_budget")
            .await
            .expect("CASA 1.1.1 regression requires MongoDB");
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        let target_password = test_password();
        let bystander_password = test_password();
        register_user(
            &db,
            "target@example.com",
            &target_password,
            None,
            None,
            true,
        )
        .await
        .expect("register target");
        register_user(
            &db,
            "bystander@example.com",
            &bystander_password,
            None,
            None,
            true,
        )
        .await
        .expect("register bystander");

        // Case variants share one normalized account budget.
        for attempt in 0..PASSWORD_FAILURE_BUDGET {
            let email = if attempt % 2 == 0 {
                "Target@Example.com"
            } else {
                "target@example.com"
            };
            let err = authenticate_user(&db, email, &rejected_password())
                .await
                .expect_err("failed attempt");
            assert!(
                matches!(err, AppError::AuthenticationFailed(_)),
                "{attempt}: {err:?}"
            );
        }
        // Once exhausted, even the correct password is throttled with retry guidance.
        let err = authenticate_user(&db, "target@example.com", &target_password)
            .await
            .expect_err("budget exhausted");
        let AppError::RateLimitedWithRetry { retry_after } = err else {
            panic!("expected RateLimitedWithRetry, got {err:?}");
        };
        assert!((1..=3600).contains(&retry_after), "{retry_after}");
        // Other accounts are unaffected.
        authenticate_user(&db, "bystander@example.com", &bystander_password)
            .await
            .expect("bystander login");

        // Unknown emails get the same budget and response, so throttling does
        // not reveal whether an account exists.
        let unknown_password = test_password();
        for _ in 0..PASSWORD_FAILURE_BUDGET {
            let err = authenticate_user(&db, "nobody@example.com", &unknown_password)
                .await
                .expect_err("unknown account");
            assert!(matches!(err, AppError::AuthenticationFailed(_)));
        }
        assert!(matches!(
            authenticate_user(&db, "nobody@example.com", &unknown_password).await,
            Err(AppError::RateLimitedWithRetry { .. })
        ));
    }

    #[tokio::test]
    async fn authenticate_user_success_returns_its_budget_slot() {
        let db = crate::test_utils::connect_test_database("auth_pw_budget_refund")
            .await
            .expect("CASA 1.1.1 regression requires MongoDB");
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();
        let password = test_password();
        register_user(&db, "refund@example.com", &password, None, None, true)
            .await
            .expect("register");
        for _ in 0..PASSWORD_FAILURE_BUDGET - 1 {
            assert!(
                authenticate_user(&db, "refund@example.com", &rejected_password())
                    .await
                    .is_err()
            );
        }
        authenticate_user(&db, "refund@example.com", &password)
            .await
            .expect("success within budget");
        // The success refunded its slot, so exactly one failure remains.
        assert!(matches!(
            authenticate_user(&db, "refund@example.com", &rejected_password()).await,
            Err(AppError::AuthenticationFailed(_))
        ));
        assert!(matches!(
            authenticate_user(&db, "refund@example.com", &rejected_password()).await,
            Err(AppError::RateLimitedWithRetry { .. })
        ));
    }

    #[tokio::test]
    async fn authenticate_user_failure_budget_is_atomic_under_concurrency() {
        let db = crate::test_utils::connect_test_database("auth_pw_budget_race")
            .await
            .expect("CASA 1.1.1 regression requires MongoDB");
        let password = rejected_password();
        let attempts = (0..PASSWORD_FAILURE_BUDGET + 10)
            .map(|_| authenticate_user(&db, "race@example.com", &password));
        let results = futures::future::join_all(attempts).await;
        let failed = results
            .iter()
            .filter(|r| matches!(r, Err(AppError::AuthenticationFailed(_))))
            .count();
        let throttled = results
            .iter()
            .filter(|r| matches!(r, Err(AppError::RateLimitedWithRetry { .. })))
            .count();
        assert_eq!(failed as u64, PASSWORD_FAILURE_BUDGET);
        assert_eq!(throttled, 10);
    }

    #[tokio::test]
    async fn authenticate_user_inactive_user() {
        let Some(db) = crate::test_utils::connect_test_database("auth_inactive").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        let result = register_user(&db, "inactive@example.com", "password123", None, None, true)
            .await
            .expect("register");

        db.collection::<User>(USERS)
            .update_one(
                doc! { "_id": &result.user_id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();

        let err = authenticate_user(&db, "inactive@example.com", "password123")
            .await
            .expect_err("inactive user");
        assert!(matches!(err, AppError::Forbidden(_)));
    }

    #[tokio::test]
    async fn authenticate_user_social_only_no_password() {
        let Some(db) = crate::test_utils::connect_test_database("auth_social").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        let mut user = make_person();
        user.email = "social@example.com".to_string();
        user.password_hash = None;
        user.social_provider = Some("google".to_string());
        db.collection::<User>(USERS)
            .insert_one(&user)
            .await
            .unwrap();

        let err = authenticate_user(&db, "social@example.com", "anything")
            .await
            .expect_err("social-only user");
        assert!(matches!(err, AppError::AuthenticationFailed(_)));
    }

    #[tokio::test]
    async fn authenticate_user_happy_path() {
        let Some(db) = crate::test_utils::connect_test_database("auth_login_ok").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        register_user(&db, "good@example.com", "password123", None, None, true)
            .await
            .expect("register");

        let user = authenticate_user(&db, "good@example.com", "password123")
            .await
            .expect("login");
        assert_eq!(user.email, "good@example.com");
    }

    #[tokio::test]
    async fn authenticate_user_nonexistent_email() {
        let Some(db) = crate::test_utils::connect_test_database("auth_nouser").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        let err = authenticate_user(&db, "nobody@example.com", "password123")
            .await
            .expect_err("nonexistent email");
        assert!(matches!(err, AppError::AuthenticationFailed(_)));
    }

    #[tokio::test]
    async fn authenticate_user_over_max_length_password() {
        let Some(db) = crate::test_utils::connect_test_database("auth_maxpw").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        let long_pw = "a".repeat(129);
        let err = authenticate_user(&db, "any@example.com", &long_pw)
            .await
            .expect_err("over max length");
        assert!(matches!(err, AppError::AuthenticationFailed(_)));
    }

    #[tokio::test]
    async fn verify_email_invalid_token() {
        let Some(db) = crate::test_utils::connect_test_database("auth_verify_bad").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        let err = verify_email(&db, "invalid-token-value", None)
            .await
            .expect_err("invalid token");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn verify_email_already_verified() {
        let Some(db) = crate::test_utils::connect_test_database("auth_verify_dup").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        let reg = register_user(&db, "verify@example.com", "password123", None, None, false)
            .await
            .expect("register");

        verify_email(&db, reg.email_verification_token.as_deref().unwrap(), None)
            .await
            .expect("first verify");

        let err = verify_email(&db, reg.email_verification_token.as_deref().unwrap(), None)
            .await
            .expect_err("already verified");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn verify_email_enforces_fresh_expiry_and_legacy_cutoff_atomically() {
        let db =
            crate::test_utils::connect_transaction_test_database("email_verification_expiry").await;
        role_service::seed_system_roles(&db).await.unwrap();
        let password = Zeroizing::new(generate_random_token());
        let reg = register_user(
            &db,
            "verify-expiry@example.test",
            &password,
            None,
            None,
            false,
        )
        .await
        .unwrap();
        let users = db.collection::<User>(USERS);
        let filter = doc! { "_id": &reg.user_id };
        let saved = users.find_one(filter.clone()).await.unwrap().unwrap();
        assert_eq!(
            saved.email_verification_expires_at.unwrap() - saved.created_at,
            Duration::hours(24),
        );

        let past = Utc::now() - Duration::minutes(1);
        users
            .update_one(
                filter.clone(),
                doc! { "$set": {
                    "email_verification_expires_at": bson::DateTime::from_chrono(past),
                }},
            )
            .await
            .unwrap();
        assert!(
            verify_email(&db, reg.email_verification_token.as_deref().unwrap(), None)
                .await
                .is_err()
        );

        users
            .update_one(
                filter,
                doc! { "$unset": { "email_verification_expires_at": "" } },
            )
            .await
            .unwrap();
        assert!(
            verify_email(
                &db,
                reg.email_verification_token.as_deref().unwrap(),
                Some(past)
            )
            .await
            .is_err()
        );
        let (a, b) = tokio::join!(
            verify_email(&db, reg.email_verification_token.as_deref().unwrap(), None),
            verify_email(&db, reg.email_verification_token.as_deref().unwrap(), None),
        );
        assert_ne!(a.is_ok(), b.is_ok());
    }

    #[tokio::test]
    async fn verify_email_happy_path() {
        let Some(db) = crate::test_utils::connect_test_database("auth_verify_ok").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        let reg = register_user(&db, "hvp@example.com", "password123", None, None, false)
            .await
            .expect("register");
        assert!(reg.actually_created);

        let user_id = verify_email(&db, reg.email_verification_token.as_deref().unwrap(), None)
            .await
            .expect("verify");
        assert_eq!(user_id, reg.user_id);

        let stored = db
            .collection::<User>(USERS)
            .find_one(doc! { "_id": &reg.user_id })
            .await
            .unwrap()
            .expect("user");
        assert!(stored.email_verified);
        assert!(stored.email_verification_token.is_none());
    }

    #[tokio::test]
    async fn initiate_password_reset_unknown_email_returns_none() {
        let Some(db) = crate::test_utils::connect_test_database("auth_reset_none").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        let result = initiate_password_reset(&db, "unknown@example.com")
            .await
            .expect("should not error");
        assert!(result.is_none());
    }

    #[tokio::test]
    async fn initiate_password_reset_happy_path() {
        let Some(db) = crate::test_utils::connect_test_database("auth_reset_ok").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        register_user(&db, "reset@example.com", "password123", None, None, true)
            .await
            .expect("register");

        let token = initiate_password_reset(&db, "reset@example.com")
            .await
            .expect("initiate")
            .expect("should return token");
        assert!(!token.is_empty());
    }

    #[tokio::test]
    async fn reset_password_short_password() {
        let Some(db) = crate::test_utils::connect_test_database("auth_rp_short").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        let err = reset_password(&db, "some-token", "short")
            .await
            .expect_err("short password");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn reset_password_long_password() {
        let Some(db) = crate::test_utils::connect_test_database("auth_rp_long").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        let long_pw = "a".repeat(129);
        let err = reset_password(&db, "some-token", &long_pw)
            .await
            .expect_err("long password");
        assert!(matches!(err, AppError::ValidationError(_)));
    }

    #[tokio::test]
    async fn reset_password_invalid_token() {
        let Some(db) = crate::test_utils::connect_test_database("auth_rp_bad").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };

        let err = reset_password(&db, "invalid-token-value", "newpassword1")
            .await
            .expect_err("invalid token");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn reset_password_expired_token() {
        let Some(db) = crate::test_utils::connect_test_database("auth_rp_exp").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        let reg = register_user(&db, "expired@example.com", "password123", None, None, true)
            .await
            .expect("register");

        let token = initiate_password_reset(&db, "expired@example.com")
            .await
            .expect("initiate")
            .expect("token");

        let past = Utc::now() - chrono::Duration::hours(2);
        db.collection::<User>(USERS)
            .update_one(
                doc! { "_id": &reg.user_id },
                doc! { "$set": {
                    "password_reset_expires_at": bson::DateTime::from_chrono(past),
                }},
            )
            .await
            .unwrap();

        let err = reset_password(&db, &token, "newpassword1")
            .await
            .expect_err("expired token");
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn reset_password_happy_path() {
        let Some(db) = crate::test_utils::connect_test_database("auth_rp_ok").await else {
            eprintln!("skipping: no local MongoDB available");
            return;
        };
        crate::services::role_service::seed_system_roles(&db)
            .await
            .unwrap();

        register_user(&db, "rp-ok@example.com", "oldpassword1", None, None, true)
            .await
            .expect("register");

        let token = initiate_password_reset(&db, "rp-ok@example.com")
            .await
            .expect("initiate")
            .expect("token");

        reset_password(&db, &token, "newpassword1")
            .await
            .expect("reset");

        let err = authenticate_user(&db, "rp-ok@example.com", "oldpassword1")
            .await
            .expect_err("old password should fail");
        assert!(matches!(err, AppError::AuthenticationFailed(_)));

        let user = authenticate_user(&db, "rp-ok@example.com", "newpassword1")
            .await
            .expect("new password should work");
        assert_eq!(user.email, "rp-ok@example.com");
    }
}

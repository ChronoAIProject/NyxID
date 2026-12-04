use chrono::{Duration, Utc};
use mongodb::{Database, bson::doc, options::WriteConcern};

use super::{
    FindOrCreateUserResult, SocialProfile, SocialProvider, find_or_create_user_with_invite,
};
use crate::{
    crypto::token::hash_token,
    errors::{AppError, AppResult},
    models::{
        invite_code,
        social_invite_flow::{COLLECTION_NAME, SocialInviteFlow},
    },
    services::{feature_flag_service, invite_code_service},
};

pub(crate) const STATE_PREFIX: &str = "invite1_";

pub(crate) enum SignupInvite {
    None,
    LegacyCode(String),
    Bound(Option<String>),
}

pub(crate) async fn start(
    db: &Database,
    state: &str,
    provider: SocialProvider,
    origin: &str,
    code: &str,
) -> AppResult<()> {
    #[derive(serde::Deserialize)]
    struct InviteId {
        #[serde(rename = "_id")]
        id: String,
    }
    let invite = db
        .collection::<InviteId>(invite_code::COLLECTION_NAME)
        .find_one(doc! {"code": invite_code_service::normalize_code(code)})
        .projection(doc! {"_id": 1})
        .await?;
    let flow = SocialInviteFlow {
        id: uuid::Uuid::new_v4().to_string(),
        state_hash: hash_token(state),
        provider: provider.as_str().into(),
        callback_origin: origin.into(),
        invite_id: invite.map(|i| i.id),
        expires_at: Utc::now()
            + Duration::seconds(crate::services::mobile_social_service::FLOW_SECONDS),
    };
    db.collection::<SocialInviteFlow>(COLLECTION_NAME)
        .insert_one(flow)
        .write_concern(WriteConcern::majority())
        .await?;
    Ok(())
}

pub(crate) async fn consume(
    db: &Database,
    state: &str,
    provider: SocialProvider,
    origin: &str,
) -> AppResult<Option<SignupInvite>> {
    let flow = db
        .collection::<SocialInviteFlow>(COLLECTION_NAME)
        .find_one_and_delete(doc! {
            "state_hash": hash_token(state), "provider": provider.as_str(),
            "callback_origin": origin, "$expr": {"$gt": ["$expires_at", "$$NOW"]},
        })
        .write_concern(WriteConcern::majority())
        .await?;
    Ok(flow.map(|f| SignupInvite::Bound(f.invite_id)))
}

pub(crate) async fn resolve_user(
    db: &Database,
    profile: &SocialProfile,
    invite: SignupInvite,
) -> AppResult<FindOrCreateUserResult> {
    if !feature_flag_service::invitation_code_required(db).await? {
        return super::find_or_create_user(db, profile, true).await;
    }
    let reservation = match invite {
        SignupInvite::None => Err(AppError::SocialAuthRegistrationClosed),
        SignupInvite::Bound(None) => Err(AppError::InviteCodeInvalid),
        SignupInvite::Bound(Some(id)) => {
            invite_code_service::reserve_invite_id(db, &id, &profile.email).await
        }
        SignupInvite::LegacyCode(code) => {
            invite_code_service::reserve_invite_code(db, &code, &profile.email).await
        }
    };
    // A returning or linked user needs no invitation, even if the supplied code expired.
    let outcome = find_or_create_user_with_invite(
        db,
        profile,
        reservation.is_ok(),
        reservation.as_ref().ok(),
    )
    .await;
    match (reservation, outcome) {
        (Err(reason), Err(AppError::SocialAuthRegistrationClosed)) => Err(reason),
        (Ok(reservation), outcome) if !outcome.as_ref().is_ok_and(|o| o.was_newly_created) => {
            invite_code_service::release_reservation(db, &reservation).await;
            outcome
        }
        (_, outcome) => outcome,
    }
}

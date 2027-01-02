//! Review a fixed set of connections without starting an OAuth redirect flow.
use chrono::Utc;
use jsonwebtoken::{Algorithm, Header, Validation, decode, encode};
use mongodb::{
    ClientSession, Database,
    bson::{self, Document, doc},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    audit_service::{AuditActor, required},
    consent_service::{self, grant_changed},
    erasure_admission,
    oauth_broker_service::caller,
    retired_service_service, security_effect_service, security_readiness_service as readiness,
    service_display, session_authority, transaction_service,
};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{consent::Consent, downstream_service, oauth_client, session, user},
    mw::auth::{AuthMethod, AuthUser, require_first_party_human},
};

pub(crate) mod after_press;
pub(crate) mod card;
pub(crate) mod cma;
pub(crate) mod page;

const AUDIENCE: &str = "nyxid/app-consent";
const TTL: i64 = 15 * 60;

#[derive(Clone, Copy)]
pub(crate) struct Browser {
    pub user: Uuid,
    pub sid: Uuid,
}

impl Browser {
    pub(crate) fn authenticated(auth: &AuthUser) -> AppResult<Self> {
        require_first_party_human(auth)?;
        if auth.auth_method != AuthMethod::Session {
            return Err(denied());
        }
        Ok(Self {
            user: auth.user_id,
            sid: auth.session_id.ok_or_else(denied)?,
        })
    }

    async fn check(self, db: &Database, tx: &mut ClientSession) -> AppResult<user::User> {
        let owner = self.user.to_string();
        let person = db
            .collection::<user::User>(user::COLLECTION_NAME)
            .find_one(
                doc! {"_id":&owner,"is_active":true,"platform_personal_deleting":{"$ne":true}},
            )
            .session(&mut *tx)
            .await?
            .filter(|u| u.user_type.is_person())
            .ok_or_else(denied)?;
        let filter = session_authority::authenticated(doc! {
            "_id":self.sid.to_string(),"user_id":&owner,"revoked":false,
            "expires_at":{"$gt":bson::DateTime::now()}
        });
        let sign_in = db
            .collection::<session::Session>(session::COLLECTION_NAME)
            .find_one(filter)
            .session(&mut *tx)
            .await?
            .ok_or_else(denied)?;
        if person.mfa_enabled && !session_authority::satisfies_mfa(&sign_in) {
            return Err(denied());
        }
        Ok(person)
    }
}

fn denied() -> AppError {
    AppError::Forbidden("Sign in with your personal browser session to review access".into())
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Service {
    id: String,
    name: String,
    slug: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    preselected: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    org_name: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Selection {
    client_id: String,
    client_name: String,
    caller_service_id: String,
    scopes: String,
    services: Vec<Service>,
    withdrawal: String,
    grant: Option<String>,
    #[serde(default)]
    replaces_all: bool,
    ends_machine_access: bool,
}

#[derive(Serialize, Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    sub: String,
    sid: Uuid,
    exp: i64,
    purpose: String,
    // A replacement can be retried only while its own write is still current.
    replacement_version: Option<Uuid>,
    selection: Selection,
}

#[derive(Serialize)]
pub(crate) struct Review {
    replaces_all: bool,
    ends_machine_access: bool,
    client_name: String,
    scopes: String,
    services: Vec<Service>,
    review: String,
}

async fn caller_target(
    db: &Database,
    tx: &mut ClientSession,
    client_id: &str,
) -> AppResult<(
    oauth_client::OauthClient,
    downstream_service::DownstreamService,
)> {
    readiness::require_serving(db, readiness::APP_CONSENT).await?;
    let client = db
        .collection::<oauth_client::OauthClient>(oauth_client::COLLECTION_NAME)
        .find_one(doc! {"_id":client_id, "is_active":true,"client_type":"confidential"})
        .session(&mut *tx)
        .await?
        .filter(|c| !matches!(c.client_secret_hash.as_str(), "" | "NONE"))
        .ok_or_else(grant_changed)?;
    caller::enabled(db, &client)
        .await
        .map_err(|error| match error {
            caller::Refusal::NotAllowed => grant_changed(),
            _ => AppError::OAuthAuthorityUnavailable,
        })?;
    let caller_service_id = client
        .caller_service_id
        .as_ref()
        .filter(|s| !s.is_empty())
        .ok_or_else(grant_changed)?;
    let service = db
        .collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .find_one(doc! {"_id":caller_service_id, "is_active":true})
        .session(&mut *tx)
        .await?
        .filter(|s| !retired_service_service::is_retired(s))
        .ok_or_else(grant_changed)?;

    Ok((client, service))
}

async fn selection(
    db: &Database,
    tx: &mut ClientSession,
    browser: Browser,
    client_id: &str,
    ids: &[String],
    for_page: bool,
) -> AppResult<(Selection, Option<Consent>)> {
    browser.check(db, tx).await?;
    let owner = browser.user.to_string();
    let (client, caller_service) = caller_target(db, tx, client_id).await?;
    let caller_service_id = caller_service.id;
    let scopes = consent_service::normalize_scope_string(caller::SCOPE);
    let keys: Vec<_> = ids.iter().map(String::as_str).collect();
    let displays = service_display::load_in_session(db, &owner, &keys, true, tx).await?;
    let mut services = Vec::new();
    let missing = || {
        if for_page {
            page::unavailable()
        } else {
            grant_changed()
        }
    };
    for id in ids {
        let row = displays
            .get(id)
            .filter(|s| !s.disabled)
            .ok_or_else(missing)?;
        let slug = row.slug.clone().ok_or_else(missing)?;
        let name = row.label.clone().unwrap_or_else(|| slug.clone());
        services.push(Service {
            id: id.clone(),
            name,
            slug,
            preselected: None,
            org_name: None,
        });
    }
    page::describe(
        db,
        tx,
        &owner,
        for_page.then_some(client.default_service_catalog_slugs.as_slice()),
        &displays,
        &mut services,
    )
    .await?;
    let fence = db
        .collection::<Document>(consent_service::REVOCATION_FENCES)
        .find_one(doc! {"_id":format!("{owner}:{client_id}")})
        .session(&mut *tx)
        .await?;
    let grant = db
        .collection::<Consent>(crate::models::consent::COLLECTION_NAME)
        .find_one(doc! {"user_id":&owner,"client_id":client_id})
        .session(&mut *tx)
        .await?
        .filter(|grant| grant.expires_at.is_none_or(|at| at > Utc::now()));
    let replaces_all = grant.as_ref().is_some_and(|g| g.allow_all_services);
    let selected = Selection {
        replaces_all,
        ends_machine_access: replaces_all
            && super::machine_external_grant_service::has_active_oauth_in_session(
                db, &owner, client_id, tx,
            )
            .await?,
        grant: grant
            .as_ref()
            .map(consent_service::fingerprint)
            .transpose()?,
        client_id: client.id,
        client_name: client.client_name,
        caller_service_id,
        scopes,
        services,
        withdrawal: consent_service::revocation_version(fence.as_ref())?,
    };
    Ok((selected, grant))
}

pub(crate) async fn prepare(
    state: &AppState,
    browser: Browser,
    client: &str,
    ids: &[String],
    purpose: &str,
) -> AppResult<Review> {
    let selection = read_selection(state, browser, client, ids, false).await?;
    sign(state, browser, purpose, selection)
}

async fn read_selection(
    state: &AppState,
    browser: Browser,
    client: &str,
    ids: &[String],
    for_page: bool,
) -> AppResult<Selection> {
    if client.is_empty()
        || client.len() > 128
        || ids.len() > 100
        || ids
            .iter()
            .any(|id| id.len() != 36 || Uuid::parse_str(id).is_err())
    {
        return Err(AppError::ValidationError(
            "Select an app and up to 100 connected services".into(),
        ));
    }
    let ids = consent_service::normalize_service_ids(ids);
    let mut tx = state.db.client().start_session().await?;
    tx.start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .await?;
    let (selection, _) = selection(&state.db, &mut tx, browser, client, &ids, for_page).await?;
    tx.abort_transaction().await?;
    Ok(selection)
}

fn sign(
    state: &AppState,
    browser: Browser,
    purpose: &str,
    selection: Selection,
) -> AppResult<Review> {
    let claims = Claims {
        iss: state.config.jwt_issuer.clone(),
        aud: AUDIENCE.into(),
        sub: browser.user.to_string(),
        sid: browser.sid,
        exp: Utc::now().timestamp() + TTL,
        purpose: purpose.into(),
        replacement_version: selection.replaces_all.then(Uuid::new_v4),
        selection,
    };
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(state.jwt_keys.kid.clone());
    let review = encode(&header, &claims, &state.jwt_keys.encoding)
        .map_err(|_| AppError::OAuthAuthorityUnavailable)?;
    let Selection {
        replaces_all,
        ends_machine_access,
        client_name,
        scopes,
        services,
        ..
    } = claims.selection;
    Ok(Review {
        replaces_all,
        ends_machine_access,
        client_name,
        scopes,
        services,
        review,
    })
}

pub(crate) struct Approval {
    claims: Claims,
    require_unchanged_grant: bool,
    page_choices: Option<Vec<String>>,
}

pub(crate) fn verify(
    state: &AppState,
    browser: Browser,
    purpose: &str,
    token: &str,
) -> AppResult<Approval> {
    let mut validation = Validation::new(Algorithm::RS256);
    validation.set_issuer(&state.config.accepted_jwt_issuers());
    validation.set_audience(&[AUDIENCE]);
    validation.leeway = 0;
    let claims = decode::<Claims>(
        token,
        state
            .jwt_keys
            .decoding_key(token)
            .map_err(|_| grant_changed())?,
        &validation,
    )
    .map_err(|_| grant_changed())?
    .claims;
    if claims.sub != browser.user.to_string()
        || claims.sid != browser.sid
        || claims.purpose != purpose
    {
        return Err(grant_changed());
    }
    Ok(Approval {
        claims,
        require_unchanged_grant: false,
        page_choices: None,
    })
}

impl Approval {
    pub(crate) async fn commit(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        actor: &AuditActor,
    ) -> AppResult<()> {
        let claims = &self.claims;
        let reviewed = &claims.selection;
        let owner = &claims.sub;
        if actor.user_id != *owner || claims.exp <= Utc::now().timestamp() {
            return Err(grant_changed());
        }
        let browser = Browser {
            user: owner.parse().map_err(|_| grant_changed())?,
            sid: claims.sid,
        };
        let client = &reviewed.client_id;
        let mut ids: Vec<_> = reviewed.services.iter().map(|s| s.id.clone()).collect();
        // Serialize first approvals, withdrawals, account erasure and changes
        // to the app setting before reading the grant in this transaction.
        erasure_admission::fence_in_session(db, owner, tx).await?;
        if db
            .collection::<Document>(oauth_client::COLLECTION_NAME)
            .update_one(
                doc! {"_id":client,"caller_service_id":&reviewed.caller_service_id},
                doc! {"$set":{"oauth_issuance_fence":Uuid::new_v4().to_string()}},
            )
            .session(&mut *tx)
            .await?
            .matched_count
            != 1
        {
            return Err(grant_changed());
        }
        // Recheck the entire proposal, including unchecked services, before
        // applying the owner's choices.
        let (mut current, live) =
            selection(db, tx, browser, client, &ids, self.page_choices.is_some()).await?;
        if let Some(choices) = &self.page_choices {
            ids = page::selected(&reviewed.services, choices)?;
        }
        let changed = if reviewed.replaces_all {
            if ids.is_empty() {
                return Err(grant_changed());
            }
            let version = claims.replacement_version.ok_or_else(grant_changed)?;
            let grant = live.as_ref().ok_or_else(grant_changed)?;
            if !current.replaces_all && !self.require_unchanged_grant {
                // Only the page can replay a completed replacement. An
                // independent edit to the same list has a different version.
                current.replaces_all = true;
                current.ends_machine_access = reviewed.ends_machine_access;
                current.grant.clone_from(&reviewed.grant);
                if current == *reviewed
                    && grant.write_version == Some(version.to_string())
                    && grant.allowed_service_ids.as_ref() == Some(&ids)
                {
                    return Ok(());
                }
                return Err(grant_changed());
            }
            if current != *reviewed {
                return Err(grant_changed());
            }
            consent_service::replace_all_in_session(
                db,
                tx,
                grant,
                &reviewed.scopes,
                ids.clone(),
                version,
            )
            .await?;
            // Ordinary broker handles check the revision. Caller handles follow
            // changes within one consent ID, so end those here as well. This
            // is not a withdrawal and must not advance the app-key cutoff.
            caller::end_matching(db, tx, doc! {"client_id":client, "user_id":owner}).await?;
            true
        } else {
            // A plain Allow can never authorize narrowing an unrestricted grant.
            let grant_changed_since_review = current.grant != reviewed.grant;
            current.grant.clone_from(&reviewed.grant);
            if current != *reviewed {
                return Err(grant_changed());
            }
            self.extend(db, tx, &ids, grant_changed_since_review)
                .await?
        };
        if changed {
            let intent = required::intent(
                Some(actor),
                "oauth_consent_granted",
                Some(serde_json::json!({
                    "client_id":client, "scope":reviewed.scopes,"allowed_service_ids_count":ids.len(),
                    "allow_all_services":false, "replaces_all":reviewed.replaces_all
                })),
            )?;
            security_effect_service::enqueue_in_session(db, tx, &[intent]).await?;
        }
        Ok(())
    }

    async fn extend(
        &self,
        db: &Database,
        tx: &mut ClientSession,
        ids: &[String],
        grant_changed_since_review: bool,
    ) -> AppResult<bool> {
        let reviewed = &self.claims.selection;
        let owner = &self.claims.sub;
        let client = &reviewed.client_id;
        let (grant, changed) = consent_service::union_in_session(
            db,
            tx,
            owner,
            client,
            &reviewed.scopes,
            false,
            Some(ids),
            None,
            None,
            Some(&reviewed.withdrawal),
        )
        .await?;
        // The ordinary union treats missing and empty lists as equivalent.
        // The exchange requires a recorded selection even for zero services.
        // Keep the original revision and expiry for this representation change.
        let changed = if !changed && grant.allowed_service_ids.is_none() {
            if grant.allow_all_services || !ids.is_empty() {
                return Err(grant_changed());
            }
            let result = db
                .collection::<Document>(crate::models::consent::COLLECTION_NAME)
                .update_one(
                    consent_service::version_filter(&grant),
                    doc! {"$set":{
                        "allowed_service_ids":[],"write_version":Uuid::new_v4().to_string()
                    }},
                )
                .session(&mut *tx)
                .await?;
            if result.matched_count != 1 {
                return Err(grant_changed());
            }
            true
        } else {
            changed
        };
        // A simultaneous or repeated approval may already cover the whole
        // selection. Any further change needs a review of the live grant.
        // Creation also authorizes a separate action. A changed grant
        // always needs a new look before starting a new job or action.
        if (changed || self.require_unchanged_grant) && grant_changed_since_review {
            return Err(grant_changed());
        }
        Ok(changed)
    }
}

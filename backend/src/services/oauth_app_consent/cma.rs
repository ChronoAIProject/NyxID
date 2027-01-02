//! CMA owns the creation requirements. Resolve the same list for every
//! surface; never infer a grant from a connection error or caller input.
use super::*;
use crate::services::{
    assistant_cma_admission::valid_access_services,
    assistant_continuation::canonical_digest,
    catalog_service,
    user_service_service::{self, CredentialSource},
};
use futures::TryStreamExt;
use serde_json::{Value, json};

pub(crate) async fn registration(db: &Database, catalog: &str) -> AppResult<Option<String>> {
    let rows: Vec<Document> = db
        .collection(oauth_client::COLLECTION_NAME)
        .find(doc! {"caller_service_id":catalog,"is_active":true,"client_key_renewal_enabled":true})
        .projection(doc! {"_id":1})
        .limit(2)
        .await?
        .try_collect()
        .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    // Keep the original creation and sign-in flow while older readers serve.
    match readiness::require_serving_all(
        db,
        &[
            readiness::CLIENT_KEY_RENEWAL,
            readiness::CALLER_BINDINGS,
            readiness::APP_CONSENT,
        ],
    )
    .await
    {
        Ok(()) => {}
        Err(AppError::SecurityReadinessUnavailable) => return Ok(None),
        Err(e) => return Err(e),
    }
    match rows.as_slice() {
        [app] => Ok(Some(
            app.get_str("_id").map_err(|_| grant_changed())?.into(),
        )),
        _ => Err(grant_changed()),
    }
}

/// CMA can use its existing browser sign-in until it explicitly asks for
/// consent. This check never authorizes an exchange or a grant change.
pub(crate) async fn unrestricted(db: &Database, owner: &str, client: &str) -> AppResult<bool> {
    let db = transaction_service::durable_database(db);
    Ok(consent_service::check_consent(&db, owner, client, "")
        .await?
        .is_some_and(|grant| grant.allow_all_services))
}

pub(super) enum Connections {
    Ready(Vec<String>),
    Unavailable(String),
}

/// Preserve input order for the creation stamp. Report only the requested
/// name, never the reason or a connection found outside the owner's scope.
pub(super) async fn resolve_connections(
    db: &Database,
    owner: &str,
    slugs: &[String],
) -> AppResult<Connections> {
    if slugs.is_empty() {
        return Ok(Connections::Ready(vec![]));
    }
    let memberships =
        crate::services::org_service::list_memberships_for_member(db, owner, false).await?;
    // Inactive matches are negative evidence only. A direct inactive
    // connection blocks alias fallback and cannot enter the review.
    let rows = user_service_service::list_user_services_with_sources_and_memberships(
        db,
        owner,
        false,
        true,
        &memberships,
    )
    .await?;
    let mut ids = Vec::new();
    for slug in slugs {
        // Same precedence as CMA: exact ID, personal slug, organization
        // slug, then an unambiguous catalog alias. Never skip a disabled
        // direct match to pick a different connection.
        let exact = rows.iter().find(|r| r.service.id == *slug);
        if exact.is_none() && slug.len() == 36 && Uuid::parse_str(slug).is_ok() {
            return Ok(Connections::Unavailable(slug.clone()));
        }
        let direct = exact
            .or_else(|| {
                rows.iter()
                    .find(|r| r.service.slug == *slug && r.service.user_id == owner)
            })
            .or_else(|| rows.iter().find(|r| r.service.slug == *slug));
        let row = if let Some(row) = direct {
            row
        } else {
            let service = match catalog_service::get_downstream_service_by_slug(db, slug, owner)
                .await
            {
                Ok(service) => service,
                Err(AppError::NotFound(_)) => return Ok(Connections::Unavailable(slug.clone())),
                Err(e) => return Err(e),
            };
            let mut matches = rows
                .iter()
                .filter(|r| r.service.catalog_service_id.as_ref() == Some(&service.id));
            let Some(row) = matches.next() else {
                return Ok(Connections::Unavailable(slug.clone()));
            };
            if matches.next().is_some() {
                return Ok(Connections::Unavailable(slug.clone()));
            }
            row
        };
        if !row.service.is_active
            || matches!(&row.source, CredentialSource::Org { allowed: false, .. })
        {
            return Ok(Connections::Unavailable(slug.clone()));
        }
        ids.push(row.service.id.clone());
    }
    Ok(Connections::Ready(ids))
}

/// Only an interactive review may create personal connections. Rechecks
/// at approval and dispatch use the connections that already exist.
#[derive(Clone, Copy)]
pub(crate) enum Lookup<'a> {
    Review(&'a AppState, Browser),
    Existing(&'a Database, &'a str),
}

impl Lookup<'_> {
    pub(crate) fn owner(self) -> String {
        match self {
            Self::Review(_, browser) => browser.user.to_string(),
            Self::Existing(_, owner) => owner.to_owned(),
        }
    }
}

/// Call only after read_selection has checked this browser and app.
pub(super) async fn retry_for_review(
    state: &AppState,
    browser: Browser,
    names: &[String],
) -> AppResult<Connections> {
    let owner = browser.user.to_string();
    if let Err(err) = Box::pin(
        crate::services::unified_key_service::auto_provision_personal_services(&state.db, &owner),
    )
    .await
    {
        tracing::warn!(
            reason = err.error_key(),
            "OAuth consent provisioning failed, matching existing connections"
        );
    }
    resolve_connections(&state.db, &owner, names).await
}

/// Only use the configured frontend and the owner's current quota. The
/// rejection body cannot choose a URL, client or set of connections.
pub(crate) fn review_url(frontend: &str, client: &str, quota: &Value) -> Option<String> {
    let services: Vec<String> =
        serde_json::from_value(quota["sandbox_creation_services"].clone()).ok()?;
    if !valid_access_services(&services) || !services.is_sorted() {
        return None;
    }
    let mut url = url::Url::parse(frontend)
        .ok()?
        .join("/oauth-consent")
        .ok()?;
    url.query_pairs_mut().append_pair("app", client);
    for service in services {
        url.query_pairs_mut().append_pair("service", &service);
    }
    Some(url.to_string())
}

pub(crate) struct Plan {
    client: String,
    catalog: String,
    ids: Vec<String>,
    pub stamp: String,
}

impl Plan {
    pub(crate) async fn resolve(
        lookup: Lookup<'_>,
        catalog: String,
        client: String,
        deployment: &str,
        quota: &Value,
    ) -> AppResult<Self> {
        Self::resolve_with(lookup, catalog, client, deployment, quota, |_| {
            grant_changed()
        })
        .await
    }

    pub(super) async fn resolve_with(
        lookup: Lookup<'_>,
        catalog: String,
        client: String,
        deployment: &str,
        quota: &Value,
        missing: fn(&str) -> AppError,
    ) -> AppResult<Self> {
        let slugs: Vec<String> = serde_json::from_value(quota["sandbox_creation_services"].clone())
            .map_err(|_| grant_changed())?;
        if !valid_access_services(&slugs) || !slugs.is_sorted() {
            return Err(grant_changed());
        }
        let owner = lookup.owner();
        let db = match lookup {
            Lookup::Review(state, _) => &state.db,
            Lookup::Existing(db, _) => db,
        };
        let mut connections = resolve_connections(db, &owner, &slugs).await?;
        if let Connections::Unavailable(_) = connections
            && let Lookup::Review(state, browser) = lookup
        {
            let checked = Box::pin(read_selection(state, browser, &client, &[], false)).await?;
            if checked.caller_service_id != catalog {
                return Err(grant_changed());
            }
            connections = Box::pin(retry_for_review(state, browser, &slugs)).await?;
        }
        let ids = match connections {
            Connections::Ready(ids) => ids,
            Connections::Unavailable(slug) => return Err(missing(&slug)),
        };
        // Include the mapping as well as the sorted set: two slugs may
        // exchange connections without changing the set of IDs.
        let stamp = canonical_digest(&json!([
            "cma-creation",
            owner,
            catalog,
            client,
            deployment,
            slugs,
            ids
        ]));
        Ok(Self {
            client,
            catalog,
            ids: consent_service::normalize_service_ids(&ids),
            stamp,
        })
    }

    fn purpose(&self, parent: &str) -> String {
        canonical_digest(&json!(["cma-consent", self.stamp, parent]))
    }

    // One snapshot for the entire page. Only the purpose changes between parents.
    pub(crate) async fn offer(
        &self,
        state: &AppState,
        browser: Browser,
        choices: &mut [Value],
    ) -> AppResult<()> {
        let selection = read_selection(state, browser, &self.client, &self.ids, false).await?;
        if selection.caller_service_id != self.catalog || selection.replaces_all {
            return Err(grant_changed());
        }
        for choice in choices {
            if let Some(parent) = choice["review"].as_str() {
                let review = sign(state, browser, &self.purpose(parent), selection.clone())?;
                choice["consent"] = json!(review);
            }
        }
        Ok(())
    }

    pub(crate) async fn review(
        &self,
        state: &AppState,
        browser: Browser,
        parent: &str,
    ) -> AppResult<Review> {
        prepare(
            state,
            browser,
            &self.client,
            &self.ids,
            &self.purpose(parent),
        )
        .await
    }

    pub(crate) fn verify(
        &self,
        state: &AppState,
        browser: Browser,
        parent: &str,
        token: &str,
    ) -> AppResult<Approval> {
        let mut approval = verify(state, browser, &self.purpose(parent), token)?;
        approval.require_unchanged_grant = true;
        let reviewed = &approval.claims.selection;
        if reviewed.client_id != self.client
            || reviewed.caller_service_id != self.catalog
            || !reviewed.services.iter().map(|s| &s.id).eq(&self.ids)
        {
            return Err(grant_changed());
        }
        Ok(approval)
    }

    pub(crate) async fn covered(&self, db: &Database, owner: &str) -> AppResult<bool> {
        use crate::models::consent;
        let grant = db
            .collection::<consent::Consent>(consent::COLLECTION_NAME)
            .find_one(doc! {"user_id":owner,"client_id":&self.client})
            .await?;
        Ok(grant.is_some_and(|g| {
            !g.allow_all_services
                && g.expires_at.is_none_or(|e| e > Utc::now())
                && caller::covers_scopes(&g.scopes)
                && g.allowed_service_ids
                    .is_some_and(|ids| self.ids.iter().all(|id| ids.contains(id)))
        }))
    }
}

use crate::{
    models::{assistant_cma_creation as journal, assistant_cma_sandbox as sandbox},
    services::{
        assistant_cma_gateway::{CatalogCmaGateway, workspace},
        assistant_cma_sandbox_service as sandboxes,
    },
};

/// The same accepted operation is visible on the Sandbox page and in chat.
/// This decision only grants access. Existing lifecycle observers keep polling.
pub(crate) struct Waiting {
    plan: Plan,
    purpose: String,
    parent: Document,
    creation: Document,
}

impl Waiting {
    pub(crate) async fn load(
        state: &AppState,
        browser: Browser,
        id: &str,
        generation: i64,
        preparing: bool,
    ) -> AppResult<Self> {
        let db = &state.db;
        let owner = browser.user.to_string();
        let row = sandboxes::get_owned(db, &owner, id).await?;
        sandboxes::require_generation(&row, generation)?;
        let catalog = &row.cma_service_id;
        let client = registration(db, catalog).await?.ok_or_else(grant_changed)?;
        let op = row.operation_id.as_deref().ok_or_else(grant_changed)?;
        let gateway = CatalogCmaGateway::for_service(state, catalog);
        let deployment = workspace::deployment(&gateway, &owner)
            .await
            .map_err(|_| grant_changed())?;
        let mut creation = doc! {"user_id":&owner,"cma_service_id":catalog,"deployment_fingerprint":&deployment,
        "sandbox_ref_id":id,"sandbox_generation":generation,"creates_sandbox":true,
        "method":"POST","path":"/api/v1/agents","operation_id":op,"idempotency_key":&row.idempotency_key,
        "waiting_for_cma_credentials":true,"cma_agent_id":null,"cma_sandbox_id":null,
        "submission_state":{"$nin":["confirmed","confirmed_not_created"]}};
        let job = db
            .collection::<journal::AssistantCmaCreation>(journal::COLLECTION_NAME)
            .find_one(creation.clone())
            .projection(doc! {"request_ciphertext":0,"covered_key":0})
            .await?
            .ok_or_else(grant_changed)?;
        if row.retire_requested_at.is_some()
            || !matches!(
                sandboxes::dto_with_creation(db, &row, &job)
                    .await
                    .setup_requirement,
                Some(sandboxes::SandboxSetupRequirement::CmaConsent { .. })
            )
        {
            return Err(grant_changed());
        }
        creation.insert("_id", &job.id);
        let mut parent = sandboxes::observation_filter(&row);
        parent.insert("operation_id", op);
        let purpose = canonical_digest(&json!([
            "sandbox-wait",
            id,
            generation,
            op,
            job.id,
            job.request_hash
        ]));
        let quota = gateway.creation_quota(&owner).await?;
        let lookup = if preparing {
            Lookup::Review(state, browser)
        } else {
            Lookup::Existing(db, &owner)
        };
        let plan = Plan::resolve(lookup, catalog.clone(), client, &deployment, &quota).await?;
        Ok(Self {
            plan,
            purpose,
            parent,
            creation,
        })
    }

    pub(crate) async fn review(&self, state: &AppState, browser: Browser) -> AppResult<Review> {
        self.plan.review(state, browser, &self.purpose).await
    }

    pub(crate) async fn allow(
        &self,
        state: &AppState,
        browser: Browser,
        proof: &str,
        actor: &AuditActor,
    ) -> AppResult<after_press::Press> {
        let approval = self.plan.verify(state, browser, &self.purpose, proof)?;
        let db = &state.db;
        transaction_service::run_db_only(
            db,
            &(db, self, &approval, actor),
            |tx, &(db, waiting, approval, actor)| {
                Box::pin(async move {
                    for (collection, filter) in [
                        (sandbox::COLLECTION_NAME, &waiting.parent),
                        (journal::COLLECTION_NAME, &waiting.creation),
                    ] {
                        if db
                            .collection::<Document>(collection)
                            .find_one(filter.clone())
                            .projection(doc! {"_id":1})
                            .session(&mut *tx)
                            .await?
                            .is_none()
                        {
                            return Err(grant_changed());
                        }
                    }
                    approval.commit(db, tx, actor).await
                })
            },
        )
        .await?;
        Ok(approval.after_press())
    }
}

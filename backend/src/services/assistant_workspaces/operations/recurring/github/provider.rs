//! Private setup transport. No model, catalog endpoint or caller-supplied
//! path, headers, callback, event selection or body enters this interface.
use super::*;
use crate::{
    errors::AppResult,
    models::{downstream_service as catalog, user_api_key, user_service},
    services::{
        assistant_service_execution::HttpEgressGuard,
        billing::route_inventory::BillingEgressPermit, destination_routing, execution_authority,
        mcp_service::github::job_log::api_origin, proxy_authorization::CanonicalPath,
        proxy_service as proxy,
    },
};
use bson::{Document, doc};
use futures::TryStreamExt;
use reqwest::Method;

const PERMISSION: Error = Error::Reason(StatusCode::FORBIDDEN, "github_webhooks");
const UNCERTAIN: Error = Error::Reason(StatusCode::SERVICE_UNAVAILABLE, "github_delivery");

fn binding(r: &proxy::UserServiceResolution) -> Result<String> {
    let t = &r.target;
    if !matches!(
        r.catalog_service_slug.as_deref(),
        Some("api-github" | "api-github-pat")
    ) || !t.catalog_is_public
        || !api_origin(&t.base_url)
        || r.node_id.is_some()
        || r.org_routing.is_some()
        || r.pool_selection.is_some()
        || r.master_credential
        || !r.has_server_credential
        || r.api_key_id.is_none()
        || t.auth_method != "bearer"
        || !t.auth_key_name.eq_ignore_ascii_case("authorization")
        || t.service.service_type != "http"
        || !t.service.destination_targets.is_empty()
        || t.service.token_exchange_config.is_some()
        || t.service.forward_access_token
        || t.service.identity_propagation_mode != "none"
        || t.service.inject_delegation_token
        || !t.user_service_default_headers.is_empty()
        || !t.catalog_default_headers.configured().is_empty()
        || t.apex_binding.is_some()
        || t.target_id.is_some()
    {
        return Err(Error::Refused);
    }
    Ok(canonical_digest(&json!([
        r.catalog_service_slug,
        t.service.id,
        execution_authority::build_projection(r, None, vec![])
    ])))
}

async fn snapshot(state: &AppState, owner: &str, id: &str) -> Result<String> {
    let r = Box::pin(proxy::read_proxy_authority_snapshot_by_user_service_id(
        &state.db,
        &state.encryption_keys,
        owner,
        id,
        None,
    ))
    .await?
    .ok_or(Error::Changed)?;
    let digest = binding(&r)?;
    if state
        .db
        .collection::<Document>(user_api_key::COLLECTION_NAME)
        .find_one(doc! {"_id":r.api_key_id,"user_id":owner,"status":"active"})
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Err(Error::Refused);
    }
    Ok(format!("{id}.{digest}"))
}

pub(in crate::services::assistant_workspaces::operations) async fn connections(
    state: &AppState,
    person: Person,
) -> Result<Value> {
    let owner = person.user.to_string();
    person.check(state).await?;
    require(state, &owner).await?;
    let ids = state
        .db
        .collection::<Document>(catalog::COLLECTION_NAME)
        .distinct(
            "_id",
            doc! {"is_active":true,"slug":{"$in":["api-github","api-github-pat"]}},
        )
        .await?;
    let filter = doc! {
        "user_id": &owner, "is_active": true, "deleted_at": null,
        "catalog_service_id": {"$in": ids}, "node_id": null,
        "credential_binding": {"$ne": "platform"},
    };
    let mut rows = state
        .db
        .collection::<Document>(user_service::COLLECTION_NAME)
        .find(filter)
        .projection(doc! {"slug": 1})
        .sort(doc! {"slug": 1})
        .limit(51)
        .await?;
    let mut choices = vec![];
    while let Some(row) = rows.try_next().await? {
        if choices.len() == 50 {
            return Err(Error::Unavailable);
        }
        if let (Ok(id), Ok(name)) = (row.get_str("_id"), row.get_str("slug"))
            && !team::looks_secret(name)
            && let Ok(reference) = snapshot(state, &owner, id).await
        {
            choices.push(json!({"connection":reference,"name":name}));
        }
    }
    person.check(state).await?;
    Ok(json!({"items":choices}))
}

pub(crate) struct Dispatch<'a> {
    state: &'a AppState,
    person: Person,
    id: &'a str,
    reference: &'a str,
}

impl Dispatch<'_> {
    pub(crate) async fn revalidate(&self) -> AppResult<()> {
        let owner = self.person.user.to_string();
        self.person.revalidate(self.state).await?;
        if !matches!(enabled(self.state, &owner).await, Ok(true))
            || !snapshot(self.state, &owner, self.id)
                .await
                .is_ok_and(|current| current == self.reference)
        {
            return Err(AppError::Forbidden("The GitHub connection changed.".into()));
        }
        Ok(())
    }
}

pub(in crate::services::assistant_workspaces::operations::recurring) struct Hooks<'a> {
    dispatch: Dispatch<'a>,
    permit: BillingEgressPermit,
    path: String,
}

#[derive(Deserialize)]
pub(super) struct Webhook {
    id: u64,
    config: Config,
    #[serde(default)]
    active: bool,
    #[serde(default)]
    events: Vec<String>,
}
#[derive(Deserialize)]
struct Config {
    url: Option<String>,
    content_type: Option<String>,
    insecure_ssl: Option<String>,
}

impl Webhook {
    pub(super) fn matches(&self, url: &str) -> bool {
        self.config.url.as_deref() == Some(url)
    }
    pub(super) fn ready(&self) -> bool {
        self.active
            && self.events == ["issues"]
            && self.config.content_type.as_deref() == Some("json")
            && self.config.insecure_ssl.as_deref() == Some("0")
    }
}

impl<'a> Hooks<'a> {
    pub(in crate::services::assistant_workspaces::operations::recurring) async fn open(
        state: &'a AppState,
        person: Person,
        repo: &str,
        hook: &'a Hook,
    ) -> Result<Self> {
        let permit = hook.permit.ok_or(Error::Refused)?;
        let reference = hook.connection.as_deref().ok_or(Error::Invalid)?;
        let id = if reference == "manual" {
            let available = connections(state, person).await?;
            if available["items"]
                .as_array()
                .is_none_or(|items| !items.is_empty())
            {
                return Err(Error::Changed);
            }
            ""
        } else {
            let (id, _) = reference.rsplit_once('.').ok_or(Error::Invalid)?;
            if Uuid::parse_str(id).is_err() {
                return Err(Error::Invalid);
            }
            id
        };
        let dispatch = Dispatch {
            state,
            person,
            id,
            reference,
        };
        if !id.is_empty() {
            dispatch.revalidate().await.map_err(|_| Error::Changed)?;
        }
        Ok(Self {
            dispatch,
            permit,
            path: format!("/repos/{repo}/hooks"),
        })
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        query: Option<&str>,
        body: Option<Vec<u8>>,
    ) -> Result<reqwest::Response> {
        let d = &self.dispatch;
        if d.id.is_empty() {
            return Err(PERMISSION);
        }
        d.revalidate().await.map_err(|_| Error::Changed)?;
        let state = d.state;
        let owner = d.person.user.to_string();
        let mut r = Box::pin(proxy::resolve_proxy_target_by_user_service_id(
            &state.db,
            &state.encryption_keys,
            &owner,
            d.id,
            None,
            None,
            proxy::ProxyExecutionContext::new(
                Some(&state.connection_expiry_notifier),
                state.platform_user_rate_limit,
            ),
        ))
        .await
        .map_err(|_| Error::Changed)?
        .ok_or(Error::Changed)?;
        if format!("{}.{}", d.id, binding(&r)?) != d.reference {
            return Err(Error::Changed);
        }
        let approved = destination_routing::resolve_target(
            &mut r.target,
            method.as_str(),
            &CanonicalPath::from_mcp_built(path)?,
            Some(None),
        )?;
        if approved != path.trim_start_matches('/') {
            return Err(Error::Refused);
        }
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/vnd.github+json"),
        );
        if body.is_some() {
            headers.insert(
                header::CONTENT_TYPE,
                header::HeaderValue::from_static("application/json"),
            );
        }
        let guard = HttpEgressGuard::for_workspace_hook(d);
        let response = proxy::forward_request_with_egress_guard(
            proxy::Redirects::Return,
            &r.target,
            method,
            &approved,
            query,
            headers,
            proxy::ProxyBody::Buffered(body.map(Into::into)),
            Vec::new().into(),
            vec![],
            None,
            &state.token_exchange_cache,
            &state.cloud_response_cache,
            Vec::new().into(),
            self.permit,
            Some(&guard),
        )
        .await
        .map_err(|_| UNCERTAIN)?;
        match response.status().as_u16() {
            403 if response.headers().contains_key(header::RETRY_AFTER)
                || response
                    .headers()
                    .get("x-ratelimit-remaining")
                    .is_some_and(|v| v == "0") =>
            {
                Err(Error::Busy)
            }
            401 | 403 => Err(PERMISSION),
            429 => Err(Error::Busy),
            _ => Ok(response),
        }
    }

    // Construct each page locally. An incomplete listing cannot prove absence.
    pub(super) async fn list(&self) -> Result<Vec<Webhook>> {
        let mut all = vec![];
        for page in 1..=10 {
            let query = format!("per_page=100&page={page}");
            let mut response = self
                .send(Method::GET, &self.path, Some(&query), None)
                .await?;
            match response.status().as_u16() {
                200 => {}
                404 => return Err(PERMISSION),
                _ => return Err(UNCERTAIN),
            }
            let mut bytes = vec![];
            while let Some(chunk) = response.chunk().await.map_err(|_| UNCERTAIN)? {
                if bytes.len() + chunk.len() > MAX_REPLY {
                    return Err(UNCERTAIN);
                }
                bytes.extend_from_slice(&chunk);
            }
            let rows: Vec<Webhook> = parse(&bytes)?;
            let count = rows.len();
            if count > 100 || rows.iter().any(|row| row.id == 0) {
                return Err(UNCERTAIN);
            }
            all.extend(rows);
            if count < 100 {
                return Ok(all);
            }
        }
        Err(UNCERTAIN)
    }

    pub(super) async fn remove(&self, hook: &Webhook) -> Result<()> {
        let path = format!("{}/{}", self.path, hook.id);
        let response = self.send(Method::DELETE, &path, None, None).await?;
        match response.status().as_u16() {
            204 | 404 => Ok(()),
            _ => Err(UNCERTAIN),
        }
    }

    pub(super) async fn install(&self, url: &str, secret: &str) -> Result<()> {
        let body = serde_json::to_vec(&json!({"name":"web","active":true,"events":["issues"],
            "config":{"url":url,"content_type":"json","insecure_ssl":"0","secret":secret}}))
        .map_err(|_| Error::Invalid)?;
        match self.send(Method::POST, &self.path, None, Some(body)).await {
            Ok(r) if r.status() == StatusCode::CREATED => return Ok(()),
            Ok(r) if r.status() == StatusCode::NOT_FOUND => return Err(PERMISSION),
            Err(e) if e != UNCERTAIN => return Err(e),
            _ => {}
        }
        // A lost reply or a duplicate response can mean the hook is live.
        // Never blindly replay a write.
        if self
            .list()
            .await
            .is_ok_and(|rows| rows.iter().any(|h| h.matches(url) && h.ready()))
        {
            Ok(())
        } else {
            Err(UNCERTAIN)
        }
    }
}

pub(super) fn missing_right(error: &Error) -> bool {
    *error == PERMISSION
}

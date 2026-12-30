//! Signed owner-only requests. The generic proxy and the chat gateway have no
//! route to the share API. Keep the fixed paths and response projections here.
use super::*;
use crate::{
    mw::auth::AuthUser,
    services::{
        assistant_workspaces::{Person, operations::Error},
        identity_service::PrincipalClaims,
    },
};
use reqwest::{Method, StatusCode};
use serde::de::DeserializeOwned;

type Result<T> = std::result::Result<T, Error>;
const NOT_READY: Error = Error::Reason(StatusCode::SERVICE_UNAVAILABLE, "cma_not_available");
pub(crate) const REFUSED: Error = Error::Reason(StatusCode::SERVICE_UNAVAILABLE, "cma_refused");
const SHARES: &str = "guild-shares";

pub(crate) struct Links<'a> {
    state: &'a AppState,
    person: Person,
    gateway: CatalogCmaGateway,
    owner: String,
    caller: PrincipalClaims,
    pub deployment: String,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Active,
    Cancelled,
    Closed,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Share {
    pub share_id: String,
    #[serde(skip_serializing)]
    pub guild_workspace_id: String,
    #[serde(skip_serializing)]
    pub current_agent_id: String,
    #[serde(skip_serializing)]
    pub agent_lineage: Vec<String>,
    pub mapping_version: u64,
    pub state: State,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    Revoked,
    Expired,
    ShareChanged,
    Exhausted,
    RemovedFromWorkspace,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Stopping,
    Done,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct End {
    pub reason: Reason,
    pub phase: Phase,
}

#[derive(Deserialize, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Active,
    Ended,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Access {
    Owner,
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Grant {
    pub grant_id: String,
    pub granted_at: DateTime<Utc>,
    #[serde(skip_serializing)]
    share_id: String,
    #[serde(skip_serializing)]
    agent_id: String,
    #[serde(skip_serializing)]
    guild_workspace_id: String,
    mapping_version: u64,
    access: Access,
    pub state: Status,
    pub end: Option<End>,
    pub expires_at: DateTime<Utc>,
    pub daily_limit: Option<u32>,
    pub total_limit: Option<u32>,
    pub used_today: u64,
    pub used_total: u64,
    pub resets_at: DateTime<Utc>,
}

#[derive(Deserialize)]
struct Page<T> {
    items: Vec<T>,
    next: Option<String>,
}

fn valid(s: &str) -> bool {
    validate_remote_id(s).is_ok()
}

impl Share {
    fn checked(self) -> Result<Self> {
        if valid(&self.share_id)
            && valid(&self.current_agent_id)
            && self.agent_lineage.len() <= 1024
            && self.agent_lineage.iter().all(|id| valid(id))
            && valid(&self.guild_workspace_id)
            && (1..=9_007_199_254_740_991).contains(&self.mapping_version)
        {
            Ok(self)
        } else {
            Err(Error::Unavailable)
        }
    }
}

impl Grant {
    // A reported active grant can be revoked even if we cannot use it.
    pub fn reported_active(&self) -> bool {
        self.state == Status::Active
    }
    pub fn permits_start(&self, share: &Share) -> bool {
        share.state == State::Active
            && self.reported_active()
            && self.access == Access::Owner
            && self.end.is_none()
    }
    pub fn renewable(&self) -> bool {
        self.ended()
            && self.access == Access::Owner
            && self.end.as_ref().is_some_and(|e| e.phase == Phase::Done)
    }
    pub fn unavailable(&self) -> bool {
        self.state == Status::Unknown
            || self.access == Access::Unknown
            || self.end.as_ref().is_some_and(|e| e.phase == Phase::Unknown)
    }
    pub fn ended(&self) -> bool {
        self.state == Status::Ended
    }
    pub fn stopping(&self) -> bool {
        self.end
            .as_ref()
            .is_some_and(|e| e.phase == Phase::Stopping)
    }
    fn checked(self, share: &Share) -> Result<Self> {
        if !valid(&self.grant_id)
            || self.share_id != share.share_id
            || self.guild_workspace_id != share.guild_workspace_id
            || !valid(&self.agent_id)
            || self.mapping_version == 0
            || self.mapping_version > share.mapping_version
            || (self.state != Status::Unknown && self.reported_active() != self.end.is_none())
            || (self.reported_active()
                && (self.agent_id != share.current_agent_id
                    || self.mapping_version != share.mapping_version))
        {
            return Err(Error::Unavailable);
        }
        Ok(self)
    }
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| Error::Unavailable)
}

fn gateway_error(e: CmaGatewayError) -> Error {
    match e {
        CmaGatewayError::ConfigurationRequired => NOT_READY,
        CmaGatewayError::InvalidRequest => Error::Invalid,
        CmaGatewayError::ResourceNotOwned | CmaGatewayError::Forbidden => Error::Refused,
        _ => Error::Unavailable,
    }
}

// A chat can check the rollout and read ordinary agent inventory without
// receiving a Links handle or a personal assertion.
pub(crate) async fn deployment(gateway: &CatalogCmaGateway, owner: &str) -> Result<String> {
    let (service, _, _) = gateway.resolve(owner).await.map_err(gateway_error)?;
    if !service.identity_include_principal {
        return Err(NOT_READY);
    }
    Ok(catalog_execution_fingerprint(&service))
}

impl<'a> Links<'a> {
    pub async fn open(state: &'a AppState, auth: &AuthUser) -> Result<Self> {
        let person = Person::authenticated(auth)?;
        let caller = PrincipalClaims::from_auth(auth);
        if !matches!(caller, PrincipalClaims::Person) {
            return Err(Error::Refused);
        }
        let gateway = CatalogCmaGateway::new(state);
        let owner = auth.user_id.to_string();
        let deployment = deployment(&gateway, &owner).await?;
        Ok(Self {
            state,
            person,
            gateway,
            owner,
            caller,
            deployment,
        })
    }

    async fn send(
        &self,
        method: Method,
        path: &[&str],
        cursor: Option<&str>,
        query: &[(&str, &str)],
        key: Option<&str>,
        body: Option<Value>,
    ) -> Result<(u16, Value)> {
        // Only this foreground session can authorize a call, including
        // later pages, read-back and compensation.
        self.person.revalidate(self.state).await?;
        let (response, _) = self
            .gateway
            .exchange(
                &self.owner,
                method,
                path,
                cursor,
                query,
                key,
                body.map(|v| v.to_string().into_bytes()),
                &self.caller,
            )
            .await
            .map_err(gateway_error)?;
        let status = response.status().as_u16();
        let body = bounded_body(response).await;
        let code = body.as_ref().ok().and_then(|v| v["code"].as_str());
        match (status, code) {
            (200 | 201, _) => Ok((status, body.map_err(gateway_error)?)),
            (404, _) | (403, Some("guild_share_owner_session_required")) => Err(NOT_READY),
            (409, _) => Err(Error::Changed),
            (400 | 401 | 403 | 422 | 503, _) => Err(REFUSED),
            _ => Err(Error::Unavailable),
        }
    }

    pub async fn agents(&self, cursor: Option<&str>, limit: usize) -> Result<CmaPage<CmaAgent>> {
        let (_, body) = self
            .send(
                Method::GET,
                &["api", "v1", "agents"],
                cursor,
                &[("limit", &limit.to_string())],
                None,
                None,
            )
            .await?;
        let page = parse_agents(&body, &self.owner).map_err(gateway_error)?;
        if cursor.is_some() && cursor == page.next_cursor.as_deref() {
            return Err(Error::Unavailable);
        }
        Ok(page)
    }

    pub async fn agent(&self, agent: &str) -> Result<CmaAgent> {
        let (_, body) = self
            .send(
                Method::GET,
                &["api", "v1", "agents", agent],
                None,
                &[],
                None,
                None,
            )
            .await?;
        let exact = parse_agent(&body, &self.owner, agent).map_err(gateway_error)?;
        if exact.owner_id.as_deref() != Some(self.owner.as_str()) {
            return Err(Error::Refused);
        }
        Ok(exact)
    }

    pub async fn shares(&self, workspace: &str) -> Result<Vec<Share>> {
        let mut found = Vec::new();
        let mut after = None;
        for _ in 0..10 {
            let (_, body) = self
                .send(
                    Method::GET,
                    &["api", "v1", SHARES],
                    after.as_deref(),
                    &[("limit", "100")],
                    None,
                    None,
                )
                .await?;
            let page: Page<Share> = decode(body)?;
            if page.items.len() > 100 {
                return Err(Error::Unavailable);
            }
            for share in page.items {
                if share.guild_workspace_id == workspace {
                    found.push(share.checked()?);
                }
            }
            let Some(next) = page.next else {
                return Ok(found);
            };
            if !valid(&next) || after.as_ref() == Some(&next) {
                break;
            }
            after = Some(next);
        }
        // An incomplete inventory is never evidence of an absent share.
        Err(Error::Unavailable)
    }

    pub async fn share(&self, id: &str) -> Result<Share> {
        let (_, body) = self
            .send(
                Method::GET,
                &["api", "v1", SHARES, id],
                None,
                &[],
                None,
                None,
            )
            .await?;
        let share: Share = decode(body)?;
        if share.share_id != id {
            return Err(Error::Unavailable);
        }
        share.checked()
    }

    pub async fn create(&self, workspace: &str, agent: &str) -> Result<(bool, Share)> {
        let (status, body) = self
            .send(
                Method::POST,
                &["api", "v1", SHARES],
                None,
                &[],
                None,
                Some(json!({"guild_workspace_id":workspace,"agent_id":agent})),
            )
            .await?;
        let share: Share = decode(body)?;
        if share.guild_workspace_id != workspace
            || share.current_agent_id != agent
            || share.state != State::Active
        {
            return Err(Error::Unavailable);
        }
        Ok((status == 201, share.checked()?))
    }

    pub async fn mapping(&self, share: &Share, restore: bool) -> Result<Share> {
        let action = if restore { "restore" } else { "cancel" };
        let (_, body) = self
            .send(
                Method::POST,
                &["api", "v1", SHARES, &share.share_id, action],
                None,
                &[],
                None,
                Some(json!({"expected_version":share.mapping_version})),
            )
            .await?;
        let next: Share = decode(body)?;
        if next.share_id != share.share_id
            || next.guild_workspace_id != share.guild_workspace_id
            || next.current_agent_id != share.current_agent_id
            || next.mapping_version != share.mapping_version + 1
            || next.state
                != if restore {
                    State::Active
                } else {
                    State::Cancelled
                }
        {
            return Err(Error::Unavailable);
        }
        next.checked()
    }

    pub async fn latest(&self, share: &Share) -> Result<Option<Grant>> {
        let (_, body) = self
            .send(
                Method::GET,
                &["api", "v1", SHARES, &share.share_id, "launch-grants"],
                None,
                &[("limit", "1")],
                None,
                None,
            )
            .await?;
        let mut page: Page<Grant> = decode(body)?;
        if page.items.len() > 1 || (page.items.is_empty() && page.next.is_some()) {
            return Err(Error::Unavailable);
        }
        page.items.pop().map(|g| g.checked(share)).transpose()
    }

    pub async fn grant(&self, share: &Share, expires: DateTime<Utc>, key: &str) -> Result<Grant> {
        let payload = json!({
            "expected_version": share.mapping_version,
            "access": "owner",
            "expires_at": expires
        });
        let path = ["api", "v1", SHARES, &share.share_id, "launch-grants"];
        let (_, body) = self
            .send(Method::POST, &path, None, &[], Some(key), Some(payload))
            .await?;
        let grant = decode::<Grant>(body)?.checked(share)?;
        if grant.expires_at != expires || !grant.permits_start(share) {
            return Err(Error::Unavailable);
        }
        Ok(grant)
    }

    pub async fn revoke(&self, share: &Share, id: &str) -> Result<Grant> {
        let (_, body) = self
            .send(
                Method::POST,
                &[
                    "api",
                    "v1",
                    SHARES,
                    &share.share_id,
                    "launch-grants",
                    id,
                    "revoke",
                ],
                None,
                &[],
                None,
                None,
            )
            .await?;
        let grant = decode::<Grant>(body)?.checked(share)?;
        if grant.grant_id != id || !grant.ended() {
            return Err(Error::Unavailable);
        }
        Ok(grant)
    }
}

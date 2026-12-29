use base64::{Engine, engine::general_purpose::STANDARD};
use http::{HeaderValue, Request, StatusCode, header};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AccessToken, Agent, AgentKey, Client, Endpoint, Error, NoAnswer, NyxId, Refusal, Service,
    nyxid::{About, name, read},
    tokens::details,
};

/// NyxID answers this many checks or people in one question.
const AT_ONCE: usize = 100;
/// NyxID refuses the whole question if one id in it is empty or longer.
const LONGEST_ID: usize = 128;
/// It has the form of an id, and nobody has it.
const NOBODY: &str = "00000000-0000-0000-0000-000000000000";

/// Whether NyxID takes it for an id.
fn is_id(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= LONGEST_ID
}

/// What NyxID says now about an access token that still counts.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct LiveToken {
    /// The person or service account.
    pub subject: String,
    /// The person's name now, if they let your client have the scope `profile`.
    pub name: Option<String>,
    /// Their roles in NyxID.
    pub roles: Vec<String>,
    /// Their groups in NyxID.
    pub groups: Vec<String>,
    /// Their permissions in NyxID.
    pub permissions: Vec<String>,
}

impl LiveToken {
    /// For your own tests. The other fields are empty until you set them.
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            name: None,
            roles: vec![],
            groups: vec![],
            permissions: vec![],
        }
    }
}

/// An agent key that counts, and what it may do in NyxID.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AgentKeyAnswer {
    /// Which key it is, and whose. The owner is not the caller.
    pub agent: Agent,
    /// The key's scopes.
    pub scopes: Vec<String>,
    /// The owner's permissions in NyxID.
    pub permissions: Vec<String>,
    /// When it stops to count, in seconds since 1970. None if it has no end.
    pub expires: Option<i64>,
}

impl AgentKeyAnswer {
    /// For your own tests. The other fields are empty until you set them.
    pub fn new(agent: Agent) -> Self {
        Self {
            agent,
            scopes: vec![],
            permissions: vec![],
            expires: None,
        }
    }
}

/// Whether somebody belongs to an organization.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Check {
    /// The organization's id.
    pub organization_id: String,
    /// The person's id.
    pub subject: String,
}

/// What somebody is in an organization.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// They may look.
    Viewer,
    /// They may work.
    Member,
    /// They may manage it.
    Admin,
}

/// A role as NyxID says it. One that this version does not know gives nothing.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Said {
    Viewer,
    Member,
    Admin,
    #[serde(other)]
    Unknown,
}

impl Said {
    fn role(self) -> Option<Role> {
        match self {
            Self::Viewer => Some(Role::Viewer),
            Self::Member => Some(Role::Member),
            Self::Admin => Some(Role::Admin),
            Self::Unknown => None,
        }
    }
}

/// What NyxID shares about a person or service account.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Profile {
    /// Their id.
    pub subject: String,
    /// Their name.
    pub name: Option<String>,
    /// Their email address.
    pub email: Option<String>,
    /// Whether NyxID has checked the address.
    pub email_verified: bool,
    /// The address of their picture.
    pub picture: Option<String>,
    /// Roles shared under the `roles` scope.
    pub roles: Vec<String>,
    /// Groups shared under the `groups` scope.
    pub groups: Vec<String>,
    /// Permissions shared under the `roles` scope.
    pub permissions: Vec<String>,
    /// Their organizations. None if NyxID does not tell this client, which is not the same as an empty
    /// list.
    pub organizations: Option<Vec<Membership>>,
}

impl Profile {
    /// For your own tests. The other fields are empty until you set them.
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            name: None,
            email: None,
            email_verified: false,
            picture: None,
            roles: vec![],
            groups: vec![],
            permissions: vec![],
            organizations: None,
        }
    }
}

/// One organization of a person.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Membership {
    /// The organization's id.
    pub organization_id: String,
    /// Its name, if NyxID tells this client.
    pub organization_name: Option<String>,
    /// What the person is there.
    pub role: Role,
}

impl Membership {
    /// For your own tests. The other fields are empty until you set them.
    pub fn new(organization_id: impl Into<String>, role: Role) -> Self {
        Self {
            organization_id: organization_id.into(),
            organization_name: None,
            role,
        }
    }
}

#[derive(Deserialize)]
struct Introspection {
    iss: Option<String>,
    active: bool,
    sub: Option<String>,
    #[serde(default, deserialize_with = "name")]
    name: Option<String>,
    token_type: Option<String>,
    scope: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    groups: Vec<String>,
    #[serde(default)]
    permissions: Vec<String>,
    aud: Option<String>,
    /// The id of an agent key.
    jti: Option<String>,
    exp: Option<i64>,
    org_id: Option<String>,
    authorization_details: Option<Value>,
}

impl NyxId {
    /// Asks NyxID whether an access token still counts at this moment. It does not if the person was
    /// disabled or took back what they allowed your client.
    ///
    /// It says nothing about sign-out. A person who signs out at NyxID, or whose every token was ended
    /// there, still has a good access token until it expires, after 15 minutes at most by default. The
    /// [events](crate::events) tell you sooner, and [`Self::refresh`] fails once every token was ended.
    ///
    /// For a token with [`details`](AccessToken::details), NyxID must name the same ones.
    ///
    /// NyxID gives the same "no" if your client's own secret is wrong. Call [`Self::check_client`] when
    /// the server starts, so that this does not look as if everybody had signed out.
    pub async fn confirm(&self, client: &Client, token: &AccessToken) -> Result<LiveToken, Error> {
        let said = self
            .introspect(
                About::Other,
                client,
                token.token.expose(),
                &[("token_type_hint", "access_token")],
            )
            .await?;
        if !said.active || said.token_type.as_deref() != Some("access") {
            return Err(Refusal::Inactive.into());
        }
        if said.sub.as_deref() != Some(&token.subject) {
            return Err(Refusal::Subject.into());
        }
        if said
            .iss
            .as_ref()
            .is_some_and(|issuer| !self.0.issuers.contains(issuer))
            || said.exp.is_some_and(|end| end <= crate::platform::now())
        {
            return Err(NoAnswer::Status(StatusCode::OK).into());
        }
        // A NyxID that does not say it cannot have checked it either.
        if details(said.authorization_details)? != token.details {
            return Err(Refusal::Limited.into());
        }
        Ok(LiveToken {
            subject: token.subject.clone(),
            name: said.name.filter(|name| !name.trim().is_empty()),
            roles: said.roles,
            groups: said.groups,
            permissions: said.permissions,
        })
    }

    /// Asks NyxID about an agent key that calls your server directly. It counts if it is active and may
    /// use your service. An administrator lists your client in `introspection_client_ids` of the service.
    ///
    /// Each call is a question, also for a key that somebody made up. Limit how often one address may
    /// send you a key that does not count.
    pub async fn agent_key(
        &self,
        client: &Client,
        service: &Service,
        key: &str,
    ) -> Result<AgentKeyAnswer, Error> {
        let more = [
            ("token_type_hint", "api_key"),
            ("service_id", service.id.as_str()),
        ];
        let said = self.introspect(About::AgentKey, client, key, &more).await?;
        if !said.active {
            return Err(Refusal::Inactive.into());
        }
        if said.token_type.as_deref() != Some("api_key") {
            return Err(Refusal::Kind.into());
        }
        if said.aud.as_deref() != Some(&service.id) {
            return Err(Refusal::Audience.into());
        }
        let filled = |text: Option<String>| {
            text.filter(|text| !text.is_empty())
                .ok_or(Refusal::Malformed)
        };
        let key = AgentKey {
            id: filled(said.jti)?,
            owner: filled(said.sub)?,
        };
        Ok(AgentKeyAnswer {
            agent: Agent {
                key: Some(key),
                organization: said.org_id,
                agent_id: None,
            },
            scopes: said
                .scope
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            permissions: said.permissions,
            expires: said.exp,
        })
    }

    async fn introspect(
        &self,
        about: About,
        client: &Client,
        token: &str,
        more: &[(&str, &str)],
    ) -> Result<Introspection, Error> {
        let mut form = client.fields();
        form.push(("token", token));
        form.extend(more);
        let (status, body) = self
            .0
            .ask(about, self.0.post_form(Endpoint::Introspection, &form)?)
            .await?;
        match status {
            StatusCode::OK => Ok(read(status, &body)?),
            StatusCode::UNAUTHORIZED => Err(Error::Misconfigured),
            _ => Err(NoAnswer::Status(status).into()),
        }
    }

    /// Asks NyxID who belongs to which organization, without anyone's token. The answers are in the
    /// order of the checks, and None means that there is no such membership.
    ///
    /// A platform administrator of NyxID approves the client for it.
    pub async fn memberships(
        &self,
        client: &Client,
        checks: &[Check],
    ) -> Result<Vec<Option<Role>>, Error> {
        let possible = |check: &Check| is_id(&check.organization_id) && is_id(&check.subject);
        let asked: Vec<&Check> = checks.iter().filter(|check| possible(check)).collect();
        let mut said = Vec::with_capacity(asked.len());
        for checks in asked.chunks(AT_ONCE) {
            said.extend(self.some_memberships(client, checks).await?);
        }
        let mut said = said.into_iter();
        let role = |check| possible(check).then(|| said.next().flatten()).flatten();
        Ok(checks.iter().map(role).collect())
    }

    async fn some_memberships(
        &self,
        client: &Client,
        checks: &[&Check],
    ) -> Result<Vec<Option<Role>>, Error> {
        #[derive(Deserialize)]
        struct One {
            organization_id: String,
            subject: String,
            /// A field that is missing is no answer, and not a role that is missing.
            #[serde(deserialize_with = "Option::deserialize")]
            role: Option<Said>,
        }
        #[derive(Deserialize)]
        struct All {
            memberships: Vec<One>,
        }
        let question = serde_json::json!({ "checks": checks });
        let said = self.directory::<All>(client, &question).await?.memberships;
        let same = |(said, check): (&One, &&Check)| {
            said.organization_id == check.organization_id && said.subject == check.subject
        };
        if said.len() != checks.len() || !said.iter().zip(checks).all(same) {
            return Err(NoAnswer::Status(StatusCode::OK).into());
        }
        Ok(said
            .into_iter()
            .map(|one| one.role.and_then(Said::role))
            .collect())
    }

    /// Asks NyxID which of these people can still sign in, without anyone's token. The answers are in
    /// the order of the people. An account that is disabled, deleted or being deleted cannot, and
    /// neither can an organization, a service account or an id that nobody has.
    ///
    /// It needs the same approval as [`Self::memberships`]. A NyxID that is too old for this question
    /// gives [`Error::Unavailable`].
    pub async fn can_sign_in(&self, client: &Client, people: &[&str]) -> Result<Vec<bool>, Error> {
        #[derive(Deserialize)]
        struct One {
            subject: String,
            active: bool,
        }
        #[derive(Deserialize)]
        struct All {
            people: Vec<One>,
        }
        let asked: Vec<&str> = people.iter().copied().filter(|id| is_id(id)).collect();
        let mut said = Vec::with_capacity(asked.len());
        for asked in asked.chunks(AT_ONCE) {
            let question = serde_json::json!({ "checks": [], "people": asked });
            let answers = self.directory::<All>(client, &question).await?.people;
            if !answers
                .iter()
                .map(|one| one.subject.as_str())
                .eq(asked.iter().copied())
            {
                return Err(NoAnswer::Status(StatusCode::OK).into());
            }
            said.extend(answers.into_iter().map(|one| one.active));
        }
        let mut said = said.into_iter();
        Ok(people
            .iter()
            .map(|id| is_id(id) && said.next() == Some(true))
            .collect())
    }

    /// Asks a question that NyxID answers only to a client that an administrator approved.
    async fn directory<T: serde::de::DeserializeOwned>(
        &self,
        client: &Client,
        question: &serde_json::Value,
    ) -> Result<T, Error> {
        let (status, body) = self.ask_directory(client, question).await?;
        match status {
            StatusCode::OK => Ok(read(status, &body)?),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND => {
                Err(Error::Misconfigured)
            }
            _ => Err(NoAnswer::Status(status).into()),
        }
    }

    async fn ask_directory(
        &self,
        client: &Client,
        question: &serde_json::Value,
    ) -> Result<(StatusCode, Vec<u8>), Error> {
        let secret = client.secret.as_ref().map_or("", crate::Secret::expose);
        let credentials = STANDARD.encode(format!("{}:{secret}", client.id));
        let request = Request::post(self.0.address(Endpoint::Memberships).as_str())
            .header(
                header::AUTHORIZATION,
                authorization(format!("Basic {credentials}"))?,
            )
            .header(header::CONTENT_TYPE, "application/json")
            .body(question.to_string().into_bytes())
            .map_err(|_| Error::Misconfigured)?;
        self.0.ask(About::Other, request).await
    }

    /// Whether NyxID knows this confidential client and its secret. Call it when the server starts.
    pub async fn check_client(&self, client: &Client) -> Result<(), Error> {
        let nobody =
            serde_json::json!({ "checks": [{ "organization_id": NOBODY, "subject": NOBODY }] });
        let (status, _) = self.ask_directory(client, &nobody).await?;
        match status {
            // It knows the client. Whether the client may ask about organizations is another matter.
            StatusCode::OK | StatusCode::FORBIDDEN => Ok(()),
            StatusCode::UNAUTHORIZED => Err(Error::Misconfigured),
            _ => Err(NoAnswer::Status(status).into()),
        }
    }

    /// What NyxID says now about the person who holds a token: their name, and their organizations if
    /// the token has the scope `org_memberships:read`.
    pub async fn profile(&self, token: &AccessToken) -> Result<Profile, Error> {
        #[derive(Deserialize)]
        struct Belongs {
            org_id: String,
            role: Said,
            #[serde(default, deserialize_with = "name")]
            name: Option<String>,
        }
        #[derive(Deserialize)]
        struct UserInfo {
            sub: String,
            #[serde(default, deserialize_with = "name")]
            name: Option<String>,
            email: Option<String>,
            email_verified: Option<bool>,
            picture: Option<String>,
            #[serde(default)]
            roles: Vec<String>,
            #[serde(default)]
            groups: Vec<String>,
            #[serde(default)]
            permissions: Vec<String>,
            org_memberships: Option<Vec<Belongs>>,
        }
        let request = Request::get(self.0.address(Endpoint::UserInfo).as_str())
            .header(
                header::AUTHORIZATION,
                authorization(format!("Bearer {}", token.token.expose()))?,
            )
            .body(Vec::new())
            .map_err(|_| Error::Misconfigured)?;
        let (status, body) = self.0.ask(About::Other, request).await?;
        match status {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED => return Err(Refusal::Inactive.into()),
            StatusCode::FORBIDDEN => {
                // A proxy may also answer 403. NyxID uses 1002 for more than one error.
                let denied: serde_json::Value = read(status, &body)?;
                if denied["error"] == "forbidden" && denied["error_code"] == 1002 {
                    return Err(Refusal::Inactive.into());
                }
                return Err(NoAnswer::Status(status).into());
            }
            _ => return Err(NoAnswer::Status(status).into()),
        }
        let said: UserInfo = read(status, &body)?;
        if said.sub != token.subject {
            return Err(Refusal::Subject.into());
        }
        let membership = |one: Belongs| {
            let role = one.role.role()?;
            let organization_name = one.name.filter(|name| !name.is_empty());
            Some(Membership {
                organization_id: one.org_id,
                organization_name,
                role,
            })
        };
        Ok(Profile {
            subject: said.sub,
            name: said.name,
            email: said.email,
            email_verified: said.email_verified == Some(true),
            picture: said.picture,
            roles: said.roles,
            groups: said.groups,
            permissions: said.permissions,
            organizations: said
                .org_memberships
                .map(|all| all.into_iter().filter_map(membership).collect()),
        })
    }
}

fn authorization(text: String) -> Result<HeaderValue, Error> {
    let mut value = HeaderValue::try_from(text).map_err(|_| Error::Misconfigured)?;
    value.set_sensitive(true);
    Ok(value)
}

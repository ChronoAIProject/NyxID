use std::{collections::BTreeSet, sync::Arc};

use jsonwebtoken::{Algorithm, Validation, errors::ErrorKind};
use serde::{Deserialize, de::DeserializeOwned, de::IgnoredAny};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{
    Caller, Error, Holder, Jwks, NyxId, Refusal, Secret, SeenOnce, Service, StoreUnavailable,
    keys::Need,
    nyxid::{Inner, name},
    once::now,
    rules::{self, Marks, Stated},
};

/// A token that names several hundred services has about 16 KiB, and NyxID sets no limit of its own.
const LONGEST: usize = 64 * 1024;
/// Replicas whose clocks differ by less than this all still know a used token.
const CLOCKS_DIFFER: i64 = 60;

/// Whose tokens count at your server.
///
/// Every access token of NyxID names the same audience, also one that was issued to a completely
/// different app. So the client to which it was issued decides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Accepted {
    /// The clients whose tokens count, such as your own sign-in client and your command line.
    pub clients: BTreeSet<String>,
    /// The service accounts whose tokens count.
    pub service_accounts: BTreeSet<String>,
    /// Whether a token counts that is good for certain things only. It names them in
    /// [`AccessToken::details`]. If you set this, read them for every token, and refuse what you do not
    /// know. If you do not, such a token never reaches you, so nobody takes it for one that may do more.
    pub limited: bool,
}

impl Accepted {
    /// Only tokens that were issued to these clients. Set [`Self::service_accounts`] afterwards if some
    /// count too. Tokens that are good for certain things only do not count.
    pub fn clients<I: Into<String>>(clients: impl IntoIterator<Item = I>) -> Self {
        Self {
            clients: clients.into_iter().map(Into::into).collect(),
            service_accounts: BTreeSet::new(),
            limited: false,
        }
    }
}

/// Who calls, as NyxID's proxy signed it for this one request.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Identity {
    /// Whose account the call uses. For an agent, this is not who calls. See [`Self::person`].
    pub subject: String,
    /// What made the call.
    pub caller: Caller,
    /// The ID of the app that received the person's token. `None` for other callers or an unknown app.
    pub app: Option<String>,
    /// The id of the service of yours that it was made for.
    pub service: String,
    /// The person's email address, if NyxID was told to include it.
    pub email: Option<String>,
    /// The person's name, if NyxID was told to include it.
    pub name: Option<String>,
    /// The subject's roles in NyxID.
    pub roles: Vec<String>,
    /// The subject's groups in NyxID.
    pub groups: Vec<String>,
    /// The subject's permissions in NyxID.
    pub permissions: Vec<String>,
    /// When it stops to count, in seconds since 1970.
    pub expires: i64,
}

impl Identity {
    /// For your own tests. The other fields are empty until you set them.
    pub fn new(
        subject: impl Into<String>,
        caller: Caller,
        service: impl Into<String>,
        expires: i64,
    ) -> Self {
        Self {
            subject: subject.into(),
            caller,
            app: None,
            service: service.into(),
            email: None,
            name: None,
            roles: vec![],
            groups: vec![],
            permissions: vec![],
            expires,
        }
    }

    /// The person who calls. None for an agent, for a service account, and if NyxID does not say.
    pub fn person(&self) -> Option<&str> {
        (self.caller == Caller::Person).then_some(&self.subject)
    }
}

/// An identity token that NyxID signed for your service. Whoever sees one can send it again for about a
/// minute, so say whether that matters: [`Self::once`] or [`Self::repeatable`].
#[derive(Debug)]
#[must_use = "call `once`, or `repeatable` if a repeated request does no harm"]
pub struct Assertion {
    identity: Identity,
    id: String,
}

impl Assertion {
    /// Accepts this token only the first time. It is the right choice unless a request can come again
    /// without harm. If the store does not answer, the request does not count either.
    ///
    /// NyxID's proxy can deliver a `GET`, `HEAD`, `OPTIONS` or `TRACE` a second time with the same token,
    /// when the way to your server fails in the middle. So choose [`Self::repeatable`] for requests that
    /// only read.
    pub async fn once(self, seen: &impl SeenOnce) -> Result<Identity, Error> {
        match seen
            .claim(
                &self.id,
                self.identity.expires.saturating_add(CLOCKS_DIFFER),
            )
            .await
        {
            Ok(true) => Ok(self.identity),
            Ok(false) => Err(Refusal::Again.into()),
            Err(StoreUnavailable) => Err(Error::Store),
        }
    }

    /// Accepts the token again and again until it expires. Choose it for requests that change nothing,
    /// or if every change has a key of its own that makes a repetition harmless.
    pub fn repeatable(self) -> Identity {
        self.identity
    }
}

/// An access token that NyxID issued to one of the clients that you accept.
///
/// Its signature is good, but it may have ended since. Ask [`NyxId::confirm`] whether it still counts.
///
/// Only [`NyxId::access_token`] makes one, so whoever has one knows that the token was checked.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct AccessToken {
    /// The person or service account. For a delegated token, this is not who calls. See
    /// [`Self::person`].
    pub subject: String,
    /// Who holds it.
    pub holder: Holder,
    /// The client that it was issued to.
    pub client: Option<String>,
    /// What the client may do with it.
    pub scopes: BTreeSet<String>,
    /// The person's name, if the token has it.
    pub name: Option<String>,
    /// When it stops to count, in seconds since 1970.
    pub expires: i64,
    /// The only things that it is good for, as NyxID signed them in `authorization_details` (RFC 9396).
    /// Empty for an ordinary token. It is never filled unless you set [`Accepted::limited`].
    pub details: Vec<Map<String, Value>>,
    pub(crate) token: Secret,
}

impl AccessToken {
    /// The person who holds it. None for a service account, and for something that acts for a person.
    pub fn person(&self) -> Option<&str> {
        (self.holder == Holder::Person).then_some(&self.subject)
    }

    /// The token itself. Send it to nobody but NyxID.
    pub fn token(&self) -> &Secret {
        &self.token
    }
}

#[derive(Deserialize)]
struct AssertionClaims {
    iss: String,
    sub: String,
    aud: String,
    exp: i64,
    jti: String,
    nyx_service_id: String,
    /// Other kinds of token have it, and an identity token never does.
    token_type: Option<IgnoredAny>,
    email: Option<String>,
    #[serde(default, deserialize_with = "name")]
    name: Option<String>,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    groups: Vec<String>,
    #[serde(default)]
    permissions: Vec<String>,
    principal_kind: Option<String>,
    #[serde(default, deserialize_with = "name")]
    client_id: Option<String>,
    api_key_id: Option<String>,
    owner_sub: Option<String>,
    org_id: Option<String>,
    agent_id: Option<String>,
}

#[derive(Deserialize)]
struct AccessClaims {
    sub: String,
    exp: i64,
    token_type: String,
    client_id: Option<String>,
    scope: Option<String>,
    #[serde(default, deserialize_with = "name")]
    name: Option<String>,
    sa: Option<bool>,
    delegated: Option<bool>,
    act: Option<IgnoredAny>,
    relay: Option<bool>,
    assistant_forward: Option<bool>,
    cnf: Option<IgnoredAny>,
    authorization_details: Option<Value>,
}

/// Something that is there in another form must not look as if the token had no limits.
pub(crate) fn details(said: Option<Value>) -> Result<Vec<Map<String, Value>>, Refusal> {
    let Some(said) = said else { return Ok(vec![]) };
    serde_json::from_value(said).map_err(|_| Refusal::Malformed)
}

impl NyxId {
    /// Checks the token in [`IDENTITY_HEADER`](crate::IDENTITY_HEADER). It must be signed by NyxID for
    /// one of these services of yours.
    pub async fn identity(&self, services: &[Service], token: &str) -> Result<Assertion, Error> {
        let audiences: Vec<&str> = services
            .iter()
            .map(|service| service.audience.as_str())
            .collect();
        let claims: AssertionClaims = self.0.claims(token, &audiences, &["JWT"]).await?;
        if claims.token_type.is_some() {
            return Err(Refusal::Kind.into());
        }
        let ours = |service: &&Service| {
            service.id == claims.nyx_service_id && service.audience == claims.aud
        };
        let service = services.iter().find(ours).ok_or(Refusal::Audience)?;
        if claims.sub.is_empty() || claims.jti.is_empty() {
            return Err(Refusal::Malformed.into());
        }
        let caller = rules::caller(Stated {
            kind: claims.principal_kind,
            key: claims.api_key_id,
            owner: claims.owner_sub,
            organization: claims.org_id,
            agent: claims.agent_id,
        })?;
        // With the name in the token, replicas make the same id whatever names their settings have.
        let id = digest(&[&claims.iss, &service.id, &claims.jti]);
        let identity = Identity {
            subject: claims.sub,
            app: claims
                .client_id
                .filter(|id| caller == Caller::Person && !id.trim().is_empty()),
            caller,
            service: service.id.clone(),
            email: claims.email,
            name: claims.name,
            roles: claims.roles,
            groups: claims.groups,
            permissions: claims.permissions,
            expires: claims.exp,
        };
        Ok(Assertion { identity, id })
    }

    /// Checks an access token without asking NyxID about it. It must be signed by NyxID and issued to
    /// one of the clients or service accounts that you accept.
    ///
    /// A disabled person, and one who took back what they allowed your client, keep passing this check
    /// until the token expires. Ask [`Self::confirm`] too, at least before anything that changes
    /// something.
    pub async fn access_token(
        &self,
        accepted: &Accepted,
        token: &str,
    ) -> Result<AccessToken, Error> {
        let audiences: Vec<&str> = self.0.audiences.iter().map(String::as_str).collect();
        let claims: AccessClaims = self
            .0
            .claims(token, &audiences, &["JWT", "nyxid-workspaces+jwt"])
            .await?;
        let yes = |flag: Option<bool>| flag == Some(true);
        let holder = rules::holder(Marks {
            access: claims.token_type == "access",
            service_account: yes(claims.sa),
            delegated: yes(claims.delegated),
            actor: claims.act.is_some(),
            relay: yes(claims.relay),
            forwarded: yes(claims.assistant_forward),
            bound: claims.cnf.is_some(),
        })?;
        if claims.sub.is_empty() {
            return Err(Refusal::Malformed.into());
        }
        let listed = if yes(claims.sa) {
            accepted.service_accounts.contains(&claims.sub)
        } else {
            claims
                .client_id
                .as_ref()
                .is_some_and(|client| accepted.clients.contains(client))
        };
        if !listed {
            return Err(Refusal::Client.into());
        }
        let details = details(claims.authorization_details)?;
        if !details.is_empty() && !accepted.limited {
            return Err(Refusal::Limited.into());
        }
        Ok(AccessToken {
            subject: claims.sub,
            holder,
            client: claims.client_id,
            scopes: claims
                .scope
                .unwrap_or_default()
                .split_whitespace()
                .map(str::to_owned)
                .collect(),
            name: claims.name,
            expires: claims.exp,
            details,
            token: Secret::new(token),
        })
    }
}

#[derive(Deserialize)]
struct Times {
    exp: i64,
    /// It may have a fraction.
    nbf: Option<f64>,
}

impl Inner {
    /// The claims of a token that NyxID signed for one of these audiences and that counts now.
    pub async fn claims<C: DeserializeOwned>(
        self: &Arc<Self>,
        token: &str,
        audiences: &[&str],
        kinds: &[&str],
    ) -> Result<C, Error> {
        let id = key_id(token, kinds)?;
        let keys = self.keys.get(self, Need::Key(&id)).await?;
        let issuers: Vec<&str> = self.issuers.iter().map(String::as_str).collect();
        Ok(keys.claims(&id, token, audiences, &issuers)?)
    }
}

pub(crate) fn key_id(token: &str, kinds: &[&str]) -> Result<String, Refusal> {
    if token.len() > LONGEST {
        return Err(Refusal::Malformed);
    }
    let header = jsonwebtoken::decode_header(token).map_err(|_| Refusal::Malformed)?;
    if header.alg != Algorithm::RS256
        || header
            .typ
            .is_some_and(|kind| !kinds.contains(&kind.as_str()))
    {
        return Err(Refusal::Kind);
    }
    header.kid.ok_or(Refusal::Malformed)
}

impl Jwks {
    pub(crate) fn claims<C: DeserializeOwned>(
        &self,
        id: &str,
        token: &str,
        audiences: &[&str],
        issuers: &[&str],
    ) -> Result<C, Refusal> {
        let key = self.key(id)?;
        let mut rules = Validation::new(Algorithm::RS256);
        rules.set_audience(audiences);
        rules.set_issuer(issuers);
        rules.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        // `rules::in_time` decides, to the second.
        rules.validate_exp = false;
        rules.validate_nbf = false;
        let claims = jsonwebtoken::decode::<serde_json::Value>(token, key, &rules)
            .map_err(|error| why(&error))?;
        // `jsonwebtoken` takes a list too, if one of the names is in it.
        if !claims.claims["iss"].is_string() {
            return Err(Refusal::Malformed);
        }
        let times = Times::deserialize(&claims.claims).map_err(|_| Refusal::Malformed)?;
        rules::in_time(times.nbf, times.exp, now())?;
        C::deserialize(claims.claims).map_err(|_| Refusal::Malformed)
    }
}

fn why(error: &jsonwebtoken::errors::Error) -> Refusal {
    match error.kind() {
        ErrorKind::InvalidSignature => Refusal::Signature,
        ErrorKind::InvalidIssuer => Refusal::Issuer,
        ErrorKind::InvalidAudience => Refusal::Audience,
        _ => Refusal::Malformed,
    }
}

/// Two lists of parts never give the same text, because each part has its length before it.
fn digest(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

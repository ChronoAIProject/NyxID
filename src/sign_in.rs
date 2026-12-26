use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{
    Client, Endpoint, Error, Jwks, NyxId, Refusal, Secret,
    nyxid::{About, name, read},
    once::now,
    rules,
    tokens::key_id,
};

/// What a sign-in asks for.
#[derive(Clone, Debug)]
pub struct SignInRequest<'a> {
    /// Where NyxID sends the browser back to. It must be registered for the client, letter for letter.
    pub redirect_uri: &'a str,
    /// The scopes besides `openid`, such as `profile`, `email` or `org_memberships:read`.
    pub scopes: &'a [&'a str],
}

/// A sign-in that begins.
pub struct SignIn {
    /// Send the browser there.
    pub address: Url,
    /// Keep it for this browser until it comes back.
    pub memory: SignInMemory,
}

impl std::fmt::Debug for SignIn {
    /// Without the address, because its query has the state and the nonce.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignIn")
            .field("memory", &self.memory)
            .finish_non_exhaustive()
    }
}

/// What must come back with the browser that began the sign-in.
///
/// Put it in a cookie that is `HttpOnly`, `Secure` and `SameSite=Lax`, with a name that starts with
/// `__Host-` and an age of ten minutes. Or store it on the server under a random cookie, with an end,
/// because anyone can begin sign-ins that never finish. It is what proves that the browser which comes
/// back is the one that left, so do not store it under `state`.
///
/// The stored string fields `state`, `nonce`, `verifier` and `redirect_uri` keep their names from
/// 0.1. Any new fields must have serde defaults so a pending sign-in survives an update.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignInMemory {
    state: Secret,
    nonce: Secret,
    verifier: Secret,
    redirect_uri: String,
}

/// The query with which NyxID sends the browser back.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Callback {
    code: Option<Secret>,
    state: Option<Secret>,
    error: Option<String>,
}

/// Somebody who has just signed in.
#[derive(Clone, Debug)]
pub struct SignedIn {
    /// The issuer in the signed ID token.
    pub issuer: String,
    /// Who they are.
    pub person: Person,
    /// What your server may do for them.
    pub tokens: Tokens,
}

/// The issuer and person in a verified ID token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedId {
    /// The issuer as signed, which can be one of the configured aliases.
    pub issuer: String,
    /// The person named by this issuer.
    pub person: Person,
}

/// A successful refresh. Save the new refresh token before acting on the ID token check.
#[derive(Clone, Debug)]
#[must_use = "save the new refresh token and check the ID token result"]
pub struct Refreshed {
    /// The new tokens, even if the ID token check failed.
    pub tokens: Tokens,
    /// `Ok(None)` if NyxID sent no ID token. An error here never undoes rotation.
    pub id_token: Result<Option<VerifiedId>, Error>,
}

/// The person that an ID token names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    /// Their id. It never changes. Everything else can.
    pub subject: String,
    /// Their name.
    pub name: Option<String>,
    /// Their email address.
    pub email: Option<String>,
    /// Whether NyxID has checked the address.
    pub email_verified: bool,
    /// The address of their picture.
    pub picture: Option<String>,
}

/// What NyxID gives a client for a person. Keep it on the server, encrypted, and never give it to the
/// browser.
#[derive(Clone, Debug)]
pub struct Tokens {
    /// For questions to NyxID in the person's name.
    pub access: Secret,
    /// Gets new tokens, once. [`NyxId::refresh`] gives another one.
    pub refresh: Option<Secret>,
    /// How long the access token lives.
    pub expires_in: Duration,
    /// The scopes that the person allowed. NyxID says them at the sign-in. None means that they are the
    /// same as before, as after [`NyxId::refresh`].
    pub scopes: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct IdClaims {
    iss: String,
    iat: i64,
    sub: String,
    nonce: Option<String>,
    at_hash: Option<String>,
    #[serde(default, deserialize_with = "name")]
    name: Option<String>,
    email: Option<String>,
    email_verified: Option<bool>,
    picture: Option<String>,
}

#[derive(Deserialize)]
struct Granted {
    #[serde(default)]
    token_type: serde_json::Value,
    access_token: Secret,
    refresh_token: Option<Secret>,
    id_token: Option<IdToken>,
    expires_in: u64,
    scope: Option<String>,
}

// Even a non-string ID token must not hide the rotated refresh token.
#[derive(Deserialize)]
#[serde(untagged)]
enum IdToken {
    Text(Secret),
    Invalid(serde::de::IgnoredAny),
}

impl Granted {
    fn tokens(self) -> Tokens {
        Tokens {
            access: self.access_token,
            refresh: self.refresh_token,
            expires_in: Duration::from_secs(self.expires_in),
            scopes: self
                .scope
                .map(|scopes| scopes.split_whitespace().map(str::to_owned).collect()),
        }
    }
}

fn id_key(token: &str) -> Result<String, Error> {
    key_id(token, &["JWT"])
}

/// Verify an ID token offline. Use a recent [`Jwks`] from the same NyxID as every trusted issuer.
/// A missing key gives [`Refusal::UnknownKey`]. A wrong signature gives [`Refusal::Signature`].
///
/// Pass the original nonce to require it in the token. Pass the access token to check `at_hash`
/// when present. Supply both when finishing a sign-in.
pub fn verify_id_token(
    token: &str,
    keys: &Jwks,
    client_id: &str,
    issuers: &[&str],
    access_token: Option<&str>,
    nonce: Option<&str>,
) -> Result<VerifiedId, Error> {
    if client_id.is_empty() || issuers.is_empty() || issuers.contains(&"") {
        return Err(Error::Misconfigured);
    }
    let id = id_key(token)?;
    let claims: IdClaims = keys.claims(&id, token, &[client_id], issuers)?;
    rules::started(Some(claims.iat as f64), now())?;
    if let Some(expected) = nonce
        && !claims
            .nonce
            .as_deref()
            .is_some_and(|actual| same(actual, expected))
    {
        return Err(Refusal::State.into());
    }
    if let (Some(access), Some(hash)) = (access_token, claims.at_hash)
        && hash != URL_SAFE_NO_PAD.encode(&Sha256::digest(access)[..16])
    {
        return Err(Refusal::Signature.into());
    }
    if claims.sub.is_empty() {
        return Err(Refusal::Malformed.into());
    }
    Ok(VerifiedId {
        issuer: claims.iss,
        person: Person {
            subject: claims.sub,
            name: claims.name,
            email: claims.email,
            email_verified: claims.email_verified == Some(true),
            picture: claims.picture,
        },
    })
}

impl NyxId {
    /// Begins a sign-in. It asks NyxID nothing.
    pub fn start_sign_in(
        &self,
        client: &Client,
        request: &SignInRequest<'_>,
    ) -> Result<SignIn, Error> {
        let memory = SignInMemory {
            state: random()?,
            nonce: random()?,
            verifier: random()?,
            redirect_uri: request.redirect_uri.to_owned(),
        };
        let mut scopes = vec!["openid"];
        scopes.extend(request.scopes.iter().filter(|scope| **scope != "openid"));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(memory.verifier.expose()));
        let mut address = Url::parse(&self.0.address(Endpoint::Authorization))
            .map_err(|_| Error::Misconfigured)?;
        address.query_pairs_mut().extend_pairs([
            ("response_type", "code"),
            ("client_id", &client.id),
            ("redirect_uri", request.redirect_uri),
            ("scope", &scopes.join(" ")),
            ("state", memory.state.expose()),
            ("nonce", memory.nonce.expose()),
            ("code_challenge", &challenge),
            ("code_challenge_method", "S256"),
        ]);
        Ok(SignIn { address, memory })
    }

    /// Finish a sign-in when the browser comes back. Only [`Error::NotSent`] and [`Error::Busy`]
    /// allow another try with the same code while it is valid. Otherwise forget the memory.
    /// Keep a copy of the memory and callback if you need this retry. After [`Error::Unavailable`],
    /// begin again. The code may already have been used.
    pub async fn finish_sign_in(
        &self,
        client: &Client,
        memory: SignInMemory,
        callback: Callback,
    ) -> Result<SignedIn, Error> {
        // Before anything else. A link from someone else must not sign this browser in to their account.
        let state = callback.state.ok_or(Refusal::State)?;
        if !same(state.expose(), memory.state.expose()) {
            return Err(Refusal::State.into());
        }
        match callback.error.as_deref() {
            None => {}
            Some("server_error" | "temporarily_unavailable") => return Err(Error::Unavailable),
            Some(
                "invalid_request"
                | "invalid_scope"
                | "unauthorized_client"
                | "unsupported_response_type",
            ) => return Err(Error::Misconfigured),
            Some(_) => return Err(Refusal::Declined.into()),
        }
        let code = callback.code.ok_or(Refusal::Malformed)?;
        let granted = self
            .grant(
                About::SignIn,
                client,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code.expose()),
                    ("redirect_uri", &memory.redirect_uri),
                    ("code_verifier", memory.verifier.expose()),
                ],
            )
            .await?;
        let verified = self
            .check_id_token(client, &granted, Some(memory.nonce.expose()))
            .await?
            .ok_or(Refusal::Malformed)?;
        Ok(SignedIn {
            issuer: verified.issuer,
            person: verified.person,
            tokens: granted.tokens(),
        })
    }

    async fn check_id_token(
        &self,
        client: &Client,
        granted: &Granted,
        nonce: Option<&str>,
    ) -> Result<Option<VerifiedId>, Error> {
        let token = match &granted.id_token {
            None => return Ok(None),
            Some(IdToken::Invalid(_)) => return Err(Refusal::Malformed.into()),
            Some(IdToken::Text(token)) => token.expose(),
        };
        // The header only selects a cached set. The offline verifier checks the token itself.
        let id = id_key(token)?;
        let keys = self.0.keys.get(&self.0, &id).await?;
        verify_id_token(
            token,
            &keys,
            &client.id,
            &self.0.issuers(),
            Some(granted.access_token.expose()),
            nonce,
        )
        .map(Some)
    }

    /// Refresh for a known subject. A different person gives [`Refusal::Subject`] in
    /// [`Refreshed::id_token`]. If no ID token came, the subject cannot be checked.
    /// See [`Self::refresh`] for storage and retry rules.
    pub async fn refresh_for(
        &self,
        client: &Client,
        refresh: &Secret,
        subject: &str,
    ) -> Result<Refreshed, Error> {
        let mut result = self.refresh(client, refresh).await?;
        if let Ok(Some(id)) = &result.id_token
            && id.person.subject != subject
        {
            result.id_token = Err(Refusal::Subject.into());
        }
        Ok(result)
    }

    /// Get new tokens. Prefer [`Self::refresh_for`] when you know the subject.
    ///
    /// Allow one refresh at a time across all replicas. Save the new refresh token first, even
    /// when the ID token check failed. Never retry the old one after a successful grant.
    ///
    /// [`Error::NotSent`] and [`Error::Busy`] mean this attempt never went out. Retry at your
    /// convenience. After [`Error::Unavailable`], retry the same token promptly. NyxID can return
    /// an active replacement within 120 seconds of rotation while the grant still counts.
    /// Late reuse can revoke the token family. A later unsent attempt does not reset that window.
    pub async fn refresh(&self, client: &Client, refresh: &Secret) -> Result<Refreshed, Error> {
        let fields = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.expose()),
        ];
        let granted = self.grant(About::Refresh, client, &fields).await?;
        let id_token = self.check_id_token(client, &granted, None).await;
        Ok(Refreshed {
            tokens: granted.tokens(),
            id_token,
        })
    }

    /// Tells NyxID that a refresh token must not count any more. End your own session first, whatever
    /// this returns.
    ///
    /// NyxID also answers with success if it did nothing, for example because your client's secret is
    /// wrong. [`Self::check_client`] finds that out.
    pub async fn revoke(&self, client: &Client, refresh: &Secret) -> Result<(), Error> {
        let mut form = client.fields();
        form.extend([
            ("token", refresh.expose()),
            ("token_type_hint", "refresh_token"),
        ]);
        let (status, _) = self
            .0
            .ask(About::Other, self.0.post_form(Endpoint::Revocation, &form)?)
            .await?;
        match status {
            _ if status.is_success() => Ok(()),
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED => Err(Error::Misconfigured),
            _ => Err(Error::Unavailable),
        }
    }

    async fn grant(
        &self,
        about: About,
        client: &Client,
        fields: &[(&str, &str)],
    ) -> Result<Granted, Error> {
        #[derive(Deserialize, Default)]
        struct Refused {
            #[serde(default)]
            error: String,
        }
        let mut form = client.fields();
        form.extend(fields);
        let (status, body) = self
            .0
            .ask(about, self.0.post_form(Endpoint::Token, &form)?)
            .await?;
        match status {
            StatusCode::OK => {
                let granted: Granted = read(&body)?;
                if !granted
                    .token_type
                    .as_str()
                    .is_some_and(|kind| kind.eq_ignore_ascii_case("Bearer"))
                {
                    return Err(Refusal::Kind.into());
                }
                Ok(granted)
            }
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED => {
                let error = serde_json::from_slice::<Refused>(&body)
                    .unwrap_or_default()
                    .error;
                match error.as_str() {
                    "invalid_grant" => Err(Refusal::Declined.into()),
                    "temporarily_unavailable" | "server_error" => Err(Error::Unavailable),
                    _ => Err(Error::Misconfigured),
                }
            }
            _ => Err(Error::Unavailable),
        }
    }
}

fn random() -> Result<Secret, Error> {
    let mut bytes = zeroize::Zeroizing::new([0; 32]);
    getrandom::fill(bytes.as_mut_slice()).map_err(|_| Error::Unavailable)?;
    Ok(Secret::new(URL_SAFE_NO_PAD.encode(*bytes)))
}

/// Compares two texts in a time that does not show where they differ.
fn same(one: &str, other: &str) -> bool {
    let digest = |text: &str| Sha256::digest(text);
    digest(one)
        .iter()
        .zip(digest(other))
        .fold(0, |all, (a, b)| all | (a ^ b))
        == 0
}

use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{
    Client, Endpoint, Error, Jwks, NoAnswer, NyxId, Refusal, Secret,
    keys::Need,
    nyxid::{About, name, read},
    platform::now,
    rules,
    tokens::key_id,
};

/// What NyxID should ask of the person during a sign-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt {
    /// Sign in silently or return an error.
    None,
    /// Ask the person to sign in again.
    Login,
    /// Ask for consent again.
    Consent,
    /// Ask for both a fresh sign-in and consent.
    LoginConsent,
}

/// What a sign-in asks for.
#[derive(Clone, Debug)]
pub struct SignInRequest<'a> {
    redirect_uri: &'a str,
    scopes: &'a [&'a str],
    prompt: Option<Prompt>,
}

impl<'a> SignInRequest<'a> {
    /// NyxID sends the browser back to this address. It must be registered for the client, letter for
    /// letter.
    pub fn new(redirect_uri: &'a str) -> Self {
        Self {
            redirect_uri,
            scopes: &[],
            prompt: None,
        }
    }

    /// The scopes besides `openid`, such as `profile`, `email` or `org_memberships:read`.
    pub fn scopes(mut self, scopes: &'a [&'a str]) -> Self {
        self.scopes = scopes;
        self
    }

    /// Set the OIDC `prompt` parameter. Omit this call to leave it out.
    pub fn prompt(mut self, prompt: Prompt) -> Self {
        self.prompt = Some(prompt);
        self
    }
}

/// A sign-in that begins.
#[non_exhaustive]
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
    #[serde(default, deserialize_with = "present_string")]
    iss: Option<String>,
}

// An absent parameter is allowed. An explicit null is not a string.
fn present_string<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Option<String>, D::Error> {
    String::deserialize(from).map(Some)
}

/// Somebody who has just signed in.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct SignedIn {
    /// Who they are.
    pub person: Person,
    /// What your server may do for them.
    pub tokens: Tokens,
}

impl SignedIn {
    /// For your own tests.
    pub fn new(person: Person, tokens: Tokens) -> Self {
        Self { person, tokens }
    }
}

/// The person that an ID token names.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Person {
    /// Their id. It never changes. Everything else can.
    pub subject: String,
    /// The name of NyxID in the token. A person has the same id under each of its names, so do not make
    /// this a part of what you know them by.
    pub issuer: String,
    /// Their name.
    pub name: Option<String>,
    /// Their email address.
    pub email: Option<String>,
    /// Whether NyxID has checked the address.
    pub email_verified: bool,
    /// The address of their picture.
    pub picture: Option<String>,
    /// When the ID token expires, in seconds since 1970.
    pub expires: i64,
}

impl Person {
    /// For your own tests. The other fields are empty until you set them.
    pub fn new(subject: impl Into<String>, issuer: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            issuer: issuer.into(),
            name: None,
            email: None,
            email_verified: false,
            picture: None,
            expires: 0,
        }
    }
}

/// What NyxID gives a client for a person. A server must keep its tokens encrypted and never
/// give them to the browser.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Tokens {
    /// For questions to NyxID in the person's name.
    pub access: Secret,
    /// Gets new tokens, once. [`NyxId::refresh`] gives another one with them.
    pub refresh: Option<Secret>,
    /// How long the access token lives.
    pub expires_in: Duration,
    /// The scopes that the person allowed. NyxID says them at the sign-in. None means that they are the
    /// same as before, as after [`NyxId::refresh`].
    pub scopes: Option<Vec<String>>,
}

impl Tokens {
    /// For your own tests. The other fields are empty until you set them.
    pub fn new(access: impl Into<Secret>, expires_in: Duration) -> Self {
        Self {
            access: access.into(),
            refresh: None,
            expires_in,
            scopes: None,
        }
    }
}

/// What came with new tokens to say whose they are. Nobody has checked it yet.
///
/// Save the new tokens first, because the old refresh token is used up. Then call [`Self::check`].
#[derive(Clone, Debug)]
#[must_use = "save the new tokens, then call `check` to see whose they are"]
pub struct IdToken {
    nyxid: NyxId,
    client: String,
    /// The token and the access token beside it. None if NyxID sent none.
    sent: Option<(Sent, Secret)>,
}

impl IdToken {
    /// Checks that the new tokens belong to the same person as before. `subject` is the id from
    /// [`SignedIn::person`].
    ///
    /// - `Err(Error::Refused(Refusal::Subject))`: they belong to somebody else. End the session and
    ///   [withdraw](NyxId::revoke) the new refresh token.
    /// - Any other error: nobody knows. The new tokens stay good, so keep the session. After an outage you
    ///   may check again.
    /// - `Ok(None)`: NyxID sent no ID token, so there was nothing to check.
    pub async fn check(&self, subject: &str) -> Result<Option<Person>, Error> {
        let Some((sent, access)) = &self.sent else {
            return Ok(None);
        };
        let person = self.nyxid.person(&self.client, sent, access, None).await?;
        if person.subject != subject {
            return Err(Refusal::Subject.into());
        }
        Ok(Some(person))
    }
}

/// What an ID token must say. Name every part, so that nothing is left out by accident.
#[derive(Clone, Debug)]
pub struct Expected<'a> {
    /// The client that it was issued to.
    pub client_id: &'a str,
    /// Every name that this NyxID has as `iss`. One of them must be in the token.
    pub issuers: &'a [&'a str],
    /// The nonce of the sign-in. None only for a token that came later, with new tokens.
    pub nonce: Option<&'a str>,
    /// The access token that came with it, to compare it with `at_hash` if the token has that. None only
    /// if you do not have it.
    pub access_token: Option<&'a str>,
}

#[derive(Deserialize)]
struct IdClaims {
    iss: String,
    iat: i64,
    exp: i64,
    sub: String,
    aud: serde_json::Value,
    #[serde(default, deserialize_with = "present_string")]
    azp: Option<String>,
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
    id_token: Option<Sent>,
    expires_in: u64,
    scope: Option<String>,
}

// Even a non-string ID token must not hide the rotated refresh token.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
enum Sent {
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

fn id_key(token: &str) -> Result<String, Refusal> {
    key_id(token, &["JWT"])
}

/// Checks an ID token without asking NyxID. Use a recent [`Jwks`] from the same NyxID.
///
/// After [`Refusal::UnknownKey`], read the keys again and try once more.
pub fn verify_id_token(
    token: &str,
    keys: &Jwks,
    expected: &Expected<'_>,
) -> Result<Person, Refusal> {
    let id = id_key(token)?;
    let Expected {
        client_id,
        issuers,
        nonce,
        access_token,
    } = *expected;
    // A name that is empty would accept a token that has an empty one too.
    if client_id.is_empty() {
        return Err(Refusal::Audience);
    }
    if issuers.is_empty() || issuers.contains(&"") {
        return Err(Refusal::Issuer);
    }
    let claims: IdClaims = keys.claims(&id, token, &[client_id], issuers)?;
    // The signature check already requires the client among the audiences.
    let several = claims.aud.as_array().is_some_and(|all| all.len() > 1);
    if claims
        .azp
        .as_deref()
        .map_or(several, |party| party != client_id)
    {
        return Err(Refusal::Audience);
    }
    rules::started(Some(claims.iat as f64), now())?;
    if let Some(expected) = nonce
        && !claims
            .nonce
            .as_deref()
            .is_some_and(|actual| !expected.is_empty() && same(actual, expected))
    {
        return Err(Refusal::State);
    }
    if let (Some(access), Some(hash)) = (access_token, claims.at_hash)
        && hash != URL_SAFE_NO_PAD.encode(&Sha256::digest(access)[..16])
    {
        return Err(Refusal::Signature);
    }
    if claims.sub.is_empty() {
        return Err(Refusal::Malformed);
    }
    Ok(Person {
        subject: claims.sub,
        issuer: claims.iss,
        name: claims.name,
        email: claims.email,
        email_verified: claims.email_verified == Some(true),
        picture: claims.picture,
        expires: claims.exp,
    })
}

impl NyxId {
    /// Begins a sign-in. It asks NyxID nothing.
    ///
    /// # Panics
    ///
    /// If the operating system has no random numbers, as `HashMap::new` does.
    pub fn start_sign_in(&self, client: &Client, request: &SignInRequest<'_>) -> SignIn {
        let memory = SignInMemory {
            state: random(),
            nonce: random(),
            verifier: random(),
            redirect_uri: request.redirect_uri.to_owned(),
        };
        let mut scopes = vec!["openid"];
        scopes.extend(request.scopes.iter().filter(|scope| **scope != "openid"));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(memory.verifier.expose()));
        let mut address = self.0.address(Endpoint::Authorization);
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
        if let Some(prompt) = request.prompt {
            let value = match prompt {
                Prompt::None => "none",
                Prompt::Login => "login",
                Prompt::Consent => "consent",
                Prompt::LoginConsent => "login consent",
            };
            address.query_pairs_mut().append_pair("prompt", value);
        }
        SignIn { address, memory }
    }

    /// Finishes a sign-in when the browser comes back.
    ///
    /// After an error, begin a new sign-in, because the code may be used up. Only if
    /// [`Error::never_sent`] says so, the same call may come again. Keep a copy of the memory and the
    /// callback if you want that.
    ///
    /// The public keys come first. So if NyxID does not give them, the code is not used up, and no
    /// tokens are lost.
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
        if let Some(issuer) = callback.iss
            && !self.0.issuers.contains(&issuer)
        {
            return Err(Refusal::Issuer.into());
        }
        match callback.error.as_deref() {
            None => {}
            Some("server_error" | "temporarily_unavailable") => {
                return Err(NoAnswer::Status(StatusCode::SERVICE_UNAVAILABLE).into());
            }
            Some(
                "invalid_request"
                | "invalid_scope"
                | "unauthorized_client"
                | "unsupported_response_type",
            ) => return Err(Error::Misconfigured),
            Some(_) => return Err(Refusal::Declined.into()),
        }
        let code = callback.code.ok_or(Refusal::Malformed)?;
        self.0.keys.get(&self.0, Need::Young).await?;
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
        let sent = granted.id_token.as_ref().ok_or(Refusal::Malformed)?;
        let nonce = Some(memory.nonce.expose());
        let person = self
            .person(&client.id, sent, &granted.access_token, nonce)
            .await;
        // A key that is new since a moment ago leads to one more question. The code is used up by now,
        // even if that question never went out.
        let person = person.map_err(|error| match error.never_sent() {
            true => NoAnswer::Lost.into(),
            false => error,
        })?;
        Ok(SignedIn {
            person,
            tokens: granted.tokens(),
        })
    }

    async fn person(
        &self,
        client: &str,
        sent: &Sent,
        access: &Secret,
        nonce: Option<&str>,
    ) -> Result<Person, Error> {
        let Sent::Text(token) = sent else {
            return Err(Refusal::Malformed.into());
        };
        // The header only selects a set of keys. The check that follows decides.
        let id = id_key(token.expose())?;
        let keys = self.0.keys.get(&self.0, Need::Key(&id)).await?;
        let issuers: Vec<&str> = self.0.issuers.iter().map(String::as_str).collect();
        let expected = Expected {
            client_id: client,
            issuers: &issuers,
            nonce,
            access_token: Some(access.expose()),
        };
        Ok(verify_id_token(token.expose(), &keys, &expected)?)
    }

    /// Gets new tokens. The old refresh token is used up, so save the new one before anything else. Then
    /// check whose they are:
    ///
    /// ```no_run
    /// # use nyxid_client::{Client, Error, NyxId, Refusal, Secret, Tokens};
    /// # struct Session { subject: String, refresh: Secret }
    /// # impl Session {
    /// #     async fn save(&mut self, _: &Tokens) -> Result<(), Error> { Ok(()) }
    /// #     async fn end(&mut self) -> Result<(), Error> { Ok(()) }
    /// # }
    /// # async fn renew(nyxid: &NyxId, client: &Client, session: &mut Session) -> Result<(), Error> {
    /// let (tokens, id_token) = match nyxid.refresh(client, &session.refresh).await {
    ///     // The person or NyxID ended the sign-in.
    ///     Err(Error::Refused(_)) => return session.end().await,
    ///     // Keep the session, and try again soon with the same refresh token.
    ///     Err(error) => return Err(error),
    ///     Ok(new) => new,
    /// };
    /// session.save(&tokens).await?;
    /// if let Err(Error::Refused(Refusal::Subject)) = id_token.check(&session.subject).await {
    ///     session.end().await?;
    ///     if let Some(refresh) = &tokens.refresh {
    ///         nyxid.revoke(client, refresh).await?;
    ///     }
    /// }
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The only refusal here is [`Refusal::Declined`], and only that ends a sign-in. After any other error,
    /// use the same token again soon, because NyxID may have used it up. It gives the replacement again for
    /// 120 seconds while the sign-in still counts. After that, an old token can end the whole sign-in. If
    /// [`Error::never_sent`] says so, that time has not begun.
    ///
    /// Allow one refresh at a time across all replicas. Let it run in a task of its own, so that a caller
    /// who leaves does not take the new token along.
    pub async fn refresh(
        &self,
        client: &Client,
        refresh: &Secret,
    ) -> Result<(Tokens, IdToken), Error> {
        let fields = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.expose()),
        ];
        let mut granted = self.grant(About::Refresh, client, &fields).await?;
        let sent = granted.id_token.take();
        let id_token = IdToken {
            nyxid: self.clone(),
            client: client.id.clone(),
            sent: sent.map(|sent| (sent, granted.access_token.clone())),
        };
        Ok((granted.tokens(), id_token))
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
            _ => Err(NoAnswer::Status(status).into()),
        }
    }

    /// Exchanges a code or a refresh token. The only refusal is [`Refusal::Declined`]. With the status
    /// 200, NyxID has used up what it got, so an answer that makes no sense is never a "no".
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
                let granted: Granted = read(status, &body)?;
                let kind = granted.token_type.as_str().unwrap_or_default();
                if !kind.eq_ignore_ascii_case("Bearer") {
                    return Err(NoAnswer::Status(status).into());
                }
                Ok(granted)
            }
            StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED => {
                let error = serde_json::from_slice::<Refused>(&body)
                    .unwrap_or_default()
                    .error;
                match error.as_str() {
                    "invalid_grant" => Err(Refusal::Declined.into()),
                    "temporarily_unavailable" | "server_error" => {
                        Err(NoAnswer::Status(status).into())
                    }
                    _ => Err(Error::Misconfigured),
                }
            }
            _ => Err(NoAnswer::Status(status).into()),
        }
    }
}

fn random() -> Secret {
    let mut bytes = zeroize::Zeroizing::new([0; 32]);
    getrandom::fill(bytes.as_mut_slice()).expect("the operating system has random numbers");
    Secret::new(URL_SAFE_NO_PAD.encode(*bytes))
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

use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{
    Client, Error, NyxId, Refusal, Secret,
    nyxid::{About, name, read},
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
    /// Who they are.
    pub person: Person,
    /// What your server may do for them.
    pub tokens: Tokens,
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
    access_token: Secret,
    refresh_token: Option<Secret>,
    id_token: Option<Secret>,
    expires_in: u64,
    scope: Option<String>,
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
        let mut address =
            Url::parse(&self.0.address("/oauth/authorize")).map_err(|_| Error::Misconfigured)?;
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

    /// Finishes a sign-in when the browser comes back. Forget the memory whatever the result is.
    ///
    /// [`Refusal::Declined`] means that the person or NyxID ended it, or that it took too long. After
    /// [`Error::Unavailable`] or [`Error::Busy`], let the person begin again.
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
        let token = granted.id_token.as_ref().ok_or(Refusal::Malformed)?;
        let claims: IdClaims = self
            .0
            .claims(token.expose(), &[&client.id], &["JWT"])
            .await?;
        let nonce = claims.nonce.ok_or(Refusal::State)?;
        if !same(&nonce, memory.nonce.expose()) {
            return Err(Refusal::State.into());
        }
        let half = &Sha256::digest(granted.access_token.expose())[..16];
        if claims
            .at_hash
            .is_some_and(|hash| hash != URL_SAFE_NO_PAD.encode(half))
        {
            return Err(Refusal::Signature.into());
        }
        if claims.sub.is_empty() {
            return Err(Refusal::Malformed.into());
        }
        let person = Person {
            subject: claims.sub,
            name: claims.name,
            email: claims.email,
            email_verified: claims.email_verified == Some(true),
            picture: claims.picture,
        };
        Ok(SignedIn {
            person,
            tokens: granted.tokens(),
        })
    }

    /// Gets new tokens for somebody who is signed in.
    ///
    /// Each refresh token counts once. Let only one request at a time use it, on all replicas together,
    /// and store the new one before you use anything else of the answer. NyxID ends the whole sign-in if
    /// an old one comes back more than two minutes later.
    ///
    /// [`Error::Refused`] means that the person is signed out. After [`Error::Unavailable`], keep the old
    /// tokens and try again. Do the same after [`Error::Busy`]. NyxID has not seen the token then.
    pub async fn refresh(&self, client: &Client, refresh: &Secret) -> Result<Tokens, Error> {
        let fields = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh.expose()),
        ];
        Ok(self.grant(About::Other, client, &fields).await?.tokens())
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
            .ask(About::Other, self.0.post_form("/oauth/revoke", &form)?)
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
            .ask(about, self.0.post_form("/oauth/token", &form)?)
            .await?;
        if status == StatusCode::OK {
            return read(&body);
        }
        let error = serde_json::from_slice::<Refused>(&body)
            .unwrap_or_default()
            .error;
        match status.as_u16() {
            _ if error == "invalid_grant" => Err(Refusal::Declined.into()),
            400..=407 if error != "temporarily_unavailable" => Err(Error::Misconfigured),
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

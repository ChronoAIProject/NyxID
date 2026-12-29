use http::StatusCode;

/// Why a question has no good answer. Each kind needs a reaction of its own, so match all of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// What the caller sent does not count. Answer 401.
    #[error("NyxID does not vouch for this caller: {0}")]
    Refused(Refusal),
    /// An outage. NyxID did not say yes or no. Answer 503 and sign nobody out.
    #[error("NyxID is not available: {0}")]
    Unavailable(NoAnswer),
    /// NyxID was not asked, because too many questions of this server are open already. It says nothing
    /// about NyxID, and trying again does no harm. Answer 503, and sign nobody out.
    #[error("too many questions to NyxID are open")]
    Busy,
    /// NyxID refuses your own client. Its id, its secret or an approval is wrong. No caller can change
    /// that, so answer 503 and tell whoever runs the server.
    #[error("NyxID refuses this server's own client")]
    Misconfigured,
    /// Your own [store of used identity tokens](crate::SeenOnce) does not answer. It says nothing about
    /// NyxID. Answer 503.
    #[error("the store of used identity tokens does not answer")]
    Store,
}

impl Error {
    /// Whether the question certainly never went out. A code or refresh token in it is still unused, so
    /// the same call can come again at any time while they are valid.
    pub fn never_sent(&self) -> bool {
        matches!(
            self,
            Self::Busy | Self::Unavailable(NoAnswer::Name | NoAnswer::Connection | NoAnswer::Tls)
        )
    }
}

/// What kind of outage it is, for your logs and metrics. It holds no address, token or text of an answer.
///
/// Your app reacts to all of them in the same way. Whether it may send a code or a refresh token again,
/// [`Error::never_sent`] says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum NoAnswer {
    /// The name in NyxID's address leads nowhere. The question never went out.
    #[error("its name has no address")]
    Name,
    /// No connection came about, or the question never went out for another reason.
    #[error("no connection")]
    Connection,
    /// The connection is not secure, for example because of its certificate. The question never went out.
    #[error("no secure connection")]
    Tls,
    /// No answer came in time. NyxID may have acted on the question.
    #[error("too slow")]
    TooSlow,
    /// The connection ended before the answer did. NyxID may have acted on the question. A
    /// [`Transport`](crate::Transport) uses this whenever it is in doubt.
    #[error("the connection was lost")]
    Lost,
    /// An answer that does not say what was asked, with its HTTP status. With 200, its content makes no
    /// sense. NyxID may have acted on the question.
    #[error("an answer of no use with the status {0}")]
    Status(StatusCode),
}

impl From<NoAnswer> for Error {
    fn from(why: NoAnswer) -> Self {
        Self::Unavailable(why)
    }
}

/// Why something does not count. For your logs. Tell the caller no more than that it does not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// It is not a token, or a claim that NyxID always sends is missing.
    #[error("malformed")]
    Malformed,
    /// A header that must come once came twice.
    #[error("sent twice")]
    Twice,
    /// NyxID publishes no key with this name.
    #[error("unknown signing key")]
    UnknownKey,
    /// Somebody changed it, or NyxID did not sign it.
    #[error("wrong signature")]
    Signature,
    /// Another issuer signed it.
    #[error("wrong issuer")]
    Issuer,
    /// It is meant for somebody else.
    #[error("wrong audience")]
    Audience,
    /// Its time is over.
    #[error("expired")]
    Expired,
    /// Its time has not begun.
    #[error("not valid yet")]
    NotYet,
    /// It is a different kind of token, such as a refresh token or one that is bound to a key.
    #[error("wrong kind of token")]
    Kind,
    /// NyxID issued it to an app or a service account that is not in [`Accepted`](crate::Accepted).
    #[error("issued to another client")]
    Client,
    /// It is good for certain things only. Either you did not set
    /// [`Accepted::limited`](crate::Accepted::limited), or NyxID names other things than the token does.
    #[error("good for certain things only")]
    Limited,
    /// Its claims about who is calling do not fit together.
    #[error("contradictory caller")]
    Contradiction,
    /// This identity token was used before.
    #[error("used before")]
    Again,
    /// NyxID says that it no longer counts.
    #[error("no longer active")]
    Inactive,
    /// NyxID answered for someone else.
    #[error("another subject")]
    Subject,
    /// The browser came back from a sign-in that did not start there.
    #[error("another sign-in")]
    State,
    /// The person or NyxID ended the sign-in.
    #[error("sign-in ended")]
    Declined,
}

impl From<Refusal> for Error {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

/// What is wrong with the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SettingsError {
    /// It must be `https`, or `http` on this computer, with no user name, query or fragment.
    #[error(
        "each address of NyxID must be https, or http on this computer, and have no user name, query or fragment"
    )]
    Address,
    /// A list of issuers or audiences is empty, or a name in it is.
    #[error("NyxID needs at least one issuer and one audience, and none of them may be empty")]
    Empty,
    /// The public key cache lifetime is outside the supported range.
    #[error("keep public keys for five seconds to five minutes")]
    KeyCacheLifetime,
    /// The name or version of your product has a character that a user agent cannot have, such as a
    /// space, a slash or a line break.
    #[error("the name and version of the product must be plain words without spaces and slashes")]
    Product,
    /// The HTTP client cannot start, or there is none because the feature `reqwest` is off and the
    /// [builder](crate::Builder::transport) got no transport.
    #[error(
        "the HTTP client cannot start. Without the feature `reqwest`, the builder needs a transport"
    )]
    Http,
}

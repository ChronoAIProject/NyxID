/// Why there is no answer about a caller. Each kind needs a reaction of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    /// What the caller sent does not count. Answer 401.
    #[error("NyxID does not vouch for this caller: {0}")]
    Refused(Refusal),
    /// The transport knows the request was never sent. It is safe to try again.
    #[error("the request to NyxID was not sent")]
    NotSent,
    /// NyxID may have processed the request. Answer 503 and sign nobody out.
    /// See [`NyxId::refresh`](crate::NyxId::refresh) for the retry window.
    #[error("NyxID does not answer")]
    Unavailable,
    /// NyxID was not asked, because too many questions of this server are open already. It says nothing
    /// about NyxID, and trying again does no harm. Answer 503, and sign nobody out.
    #[error("too many questions to NyxID are open")]
    Busy,
    /// NyxID refuses your own client. Its id, its secret or an approval is wrong. No caller can change
    /// that, so answer 503 and tell whoever runs the server.
    #[error("NyxID refuses this server's own client")]
    Misconfigured,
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
    /// It must be `https`, or `http` on this computer, with no query, fragment or user name.
    #[error("the address of NyxID must be https, or http on this computer")]
    Address,
    /// A value that must be there is empty.
    #[error("an issuer and an audience must not be empty")]
    Empty,
    /// The HTTP client cannot start, or no transport was supplied without the `reqwest` feature.
    #[error("the HTTP client cannot start")]
    Http,
}

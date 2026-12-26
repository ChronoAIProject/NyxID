//! Sign people in with NyxID and check who is calling, for Rust servers and desktop apps.
//!
//! A server meets NyxID in up to four ways. Use the ones that you need.
//!
//! | The request has | Check it with |
//! | --- | --- |
//! | `X-NyxID-Identity-Token`, which NyxID's proxy adds | [`NyxId::identity`] |
//! | `Authorization: Bearer` with an access token | [`NyxId::access_token`], then [`NyxId::confirm`] |
//! | `Authorization: Bearer` with an agent key | [`NyxId::agent_key`] |
//! | A browser that wants to sign in | [`NyxId::start_sign_in`] and [`NyxId::finish_sign_in`] |
//!
//! [`NyxId::memberships`] and [`NyxId::profile`] say who belongs to an organization,
//! [`NyxId::can_sign_in`] says whether somebody's account still works, and [`events::read`] reads what
//! NyxID sends when something that you remember is no longer true.
//!
//! The library says who is calling. What they may do is for your server to decide. It keeps no
//! session, stores nothing except NyxID's public keys, and depends on no web framework.
//!
//! # Three rules that it keeps for you
//!
//! 1. **A token for another app does not count.** Every access token of NyxID names the same audience,
//!    so a signature alone lets the tokens of every other app in. You must say which clients count, in
//!    [`Accepted`].
//! 2. **An agent is never taken for its owner.** For an agent, `subject` is the person whose account it
//!    uses. Only [`Identity::person`] and [`AccessToken::person`] say that a person called.
//! 3. **No answer is not a no, and never a yes.** [`Error::Unavailable`] means that NyxID did not say, and
//!    [`Error::Busy`] or [`Error::NotSent`] that it was not asked. Answer 503 and keep the person signed in.

#[cfg(not(any(feature = "aws-lc-rs", feature = "rust-crypto")))]
compile_error!("choose one of the features `aws-lc-rs` and `rust-crypto` to check signatures with");
#[cfg(all(feature = "aws-lc-rs", feature = "rust-crypto"))]
compile_error!("choose only one of the features `aws-lc-rs` and `rust-crypto`");

mod ask;
mod error;
pub mod events;
mod headers;
mod keys;
mod nyxid;
mod once;
mod rules;
mod secret;
mod sign_in;
mod tokens;
mod transport;

pub use ask::{AgentKeyAnswer, Check, LiveToken, Membership, Profile, Role};
pub use error::{Error, Refusal, SettingsError};
pub use headers::{IDENTITY_HEADER, bearer, identity_token, is_agent_key};
pub use keys::Jwks;
pub use nyxid::{Aliases, Builder, Client, Endpoint, NyxId, Service, Settings};
pub use once::{InMemory, SeenOnce, StoreUnavailable};
pub use rules::{Agent, AgentKey, Caller, Holder};
pub use secret::Secret;
pub use sign_in::{
    Callback, Person, Refreshed, SignIn, SignInMemory, SignInRequest, SignedIn, Tokens, VerifiedId,
    verify_id_token,
};
pub use tokens::{Accepted, AccessToken, Assertion, Identity};
pub use transport::{ResponseFuture, Transport, TransportError};

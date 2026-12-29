//! Sign people in with NyxID and check who is calling, for Rust servers, desktop apps and web pages.
//!
//! For `wasm32-unknown-unknown`, turn off default features, enable `browser` and `rust-crypto`,
//! and supply a [transport](Builder::transport) for your page. Use a [public client](Client::public).
//!
//! Use the checks that match your request.
//!
//! | The request has | Check it with |
//! | --- | --- |
//! | `X-NyxID-Identity-Token`, which NyxID's proxy adds | [`NyxId::identity`] |
//! | `X-NyxID-Delegation-Token`, to act for the subject | [`NyxId::delegation`] |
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
//!    [`Error::Busy`] that it was not asked. Answer 503 and keep the person signed in.

#[cfg(not(any(feature = "aws-lc-rs", feature = "rust-crypto")))]
compile_error!("choose one of the features `aws-lc-rs` and `rust-crypto` to check signatures with");
#[cfg(all(feature = "aws-lc-rs", feature = "rust-crypto"))]
compile_error!("choose only one of the features `aws-lc-rs` and `rust-crypto`");

mod ask;
#[cfg(feature = "device-sign-in")]
pub mod device;
mod error;
pub mod events;
mod headers;
mod keys;
mod nyxid;
mod once;
mod platform;
mod rules;
mod secret;
mod sign_in;
mod tokens;
mod transport;

pub use ask::{AgentKeyAnswer, Check, LiveToken, Membership, Profile, Role};
pub use error::{Error, NoAnswer, Refusal, SettingsError};
pub use headers::{
    DELEGATION_HEADER, IDENTITY_HEADER, bearer, delegation_token, identity_token, is_agent_key,
};
pub use keys::Jwks;
pub use nyxid::{Builder, Client, Endpoint, NyxId, Service};
pub use once::{InMemory, SeenOnce, StoreUnavailable};
pub use rules::{Agent, AgentKey, Caller, Holder};
pub use secret::Secret;
pub use sign_in::{
    Callback, Expected, IdToken, Person, Prompt, SignIn, SignInMemory, SignInRequest, SignedIn,
    Tokens, verify_id_token,
};
pub use tokens::{Accepted, AccessToken, Assertion, Delegation, DelegationOrigin, Identity};
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub use transport::on_page;
pub use transport::{ResponseFuture, Transport};

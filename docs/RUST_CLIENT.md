# Rust client for NyxID

`crates/nyxid-client` lets Rust servers and desktop apps sign people in with NyxID and check who is
calling. NyxID's own backend does not use it.

The [API documentation](../crates/nyxid-client/src/lib.rs) describes each function, and
[`examples/server.rs`](../crates/nyxid-client/examples/server.rs) is a small server that uses most of
them.

## Add it to a server

```toml
[dependencies]
nyxid-client = { git = "https://github.com/ChronoAIProject/NyxID", rev = "<full commit>" }
```

Pin a full commit of the branch
[`nyxid-client`](https://github.com/ChronoAIProject/NyxID/commits/nyxid-client). It holds only this
library, so Cargo downloads a few hundred kilobytes and not all of NyxID. A commit of any other branch
works too. The library has no release tags, and it is not on crates.io. It needs Rust 1.93 and a Tokio
runtime, and it depends on no web framework.

One feature chooses the library that checks signatures: `aws-lc-rs`, the default, or `rust-crypto`.
The build stops unless exactly one is on. If your server also uses `jsonwebtoken` 12, give it the same
one.

## In a desktop app

Use `Client::public` and open the sign-in address in the system browser. Keep the sign-in memory
private until the browser comes back. Keep tokens in the operating system's secure store.

The default `reqwest` feature supplies a reqwest 0.12 client. To omit it, set
`default-features = false` and choose a signature library, for example `features = ["aws-lc-rs"]`.
Without `reqwest`, supply a transport or construction returns `SettingsError::Http`.

Here is an adapter for an app that uses reqwest 0.13 and http 1. Configure your proxy or company
certificate on the app's client. Send each request once, follow no redirects and never log headers
or bodies. Stop reading if the answer exceeds the given limit. Dropping the future must stop the work.

```rust,ignore
use http::{Request, Response};
use nyxid_client::{Endpoint, NyxId, ResponseFuture, Settings, Transport, TransportError};

struct Desktop(reqwest::Client);

impl Transport for Desktop {
    fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
        use TransportError::{NotSent, Unknown};
        Box::pin(async move {
            let request = request.try_into().map_err(|_| NotSent)?;
            let mut reply = self.0.execute(request).await.map_err(|error| {
                if error.is_connect() { NotSent } else { Unknown }
            })?;
            let mut body = Vec::new();
            while let Some(chunk) = reply.chunk().await.map_err(|_| Unknown)? {
                if chunk.len() > limit - body.len() {
                    return Err(Unknown);
                }
                body.extend_from_slice(&chunk);
            }
            Response::builder().status(reply.status()).body(body).map_err(|_| Unknown)
        })
    }
}

let http = reqwest::Client::builder()
    .timeout(std::time::Duration::from_secs(20))
    .redirect(reqwest::redirect::Policy::none())
    .retry(reqwest::retry::never())
    .build()?;
let nyxid = NyxId::builder(Settings::at("https://api.example.com"))
    .transport(Desktop(http))
    .grant_timeout(None)
    .endpoint(Endpoint::Authorization, "https://login.example.com/authorize")
    .build()?;
```

Set only the endpoints that differ. The others keep their paths under `settings.url`.
Use trusted configuration for all addresses. Each must use HTTPS or local HTTP
(`localhost`, `127.0.0.1` or `[::1]`). Leave out credentials, queries and fragments.
No answer can change these addresses.

`grant_timeout(None)` leaves the sign-in and refresh exchanges to the transport's timer.
Use `Some(duration)` to set a library deadline. Other requests, including the separate key lookup,
keep the five-second limit. The queue still waits at most two seconds.

To verify an ID token offline, read a trusted, recent JWKS document with `Jwks::from_json`.
Call `verify_id_token(token, &keys, client_id, &issuers, access_token, nonce)`.
Supply the access token to check `at_hash` when present. Supply the original nonce to require a
match. The result gives the signed issuer and person. Reload keys on `Refusal::UnknownKey`.
A bad signature gives `Refusal::Signature`.

## From 0.1 to 0.2

Keep `NyxId::new` or `NyxId::with_aliases` with the default features. If you disabled defaults,
enable `reqwest` alongside your signature library to keep the built-in transport.

`SignInMemory` keeps the four string fields `state`, `nonce`, `verifier` and `redirect_uri`.
These names are stable. Future fields must have defaults. An update can finish a pending sign-in.

Sign-in and refresh require a Bearer grant, ignoring case. `SignedIn.issuer` gives the issuer
in the token. Include it or use `..` when matching `SignedIn`. ID tokens need an integer `iat`.
Both `iat` and `nbf` may be up to five seconds ahead. Tokens expire at `exp`, with no extra time.
These checks also apply offline.

`refresh` takes the same arguments. It returns `Refreshed`. Read the new tokens from
`result.tokens` and check `result.id_token` separately. When you know the signed-in subject,
use `refresh_for(client, refresh, subject)`. Handle the new `Error::NotSent` in exhaustive matches.
See [retry and storage rules](#what-it-asks-and-what-it-keeps).

`profile` keeps `Refusal::Inactive` for a 403 with `"error":"forbidden"` and numeric `"error_code":1002`. Other 403 responses give `Error::Unavailable`.

## What NyxID needs

| To use | Set in NyxID |
| --- | --- |
| Sign-in | An OAuth client with your redirect address |
| `confirm`, `agent_key`, `memberships`, `can_sign_in`, `check_client` | A confidential OAuth client |
| `identity` | A catalog service with `identity_propagation_mode` set to `jwt` or `both` |
| `Identity::caller` | [Principal claims](SECURITY.md#principal-claims) on that service |
| `agent_key` | Your client in the service's [`introspection_client_ids`](AGENT_ISOLATION.md#service-bound-agent-key-introspection) |
| `memberships`, `can_sign_in` | Approval of your client for [membership checks](API.md#post-oauthorganization-memberships) |
| `events::read` | Your receiver for [identity events](SECURITY.md#identity-events) |

Call `check_client` when the server starts, so that a wrong secret shows before the first person comes.
Later, `Error::Misconfigured` says that NyxID refuses your client. NyxID up to 0.80.1 instead gives such
a client the same answer as for a token that has ended. Ask `check_client` again before you sign many
people out at once.

## A NyxID with two names

While NyxID moves to another address, each app chooses whether its tokens name the old address or the
new one. Accept both. `Settings` keeps the first name, and `Aliases` has the others:

```rust,ignore
let settings = Settings::at("https://old-api.example.com");
let aliases = Aliases {
    issuers: vec!["https://api.example.com".into()],
    audiences: vec!["https://api.example.com".into()],
};
let nyxid = NyxId::with_aliases(settings, aliases)?;
```

- A token counts if its issuer is one of the issuers and its audience is one of the audiences. Every
  other check stays as it is, and people and agents have the same ids under both names.
- Only the API address and explicit endpoint settings decide where requests go. Aliases are never opened.
- Accept both names on every replica before you let an app of yours change to the new one.
- `Assertion::once` works across replicas with different settings, because its ids take the name that
  the token has.
- Name only one NyxID. Another one has other people under its ids.

## Rules

- **Accept only your own clients.** Every access token of NyxID names the same audience. `access_token`
  therefore needs an `Accepted` list, and refuses a token of any other client.
- **Do not take an agent for its owner.** For an agent, `subject` is the person whose account it uses.
  `person()` returns an id only when a person called. A caller whose kind NyxID does not state is not a
  person.
- **Do not turn silence into an answer.** `Error::Unavailable` means that NyxID did not say, and
  `Error::Busy` or `Error::NotSent` that it was not asked. Answer 503 and keep the session.
  `Error::Refused` is a definite no. Write its reason to your log and do not send it to the caller.
- **Use an identity token once.** `identity` returns an `Assertion`. Choose `once` with a store that all
  replicas share. `InMemory` is for a server with one replica. For a request that only reads, choose
  `repeatable`: NyxID sends the same token again when it repeats such a request through another node.
- **Check that a request has one identity.** A request can carry both an identity token and an
  `Authorization` header. Refuse it, or decide which one counts and refuse the request if they disagree.
- **End sessions yourself.** An access token works until it expires, at most 15 minutes by default,
  also after its person signs out. `confirm` notices a closed account, a removed client and withdrawn
  consent. It does not notice a sign-out. End every session of the person on `Change::TokensRevoked`
  and `Change::UserDisabled`. `Change::SessionRevoked` means that one browser signed out of NyxID.
  Decide whether your server follows it.
- **Limit wrong agent keys.** Each key that nobody knows costs a question to NyxID. Limit how many one
  address may send in a minute, before you call `agent_key`.

## What it asks and what it keeps

By default a question takes at most 5 seconds. Up to 32 questions about agent keys run at once,
32 about sign-ins and 32 about everything else. Public key requests run one at a time. The library
rejects redirects and answers over 1 MiB with any transport. The built-in transport follows no
redirect and uses no proxy from the environment. The library never retries a request.
HTTP 408, 425, 429 and all statuses from 500 up mean `Error::Unavailable`. Only HTTP 400
or 401 with `invalid_grant` can decline a grant.

A question may wait for room for 2 of these seconds. After that it ends as `Error::Busy`. NyxID has not
seen it, so trying again does no harm, and it does not show an outage. If it comes often, your server
asks more than NyxID can answer in time. Keep answers for a moment, or limit how many questions one
caller can cause.

It keeps only NyxID's public keys, for 60 seconds. When NyxID does not answer for longer than that, no
token can be checked, and every check returns `Error::Unavailable`. An unknown key id leads to a new
question at most every 5 seconds. `forget_keys` ends the 60 seconds early.

`confirm`, `agent_key`, `memberships`, `can_sign_in` and `profile` ask NyxID each time. If your server
keeps an answer, choose how long, and drop it when an [identity event](SECURITY.md#identity-events) says
that it is no longer true. Forget everything that you keep when `events::read` returns `Change::Unknown`.

Allow only one refresh at a time across all replicas. Save the new refresh token before acting on
`result.id_token`. An error there never undoes a successful rotation. Do not use an unverified
identity. `Ok(Some(id))` gives the signed issuer and person. `Ok(None)` means no ID token came
and no subject could be checked. On `Refusal::Subject`, reject the change of person and revoke the
new refresh token. `scopes: None` keeps the previous scopes. `revoke` succeeds even if there was
nothing to end.

- `TransportError::NotSent` becomes `Error::NotSent`. The built-in client reports this on a
  connection failure. Like `Error::Busy`, this attempt did not spend the code or refresh token.
  Try again whenever convenient while it is valid. Keep a copy of the sign-in memory and callback
  if you plan to retry. A failed key lookup after sending the code gives `Error::Unavailable` even
  if the key request itself never went out.
- `TransportError::Unknown` becomes `Error::Unavailable`. This includes a timeout during the
  exchange. The server may already have processed the request. For a sign-in, start again.
  Replaying a used authorization code can revoke tokens.
- For an uncertain refresh, retry the same token promptly. NyxID allows 120 seconds from
  rotation to recover an active replacement for an otherwise valid OAuth grant. It checks up
  to five successors and still checks the client and consent. Explicit revocation and consumed
  legacy grants without a consent revision do not qualify. A later unsent attempt does not restart
  the clock. If the window may have passed, start a new sign-in. Late reuse can revoke the whole
  token family.

Your app manages sessions, cookies, permissions and token storage.

## Changes to NyxID's tokens and answers

[`contract/claims.json`](../crates/nyxid-client/contract/claims.json) has an example of each token and
answer that the library reads. NyxID's tests compare what NyxID signs and answers with these examples,
and the library's tests read them. A change that breaks an example breaks every product that uses the
library. [Its README](../crates/nyxid-client/contract/README.md) says how to make one.

## Publish a change

After a change to `crates/nyxid-client` is on `dev`, a maintainer adds it to the branch `nyxid-client`:

```bash
git fetch origin
git push origin "$(git subtree split -q --prefix crates/nyxid-client origin/dev):refs/heads/nyxid-client"
```

The same history always gives the same commits, so this never needs a forced push. Commits that a
product has pinned stay on the branch.

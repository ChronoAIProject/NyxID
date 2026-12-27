# Rust client for NyxID

`nyxid-client` 0.4.0 lets Rust apps sign people in with NyxID on a server, on a device or
[in a web page](#in-a-web-page). Servers can also check who is calling.
NyxID's own backend does not use it.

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
works too. The library has no release tags, and it is not on crates.io. It needs Rust 1.93.
Native apps need a Tokio runtime. No web framework is required.

```rust,ignore
let nyxid = NyxId::builder("https://nyx-api.example.com")
    .product("my-app", "1.0")
    .build()?;
if let Err(error @ Error::Misconfigured) = nyxid.check_client(&client).await {
    return Err(error.into());
}
```

Make one `NyxId` when the server starts and share it. [`check_client`](#what-nyxid-needs) shows a wrong
secret before the first person comes. After any other error of it, start anyway, because an outage ends by
itself.

NyxID sees `my-app/1.0 nyxid-client/0.4.0` as the user agent, so whoever runs it knows which product asks.
Give a name and a version there and nothing else, above all nothing about a person or a computer.

One feature chooses the library that checks signatures: `aws-lc-rs`, the default, or `rust-crypto`.
The build stops unless exactly one is on. The choice counts for the whole build, because Cargo joins the
features of everything that it builds together. So two programs of one workspace cannot choose
differently, and if your server also uses `jsonwebtoken` 12, give it the same one.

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
use nyxid_client::{Endpoint, NoAnswer, NyxId, ResponseFuture, Transport};

struct Desktop(reqwest::Client);

impl Transport for Desktop {
    fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
        Box::pin(async move {
            let request = request.try_into().map_err(|_| NoAnswer::Connection)?;
            let mut reply = self.0.execute(request).await.map_err(|error| {
                if error.is_connect() {
                    NoAnswer::Connection
                } else if error.is_timeout() {
                    NoAnswer::TooSlow
                } else {
                    NoAnswer::Lost
                }
            })?;
            let mut body = Vec::new();
            while let Some(chunk) = reply.chunk().await.map_err(|_| NoAnswer::Lost)? {
                if chunk.len() > limit - body.len() {
                    return Err(NoAnswer::Status(reply.status()));
                }
                body.extend_from_slice(&chunk);
            }
            let mut response = Response::new(body);
            *response.status_mut() = reply.status();
            Ok(response)
        })
    }
}

let http = reqwest::Client::builder()
    .timeout(std::time::Duration::from_secs(20))
    .redirect(reqwest::redirect::Policy::none())
    .retry(reqwest::retry::never())
    .pool_idle_timeout(std::time::Duration::from_secs(30))
    .build()?;
let nyxid = NyxId::builder("https://api.example.com")
    .product("my-app", "1.0")
    .transport(Desktop(http))
    .grant_timeout(None)
    .endpoint(Endpoint::Authorization, "https://login.example.com/authorize")
    .build()?;
```

`NoAnswer::Name`, `Connection` and `Tls` promise that the request never went out, so return them only
then. In doubt, return `NoAnswer::Lost`.

Set only the endpoints that differ. The others keep their paths under the address of NyxID.
Use trusted configuration for all addresses. Each must use HTTPS or local HTTP
(`localhost`, `127.0.0.1` or `[::1]`). Leave out credentials, queries and fragments.
No answer can change these addresses.

`grant_timeout(None)` leaves the sign-in and refresh exchanges to the transport's timer.
Use `Some(duration)` to set a library deadline. Other requests, including the separate key lookup,
keep the five-second limit. The queue still waits at most two seconds.

To verify an ID token offline, read a trusted, recent JWKS document with `Jwks::from_json`:

```rust,ignore
let person = verify_id_token(token, &keys, &Expected {
    client_id: "my-client",
    issuers: &["https://api.example.com"],
    nonce: Some(nonce),
    access_token: Some(access_token),
})?;
```

With a nonce, the token must have the same one. With an access token, `at_hash` must fit it if the token
has that. Leave out neither unless you do not have it. Reload the keys on `Refusal::UnknownKey`.
A bad signature gives `Refusal::Signature`.

## In a web page

For `wasm32-unknown-unknown`, set `default-features = false` and
`features = ["browser", "rust-crypto"]`. Use `Client::public`. A page cannot keep a client secret.
The page needs no Tokio runtime. On native targets the `browser` feature has no effect.
`NyxId` stays `Send + Sync + Clone` and its futures stay `Send` on both targets.

Supply a transport through `Builder::transport`. Here `fetch_once` is your app's async Fetch adapter.
It returns `Result<http::Response<Vec<u8>>, NoAnswer>` and can hold JavaScript values across
an await. `on_page` runs it locally and returns a `Send` future.

```rust,ignore
use http::Request;
use nyxid_client::{ResponseFuture, Transport, on_page};

struct Page;

impl Transport for Page {
    fn send(&self, request: Request<Vec<u8>>, limit: usize) -> ResponseFuture<'_> {
        on_page(fetch_once(request, limit))
    }
}
```

Send once with credentials omitted and redirects set to `error`. Respect the [body limit](#in-a-desktop-app).
Keep an `AbortController` guard in `fetch_once`. When the caller drops the returned future,
the page drops the work and the guard must abort Fetch. The library leaves `User-Agent` to the
browser, even with `product`. Use only `content-type`, `authorization`, `accept` and `dpop`.

The library stores no tokens and takes no lock across tabs. Use one lock per session across all
tabs, for example with Web Locks. Hold it while you read the latest token, refresh and save the
replacement. If a page closes during refresh, NyxID can return the replacement for only
[120 seconds after the first exchange](#sign-ins-and-new-tokens). After that, sign in again.

All checks remain available. Check incoming access tokens, assertions and identity events on
your server. Use `SeenOnce` there to stop replays.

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

The name of NyxID in its tokens is usually its address, and the library expects that. While NyxID moves
to another address, each app chooses whether its tokens name the old address or the new one. Accept
both. Each list is complete, so it has the first name too:

```rust,ignore
let names = ["https://old-api.example.com", "https://api.example.com"];
let nyxid = NyxId::builder("https://old-api.example.com")
    .issuers(names)
    .audiences(names)
    .build()?;
```

- A token counts if its issuer is one of the issuers and its audience is one of the audiences. Every
  other check stays as it is, and people and agents have the same ids under both names.
- Only the address and the endpoints that you set decide where requests go. The library never opens a
  name from these lists.
- Write each name exactly as it stands in the tokens, usually without a slash at the end. The library
  drops such a slash from the address, but takes the names in these lists as they are.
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
- **Do not turn silence into an answer.** Only `Error::Refused` is a no. Answer 401, write its reason to
  your log and do not send it to the caller. After every other error, answer 503 and keep the session.
  [What an error means](#what-an-error-means) has the list.
- **Save new tokens before you check them.** The old refresh token is used up by then.
  [Sign-ins and new tokens](#sign-ins-and-new-tokens) has the order.
- **Know what a token is good for.** NyxID can sign a token that is good for certain things only and names
  them in `authorization_details`. `access_token` refuses it with `Refusal::Limited`. If your server
  understands such tokens, set `Accepted::limited`, compare `AccessToken::details` with each request, and
  refuse every entry and field that you do not know. `confirm` checks that NyxID still names the same ones.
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

## What an error means

| `Error` | What happened | What to do |
| --- | --- | --- |
| `Refused(Refusal)` | A definite no, about the caller | Answer 401 |
| `Unavailable(NoAnswer)` | An outage. NyxID did not say yes or no | Answer 503 |
| `Busy` | Too many questions of your server are open, so NyxID was not asked. It shows no outage | Answer 503 |
| `Misconfigured` | NyxID refuses your own client | Answer 503 and tell whoever runs the server |
| `Store` | Your store of used identity tokens does not answer | Answer 503 |

`NoAnswer` names the kind of outage for your log and your metrics. It never holds an address, a token or
a text from NyxID. Your server reacts to all kinds in the same way.

| `NoAnswer` | What happened |
| --- | --- |
| `Name` | The name in the address leads nowhere |
| `Connection` | No connection came about |
| `Tls` | The connection is not secure, for example because of its certificate |
| `TooSlow` | No answer came in time |
| `Lost` | The connection ended before the answer did |
| `Status(status)` | An answer that does not help. With status 200, its content makes no sense |

After the first three and after `Busy`, the question certainly never went out. `Error::never_sent` says
so. After the others, NyxID may have acted on it.

Of the HTTP statuses, 408, 425, 429 and all from 500 up are always an outage. Only 400 or 401 with
`invalid_grant` can decline a sign-in or new tokens.

## Sign-ins and new tokens

To ask NyxID for a fresh login and consent, use
`SignInRequest::new(redirect_uri).prompt(Prompt::LoginConsent)`. Use `Prompt::Login` or
`Prompt::Consent` for just one. `Prompt::None` asks for a silent sign-in. Omit the call to
leave `prompt` out of the address.

A code and a refresh token count once. The library never sends one twice, and new tokens reach you before
anything else can fail:

```rust,ignore
let (tokens, id_token) = match nyxid.refresh(&client, &session.refresh).await {
    Err(Error::Refused(_)) => return session.end().await,
    Err(error) => return Err(error), // Keep the session and try again soon.
    Ok(new) => new,
};
session.save(&tokens).await?;
if let Err(Error::Refused(Refusal::Subject)) = id_token.check(&session.subject).await {
    session.end().await?;
    if let Some(refresh) = &tokens.refresh {
        nyxid.revoke(&client, refresh).await?;
    }
}
```

- **Only a refusal ends the sign-in.** From `refresh` it is always `Refusal::Declined`. An answer that
  makes no sense is `Unavailable`, although NyxID has used up the old token by then.
- **Save first, then check.** `refresh` asks for nothing but the tokens. `IdToken::check` may ask for the
  public keys. `Refusal::Subject` says that the tokens belong to somebody else. After any other error,
  nobody knows. The tokens stay good, and you may check again. `Ok(None)` means that NyxID sent no ID
  token.
- **Another request can read the session between the two.** The access token says whose it is, so compare
  `AccessToken::subject` with the person of the session whenever you use one.
- **Refresh one at a time across all replicas**, in a task of its own. If the caller leaves and takes the
  task along, the new token is lost.
- **After an outage, use the same refresh token again soon.** NyxID gives the replacement again for 120
  seconds from the first time, up to five replacements further on, while the client and the consent still
  count. It does not do so for a token that was revoked, or that belongs to an old grant without a
  consent revision. After that time, an old token can end the whole sign-in, so start a new one. After
  `Error::never_sent`, that time has not begun.
- **Start a sign-in again after an error.** A code that comes twice can revoke tokens. Only after
  `Error::never_sent` may the same call come again. Keep a copy of the memory and the callback if you want
  that.
- `finish_sign_in` gets the public keys before it sends the code. So in an outage of the keys, no code is
  used up and no tokens are lost.
- `Tokens::scopes` is `None` if the scopes are the same as before.
- `revoke` succeeds even if there was nothing to end.

`SignInMemory` keeps the four string fields `state`, `nonce`, `verifier` and `redirect_uri`. These names
are stable, and new fields have defaults. So a sign-in that begins on one version ends on another.

An ID token needs an integer `iat`. Both `iat` and `nbf` may be up to five seconds ahead. Every token
ends at `exp`, with no extra time.

## What it asks and what it keeps

By default a question takes at most 5 seconds. Up to 32 questions about agent keys run at once,
32 about sign-ins and 32 about everything else. Public key requests run one at a time. The library
rejects redirects and answers over 1 MiB with any transport. The built-in transport follows no
redirect and uses no proxy from the environment. The library never retries a request.

A question may wait for room for 2 of these seconds. After that it ends as `Error::Busy`. If that comes
often, your server asks more than NyxID can answer in time. Keep answers for a moment, or limit how many
questions one caller can cause.

The built-in transport closes a connection that was idle for 30 seconds. If the other side closes it
first, a question that is just on its way gets `NoAnswer::Lost`. Servers and load balancers usually wait
for 60 seconds or longer, so half of that leaves room. Behind one that waits for less, bring your own
[transport](#in-a-desktop-app).

It keeps only NyxID's public keys, for 60 seconds. When NyxID does not answer for longer than that, no
token can be checked, and every check returns `Error::Unavailable`. An unknown key id leads to a new
question at most every 5 seconds. `forget_keys` ends the 60 seconds early. `check_keys` asks for them
unless they came in the last 5 seconds. So it shows an outage before the kept keys run out, and its end.

`confirm`, `agent_key`, `memberships`, `can_sign_in` and `profile` ask NyxID each time. If your server
keeps an answer, choose how long, and drop it when an [identity event](SECURITY.md#identity-events) says
that it is no longer true. Forget everything that you keep when `events::read` returns `Change::Unknown`.

Your app manages sessions, cookies, permissions and token storage.

## In your own tests

No struct that the library returns can be written as a literal, because it may get new fields. Make one
with `new` and set what you need:

```rust,ignore
let mut person = Person::new("some id", "https://nyx-api.example.com");
person.name = Some("A Person".into());
```

Use these only in tests, because nothing checks what you give them. Only `AgentKey::new` is also for a
server that remembers a key. `AccessToken` has no `new`, so whoever has one knows that the library has
checked it.

## From 0.3 to 0.4

Native apps need no changes. A pending sign-in works in either version. In a web page,
[enable the browser features](#in-a-web-page) and supply your transport. You can remove
the separate `getrandom/wasm_js` setting for this library.

## From 0.2 to 0.3

What is stored stays the same. A sign-in that begins on 0.2 ends on 0.3, and the other way round.

| 0.2 | 0.3 |
| --- | --- |
| `NyxId::new(Settings::at(url))` | `NyxId::new(url)` |
| `Settings { url, issuer, audience }`, `Aliases`, `with_aliases` | `NyxId::builder(url).issuers(all).audiences(all).build()` |
| `Error::Unavailable` | `Error::Unavailable(_)` |
| `Error::NotSent` | `Error::Unavailable(_)`, and `error.never_sent()` |
| `Error::Unavailable` from `Assertion::once` | `Error::Store` |
| `TransportError::NotSent`, `TransportError::Unknown` | `NoAnswer::Connection`, `NoAnswer::Lost` |
| `SignInRequest { redirect_uri, scopes }` | `SignInRequest::new(redirect_uri).scopes(scopes)` |
| `start_sign_in(..)?` | `start_sign_in(..)`. It cannot fail |
| `SignedIn::issuer`, `VerifiedId::issuer` | `Person::issuer` |
| `refresh`, then `result.tokens` and `result.id_token` | `let (tokens, id_token) = refresh(..)`, then `id_token.check(subject)` |
| `refresh_for(client, refresh, subject)` | The same two calls |
| `Err(Refusal::Kind)` for a grant with another `token_type` | `Error::Unavailable(_)` |
| `verify_id_token(token, keys, client_id, issuers, access_token, nonce)` | `verify_id_token(token, keys, &Expected { .. })`. It gives a `Person` or a `Refusal` |
| `Jwks::from_json(..)?` | It gives an `Option` |
| `Client { id, secret }` | `Client::confidential(id, secret)` or `Client::public(id)` |
| `Accepted { clients, service_accounts }` | `Accepted::clients(clients)`, then set `service_accounts` |
| Literals and full patterns of structs that come back | [`new`](#in-your-own-tests), and `..` in patterns |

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

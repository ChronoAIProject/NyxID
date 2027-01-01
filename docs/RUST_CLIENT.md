# Rust client for NyxID

`nyxid-client` 0.6.0 lets Rust apps sign people in with NyxID on a server, on a device or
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

NyxID sees `my-app/1.0 nyxid-client/0.6.0` as the user agent, so whoever runs it knows which product asks.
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

`question_timeout` sets one deadline for every request, including public-key reads and the complete
response body. It defaults to five seconds. `grant_timeout(None)` leaves only sign-in and refresh
exchanges to the transport's timer. Use `Some(duration)` to override those exchanges. The queue still
waits at most two seconds. `key_cache_lifetime` controls how long a successful public-key document is
reused. It defaults to 60 seconds and accepts five seconds through five minutes.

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

## Sign in with a short code or QR code

Enable `device-sign-in` on native or web builds. In a page, also use the
[browser setup](#in-a-web-page). The `/api/v1/auth` routes, including preview and approval,
allow cross-origin requests only from configured origins (the frontend, its aliases and
`CORS_ALLOWED_ORIGINS`). Omit cookies. The page receives the same token result as a terminal.

```rust,ignore
use nyxid_client::device::{Grant, Requester};

let request = nyxid.request_device(&Requester::default()).await?;
show_separately(request.verification_uri(), request.user_code().expose());
match request.wait().await? {
    Grant::Account(session) => save_account(session).await?,
    Grant::AgentKey(key) => save_agent_credential(key).await?,
}
```

For a terminal, show the bare link and the human code separately. For a browser-owned QR,
encode `request.qr_payload().expose()` locally. Check the expected NyxID frontend origin
before presenting a link. Read `request.remaining()` before starting the wait. Hide the code
and QR when that time runs out or the wait ends. Keep codes, QR payloads, tokens and
credentials out of logs and history.
The private poll secret stays in the request. It goes only in the poll body.

The person chooses account access or a restricted Agent Key in NyxID. The exchange uses v2
only. If only restricted access is acceptable, start with `request_agent_key`. Its wait
can return only an `AgentCredential`. Waiting observes the server interval, adds five seconds
on each slowdown and continues through outages. Drop the wait to cancel it. Approval starts
a separate 60-second delivery window, so collection can outlast the code. No new poll
starts once that extra minute has passed. Pass through `Retry-After` on rate limits
when the transport can read it.

For a one-time code made in NyxID, call `redeem_login_code(&code, &requester)` once.
It returns the same two choices. After a lost answer, get a new code. Only
`DeviceError::never_sent()` guarantees the code did not go out.

Use `agent_key_self(&credential)` to read a child credential's metadata and
`end_agent_key(&credential)` to revoke just that child. It has no refresh token.

For an account, call `refresh_account(&session.refresh)` and save the replacement pair
before doing anything else. Serialize refreshes across replicas and tabs. Only
`DeviceError::Refused(_)` from refresh ends the sign-in. Keep the session on an outage.
NyxID can return the active replacement for 120 seconds after rotation, up to five
replacements ahead, while the session is live. Retry promptly. After that window an old
token can revoke the session. Sign in again instead. To sign out, end the local session
and call `logout_account(&session.access)` with its access token.

### Review a device

Preview is public. Call `preview(&access, &code)` with the person's access token and
show the requester alongside the code. Treat reported device details as untrusted.
Check `supports_grant_choice` for the choices NyxID offers. Both
eight-character and older marked codes can identify v2 requests. Scanning, opening a link
and previewing never approve a sign-in.

Only after the person compares the code and explicitly chooses full account access,
call `approve(&access, &compared_code)`. Use `deny(&access, &code)` to decline. Approval
and denial require a first-party human sign-in. On `DeviceError::OpenNyxId`, open NyxID's
approval page for the person. Use that page for restricted grants too. Never substitute
full access. See the [device login protocol](DEVICE_LOGIN_PROTOCOL.md).

## What NyxID needs

| To use | Set in NyxID |
| --- | --- |
| Sign-in | An OAuth client with your redirect address |
| `confirm`, `agent_key`, `memberships`, `can_sign_in`, `check_client` | A confidential OAuth client |
| `identity` | A catalog service with `identity_propagation_mode` set to `jwt` or `both` |
| `Identity::caller` | [Principal claims](SECURITY.md#principal-claims) on that service |
| `Identity::app` | Nothing yet. NyxID does not send the claim, so the field stays `None` |
| `agent_key` | Your client in the service's [`introspection_client_ids`](AGENT_ISOLATION.md#service-bound-agent-key-introspection) |
| `memberships`, `can_sign_in` | Approval of your client for [membership checks](API.md#post-oauthorganization-memberships) |
| `events::read` | Your receiver for [identity events](SECURITY.md#identity-events) |

`Identity::app` is for the app that a person used. NyxID does not send this information yet and no
setting turns it on, so the field is always `None`. The library already reads it: if a person's signed
identity includes a text `client_id` that is not blank, the field holds it as the ID of the app that
received the person's token. `None` means the app is unknown. The library ignores the claim for all
other callers.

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
  therefore needs an `Accepted` list. Check the [holder and scopes](#delegation-header-and-bearer-access-tokens)
  before granting access.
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
  consent. A contradictory active reply with a foreign issuer or a past expiry is unusable.
  It does not notice a sign-out. End every session of the person on `Change::TokensRevoked`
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
ends at `exp`, with no extra time. `Person::expires` is the ID token's end time, so an app can end its
own session when that token no longer counts. A callback `iss`, when present, must name this NyxID.
With more than one audience, `azp` is required and must name the client. If present with one audience,
it must also name the client.

## Delegation header and bearer access tokens

Use `access_token` for a bearer token issued to a listed client. A delegated token
for that client still returns `Holder::Delegated`. Its subject is the account it acts
for. Use `person()` to require a person. List service account IDs in
`Accepted::service_accounts` or set `Accepted::all_service_accounts` to accept
every service account of this NyxID. Enable that option only when your server
checks the subject and scopes of each request.

In one proxy request, the identity assertion and the delegation or forwarded bearer can name
the same NyxID differently. For public NyxID, [list both names](#a-nyxid-with-two-names)
in `issuers` and `audiences` (`https://auth.nyxid.ai` and `https://nyx-api.chrono-ai.fun`).

For a forwarded bearer, authenticate the proxy request with `identity` and apply your
replay policy first. Pass the resulting `Identity` and the bearer from the same request
to `forwarded_token`. Both tokens must come from this NyxID, be current and name the same subject.
First-party sessions have no client ID. Other applications and service accounts can
also call through the proxy. Use `profile` with the returned access token for a live
subject check. Never use this method for sign-in or direct bearer authentication.
It rejects delegated, relay, assistant-forwarded, bound and limited credentials.

Read `X-NyxID-Delegation-Token` with `delegation_token` and check it with
`NyxId::delegation`. It checks the signature, issuer, audience and time, and
requires a delegated access token with an actor, origin and scope. It refuses
ordinary access, service account, relay, forwarded, key-bound and proxy
identity tokens. The result includes the subject, `actor` from `act.sub`,
scopes, origin, optional receiving client and expiry. For a service invocation
require `DelegationOrigin::Service`, check the actor and scopes, and match the
subject to the verified identity. Service issuance has no receiving client.
OAuth exchange uses `DelegationOrigin::Oauth`. NyxID checks live grants when
you use the token. See [account read access](SECURITY.md#account-read-parity).

For a replay store already keyed by issuer, audience, service and JWT ID, use
`Assertion::service` and `replay_id` to preserve the existing namespace across replicas.
The latter is the signed `jti`. The signed times `issued` and `expires` let the store check
the assertion lifetime. Call `once` to claim it. The default `SeenOnce` arguments remain
a scoped digest and the expiry plus 60 seconds for clock differences.

## What it asks and what it keeps

By default a question takes at most 5 seconds. Up to 32 questions about agent keys run at once,
32 about sign-ins and 32 about everything else. Public key requests run one at a time. The library
rejects redirects and answers over 1 MiB with any transport. The built-in transport follows no
redirect and uses no proxy from the environment. Only a pending device sign-in polls again.
The library never repeats an exchange, decision or logout.

A question may wait for room for 2 of these seconds. After that it ends as `Error::Busy`. If that comes
often, your server asks more than NyxID can answer in time. Keep answers for a moment, or limit how many
questions one caller can cause.

The built-in transport closes a connection that was idle for 30 seconds. If the other side closes it
first, a question that is just on its way gets `NoAnswer::Lost`. Servers and load balancers usually wait
for 60 seconds or longer, so half of that leaves room. Behind one that waits for less, bring your own
[transport](#in-a-desktop-app).

It keeps only NyxID's public keys, for 60 seconds by default from receipt. When NyxID does not answer for longer than that, no
token can be checked, and every check returns `Error::Unavailable`. An unknown key id leads to a new
question at most every 5 seconds. `forget_keys` ends the cache lifetime early. `check_keys` asks for them
unless they came in the last 5 seconds. So it shows an outage before the kept keys run out, and its end.
Refresh runs in a shared background task. To keep the initiating request's tracing context,
return it as local HTTP extensions from `Transport::key_request_context` and read it in `send`.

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

## From 0.5 to 0.6

The sign-in memory and default deadlines stay the same. Pass the full callback
query so the library can check `iss`. `confirm` and `profile` now return
`roles`, `groups` and `permissions`. Introspection normally supplies all three.
UserInfo shares roles and permissions under the `roles` scope and groups under
`groups`. An absent list is empty. A wrong type, including null or a non-string
element, gives `Error::Unavailable`.

## From 0.4 to 0.5

No changes are required. Enable `device-sign-in` to use
[short codes and QR codes](#sign-in-with-a-short-code-or-qr-code).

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

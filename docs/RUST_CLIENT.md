# Rust client for NyxID

`crates/nyxid-client` lets a Rust server sign people in with NyxID and check who is calling. It is for
products that connect to NyxID. NyxID's own backend does not use it.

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
- `settings.url` is the only address that the library asks. The names are never opened.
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
  `Error::Busy` that it was not asked. Answer 503 and keep the session. `Error::Refused` is a definite
  no. Write its reason to your log and do not send it to the caller.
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

A question takes at most 5 seconds. At most 32 questions about agent keys run at once, 32 about sign-ins
and 32 about everything else, so that a flood of one kind does not hold up the others. The library
follows no redirect, uses no proxy from the environment and reads at most 1 MiB of an answer.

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

`refresh` returns `scopes: None` when NyxID left them as they were. `revoke` ends a refresh token. NyxID
gives the same answer when there was nothing to end.

Sessions, cookies, permissions and the storage of tokens belong to your server.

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

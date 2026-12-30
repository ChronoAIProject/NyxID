# Rust management API client

Use [nyxid-api](../crates/nyxid-api/README.md) to manage Agent Keys, service
connections, the catalog, hosted links, nodes, triggers, channel bots and
conversations. [nyxid-client](RUST_CLIENT.md) handles sign-in. Applications
that only sign people in can keep that dependency alone.

## Add it to a product

```toml
[dependencies]
nyxid-api = { git = "https://github.com/ChronoAIProject/NyxID", rev = "<full commit>" }
nyxid-client = { git = "https://github.com/ChronoAIProject/NyxID", rev = "<the same commit>" }
```

Pin a full commit of the branch
[`nyxid-api`](https://github.com/ChronoAIProject/NyxID/commits/nyxid-api). It
holds both crates and nothing else. Take both from the same commit. A product
that takes `nyxid-client` from another commit has two versions of it, and
their `Transport` types do not match. Both crates need Rust 1.93 and are not
on crates.io.

## Call NyxID

The management library uses
the sign-in library’s `Transport`, `Secret` and `NoAnswer`. It stores no
sessions. Give each caller a separate client handle. Clones share the
transport, and `with_credential` replaces the credential on that handle
after a refresh.

```rust
use nyxid_api::{Client, Credential, Error, Secret, Transport};
use std::time::Duration;

async fn key_names(root: &str, http: impl Transport + 'static, token: Secret)
    -> Result<Vec<String>, Error>
{
    let api = Client::new(root, http, Credential::Bearer(token))?
        .with_limits(Duration::from_secs(10), 2 * 1024 * 1024);
    let answer = api.list_api_keys(&Default::default()).await?;
    Ok(answer.body.keys.into_iter().map(|key| key.name).collect())
}
```

Pass the server root, such as `https://id.example.org`, including any deployment
prefix before `/api/v1`. Supply a transport that checks certificates, sends
once, refuses redirects, stops at the given byte limit and cancels on drop.
Return the status even on errors and retain the response Content-Type for
attachments. Never log the request, response body, credentials or signed
addresses. The default deadline is 30 seconds and the response limit is
20 MiB. Use `with_limits` on a clone for a different download budget.

Use the same signature feature as the sign-in crate. The default is
`aws-lc-rs`. For a web page turn off defaults on both crates, enable
`browser,rust-crypto`, and use [the Fetch transport pattern](RUST_CLIENT.md)
with `on_page`. Set Fetch to reject redirects, omit ambient cookies and abort
on cancellation. Management operations use the configured private CORS origins.
Native deadlines use Tokio time. Leave `browser` off on native targets so
Cargo can resolve the application without the browser timer dependencies.

Each method documents its allowed [credential classes and conditions](API_DISCOVERY.md).
`Credential::Bearer` sends an access token or a narrowly bound relay reply
token. `Credential::ApiKey` sends `X-API-Key`. Anonymous previews use
`Credential::Anonymous`. The server checks the actual actor, scopes and rollout
settings. An OAuth access token can receive a 403 where a first-party
session is required. Keep that distinct from a 401 and from an outage.

## Read and update resources

* `list_api_keys` reads the caller’s Agent Keys. Supply an organization ID in
  the query for an organization administrator.
* `provision_and_list_keys` can provision newly available services on an
  ordinary account read. Agent Key and federated reads skip provisioning.
  Match the returned representation to handle service-account metadata.
* `channel_list_platforms` supplies registration fields, setup instructions
  and capabilities. Read the catalog at runtime so new platforms can appear.
* `channel_managed_complete` asks for the JSON result, which returns 201.
  The server also supports an opt-in progress stream outside this method.
  `delete_channel_bot` returns a cleanup receipt on 200 and `None` on 204.
  `channel_relay_attachment` returns bytes and their media type.
* `models` calls the service proxy for an OpenAI-compatible model list.
  Its provider owns the response format. NyxID’s provider readiness operation
  is generated from the server contract.

For an optional nullable JSON field, `None` omits the field, `Some(None)`
sends null and `Some(Some(value))` supplies a value. A required nullable
field uses one `Option` and must be present. Query parameters omit `None`.
The server decides whether null clears a particular setting.
Treat serialized values as sensitive. Debug output omits the payload,
including unknown fields. Use `Secret::expose` only where the value is needed.

### Account and organization reads

Version 0.2.0 adds six GET methods under `/api/v1`.

| Method | Path | What to check |
| --- | --- | --- |
| `get_me(&Default::default())` | `/users/me` | Match `CurrentIdentityResponse::UserProfileResponse` for the account type and active state. An Agent Key requires `GetMeQuery { view: Some("identity".into()) }` and returns `AgentKeyIdentityResponse`. |
| `get_account_authorization()` | `/users/me/authorization` | Check the account ID and active state. |
| `list_orgs()` | `/orgs` | Read `orgs` and the caller’s `your_role` in each. |
| `get_org_authorization(org_id)` | `/orgs/{org_id}/authorization` | Direct owners also see `admin`. |
| `get_member_authorization(org_id, user_id)` | `/orgs/{org_id}/members/{member_id}/authorization` | Use the member’s user ID. Check `user_id`, `role` and `revoked_at`. A revoked membership can return 200. |
| `get_service_account(id)` | `/admin/service-accounts/{sa_id}` | Check the owner, purpose and active state. Requires administrative access. |

A service delegation with [account read access](SECURITY.md#account-read-parity)
can reach the account and organization reads subject to the caller’s rights.
It cannot reach the admin route. Match `Error::Http` and inspect the status.
403 means access was refused and 404 means the record was not found or visible.
Treat a 5xx response (also `Error::Http`) or `Error::Unavailable` as an outage.
A malformed 200 response also gives `Error::Unavailable`.

## A write lost its answer

For [keyed creation](API.md#creation-retries), generate a random UUID and
persist it with the intended operation before calling NyxID. Construct
`IdempotencyKey::new` from it. The Agent Key, connection, trigger and node
registration methods require this argument. Reuse the same caller, owner,
body and key for that one attempt. Enable retries only once every replica
supports the header. Stop before 24 hours from the first send.

For example, a caller that saved the key and request can issue one attempt
and pass the result to its recovery code.

```rust
use nyxid_api::{Client, CreateApiKeyRequest, CreateApiKeyResponse, Error, IdempotencyKey};

async fn create_agent_key(api: &Client, saved_key: &str, saved_body: &CreateApiKeyRequest)
    -> Result<CreateApiKeyResponse, Error>
{
    let key = IdempotencyKey::new(saved_key)?;
    let reply = api.create_api_key(saved_body, &key).await?;
    Ok(reply.body)
}
```

Store the returned `full_key` securely before doing any more work. The
server cannot reconstruct it from the retry key.

`Reply` carries the original HTTP status and typed body. `Error::Http`
preserves the status, error key and numeric code when available. Compare the
key too, since several errors can share a number. `Refusal::details` preserves
structured context, including new reasons, as redacted `SecretJson`. Treat it
as untrusted input. `Error::Unavailable`
retains transport failures and any known status. The library never retries
automatically. A timeout, failed response decode, 5xx or lost connection can
leave the result unknown. Check `outcome_unknown()` and the resource inventory.

For a 409 inspect `Refusal::creation`.

| Result | Action |
| --- | --- |
| `Completed` | Inspect the original resource ID. When `secret_unavailable` is true, explicitly rotate or replace any lost secret. A registration token ID cannot register a node. |
| `Unsettled` | The request can still be running or have an uncertain result. Check the inventory or retry the same attempt within its window. |
| `Mismatch` | Check the original inputs. Changing the key starts a new attempt. |
| `None` | Handle the route’s own conflict. No creation receipt was confirmed. |

`create_custom_link` uses the existing custom link key. `create_catalog_link`
has no replay guarantee. Bot registration uses the platform identity check
and returns 200 for reuse or 201 for a new registration. Relay send uses
`idempotency_key` in its JSON body. Keep the original value on retry.
For other writes, especially secret rotations, reconcile uncertain results
before deciding whether a new call is appropriate.

## When the server changes

Treat new string values as open and handle `Unknown` on tagged responses.
Structs with an `extra` map retain new fields. Avoid copying untrusted response fields
into an update. Inspect new capability data before using it.

Maintainers generate the Rust types, methods and access documentation from
the same OpenAPI builder as `GET /api/v1/docs/openapi.json`. To regenerate
without a running service, run from the repository root with Rust 1.100.1,
rustfmt and Python 3.

```sh
export RUSTUP_TOOLCHAIN=1.100.1
export NYXID_API_OPENAPI_OUT="$(mktemp)"
cargo test --locked -p nyxid --bin nyxid-server -- api_docs::contract_tests::document_size_and_build_time --exact
python3 crates/nyxid-api/generate.py < "$NYXID_API_OPENAPI_OUT"
python3 crates/nyxid-api/generate.py --check < "$NYXID_API_OPENAPI_OUT"
cargo test --locked --manifest-path crates/nyxid-api/Cargo.toml
```

The server publishes the `/users/me` schema without the management marker.
The other five [account and organization reads](#account-and-organization-reads)
are absent from its document. `account_reads` in the generator supplies the
metadata and missing schemas from the handlers. Remove each local definition
when the server publishes it and compare the regenerated result.

CI checks regeneration against the backend test archive. Review any generated
diff, including changes to the contract digest for constraints or errors.
Update the handler annotation and generator for new shapes, add representative
transport tests and run native and WebAssembly checks. Keep the generated file
in the same change.

## Publish a change

After a change to either crate is on `dev`, a maintainer runs
`scripts/publish-nyxid-api.sh`. It adds one commit to the branch `nyxid-api`
and never rewrites it, so commits that a product has pinned stay there.
Products that only sign people in keep using the branch
[`nyxid-client`](RUST_CLIENT.md#publish-a-change).

# Managed APEX connector prototype

This local implementation exercises NyxID's existing AI Services provider,
unified provisioning, hosted connect, OAuth callback, per-connection token and
HTTP proxy paths. The test APEX and agency are local fakes. A passing test does
not establish government application approval, subscription, network access or a
successful live sandbox call. Government endpoints, paths, audiences, scopes and
token rules remain inputs from the current Approved API contract.

## Run the executable acceptance harness

Use a dedicated disposable Mongo replica set, separate from development or
production data. The following container keeps data in temporary memory:

```sh
docker run -d --name apex3169-mongo \
  --publish 127.0.0.1:27169:27017 \
  --tmpfs /data/db:rw,size=4g --tmpfs /data/configdb:rw,size=64m \
  mongo:8.0 mongod --replSet apex3169 --bind_ip_all --wiredTigerCacheSizeGB 1
docker exec apex3169-mongo mongosh --quiet --eval \
  'rs.initiate({_id:"apex3169",members:[{_id:0,host:"127.0.0.1:27017"}]})'
export NYXID_TEST_DATABASE_URL='mongodb://127.0.0.1:27169/?directConnection=true&replicaSet=apex3169'
export CARGO_TARGET_DIR=/tmp/nyxid-apex3169-target
export CARGO_INCREMENTAL=0
export RUST_MIN_STACK=8388608
cargo test -p nyxid --bin nyxid-server \
  apex_router_connect_callback_jwks_and_credential_bound_dispatch -- --nocapture
```

The repository test utility creates and cleans its own `nyxt` databases. The
harness binds ephemeral loopback HTTP listeners, uses fake credentials generated
for the test, and routes requests through the actual NyxID router. The 8 MiB
test-thread stack matches backend CI and accommodates the full debug async router
harness. Its fake token
endpoint fetches the served APEX JWKS, verifies ES256 signature, issuer, subject,
audience, lifetime, unique assertion ID and PKCE S256. The agency checks both
connection bearer and selected application's API key. Counters prove refused
requests caused no resource traffic and no unexpected token exchanges.

Scoped compatibility and inventory checks use the same test database and build:

```sh
cargo test -p nyxid --bin nyxid-server oauth_refresh_contracts_cover_both_stores_and_legacy_encodings
cargo test -p nyxid --bin nyxid-server notion_oauth_callback_contract_and_optional_response_fields
cargo test -p nyxid --bin nyxid-server services::oauth_revocation::
cargo test -p nyxid --bin nyxid-server registered_paths_match_stored_material_and_the_documented_inventory
cargo fmt --all -- --check
```

Stop and remove only the disposable task container when finished:

```sh
docker rm -f apex3169-mongo
```

The local acceptance run on 2 December 2026 passed the router harness, then
passed an unchanged-source cached Cargo rerun at the CI stack setting. Both
focused units (`existing_secret_auth_wire_shapes_and_unknown_method` and
`managed_profile_rejects_unbounded_and_ambiguous_contracts`) and the encrypted
inventory check each passed. The checked build used
`--config 'profile.test.package.nyxid.debug=0'`, which omits backend test debug
symbols while preserving debug assertions. These results establish the local
fake contract only; live agency and independent compatibility acceptance remain
separate evidence.

## Configure an application through the existing Admin API and CLI

Use a CLI built from this prototype branch for `admin provider set-apex`.
To invoke it directly from the checkout, replace the `nyxid` executable in the
examples with `cargo run -p nyxid-cli --bin nyxid --`. The installed released CLI
does not yet include this prototype command.

Configure staging/sandbox and production as separate provider and application
records. Each environment has its own registered client, private signing key,
application API key, public JWKS URL, callback registration, subscriptions and
connection tokens. Keep each environment's configuration on its own provider
UUID. The prototype can prepare the production application's public keys;
production resource dispatch remains closed.

The following order avoids requiring a portal-issued client ID before JWKS
registration. Real values belong in a private local configuration, never this
repository. All endpoint/scope/path examples under `cli/templates/catalog/`
use `.example` hosts and fictitious identifiers; they are not deployed values.

1. Create an empty `oauth2` provider through `nyxid admin provider create --file`
   with `credential_mode=user`, confirmed authorization/token URLs, PKCE enabled,
   and no client ID or client secret. This is an incomplete configuration.
2. Publish a key with a bootstrap profile containing only the known environment
   and no resource operations. [apex-bootstrap.example.json](../cli/templates/catalog/apex-bootstrap.example.json)
   contains `environment=sandbox` and `resources=[]`; it contains no invented
   audience, agency endpoint, scope, token lifetime or validation operation.

   ```sh
   nyxid admin provider set-apex PROVIDER_UUID \
     --profile-file cli/templates/catalog/apex-bootstrap.example.json --rotate-signing-key
   ```

   The response exposes public profile/JWK metadata and presence booleans only.
   Register `/.well-known/apex/PROVIDER_UUID/jwks.json` on the actual deployed
   backend base and its public thumbprint `kid`. The hosted callback remains
   `/api/v1/providers/callback`. Creating local code does not deploy that JWKS.
   The provider UUID and JWKS URL stay stable across rotations. This bootstrap
   cannot launch OAuth or dispatch resources, even if credentials are supplied.
3. Once the current contract supplies authorization endpoints, assertion audience,
   resource origin and agency scopes, create separate CPF and IRAS catalog
   services linked to that provider UUID. Use HTTP bearer authentication,
   `Authorization`, no shared/platform key, `service_category=connection` and
   exact operation policies. No destination targets, inference metadata,
   delegated token, caller-token forwarding, token exchange or identity injection
   is permitted. Each service keeps its own connection and consent.
4. Apply the non-secret complete profile with `--profile-file`. The fuller
   [fake example](../cli/templates/catalog/apex-profile.example.json) shows the
   shape; replace every fake value with the confirmed contract/catalog UUIDs.
   Each `resources` entry owns its own paths and scopes. No real harmless CPF/IRAS
   GET endpoint is established by the public references used for this prototype.
   Set `sandbox_get_paths=[]` and a deny-all catalog operation policy to establish
   OAuth without enabling any agency resource operation. Add an exact harmless
   GET only after its current contract has been reviewed.

   `assertion_audience` is required before OAuth is ready. An optional positive
   `token_lifetime_secs` fallback is capped at 86,400 seconds; if neither the token
   response nor the approved fallback provides a usable lifetime, completion
   refuses the token. Assertion lifetime is 1–300 seconds. Refresh defaults false
   and requires a confirmed supported contract; remote revocation remains false.
5. After the portal returns the registered client ID and application API key,
   place them in secure environment variables and complete configuration:

   ```sh
   nyxid admin provider set-apex PROVIDER_UUID \
     --client-id-env APEX_REGISTERED_CLIENT_ID --api-key-env APEX_APPLICATION_API_KEY
   ```

   The CLI reads values from the named variables and sends them over its existing
   protected credential transport. It never prints or writes the private key.
   Contextual record writes must be enabled before APEX credentials are created
   or rotated; the API refuses legacy unbound secret writes for this profile.
6. Use ordinary AI Services Add/Connect or a hosted connect link. Select the
   personal/org owner under the existing org ACL, consent through the provider,
   and grant the resulting concrete connection to an agent. A connection label
   or entered UEN is not verified employer authority. No login per filing or
   permanent refresh grant is assumed.

Rotate the API key with `--api-key-env`; rotate signing material with
`--rotate-signing-key`. Same-client rotations preserve issued connection consent.
Old public keys remain published until `--retire-previous-keys`; retire them only
according to the actual provider overlap contract. Client-ID/environment changes
require reconnect. `clear_client_credentials` is refused for managed APEX;
disabling the provider closes access and its public JWKS. Disable/Delete of a
connection keeps the existing local lifecycle meaning, with zero unsupported
remote revocation calls and no effect on sibling connections.

## Execution boundary

Enable managed APEX configuration only after all API replicas and workers that
can materialize connections run this implementation. Older binaries ignore the
additive profile/provenance fields and do not enforce this dispatch boundary.
Drain those binaries before configuring either environment, and keep them out
of service while managed APEX credentials exist.

Ordinary bounded HTTP proxy and MCP HTTP operations use the same common dispatch
admission. The prototype admits only configured harmless sandbox GET requests
with no body or query, intersected with the live catalog operation policy.
Production resources and submission methods stay closed independently of catalog
names, risk labels or policy edits. Custom or duplicate catalog routes cannot
reuse managed tokens. APEX refuses BYO clients, shared platform-token binding,
node, WebSocket, streaming request bodies and native credential-extraction paths.
Normal owner/org/agent admission remains required before token materialization.

Caller `x-apex-apikey` is stripped by the existing forwarding allowlist. The
selected app binding removes every effective value and supplies exactly one
matching application key after header merges. Configured catalog or connection
defaults for that header are rejected. The guard checks final origin/path,
canonical catalog, app revision and exact bound credentials, and follows no
redirect. There is no automatic retry of protected resource requests.

Tokens without refresh expire into the ordinary reconnect experience. Network,
application-key and subscription errors are not automatically relabeled as token
expiry. No employer identity is inferred from an unverified JWT decode. Remote
APEX revocation is unsupported and `revocation_supported=true` is rejected.

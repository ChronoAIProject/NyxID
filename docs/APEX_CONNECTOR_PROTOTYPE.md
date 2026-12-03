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

The acceptance harness exercises disposable imported signing keys, public JWKS,
PKCE, token provenance, default/additive/override scope semantics, token expiry,
disabled refresh, catalog base prefixes and zero-egress pool refusals. Focused
regressions also exercise both deterministic activation-race orders, rejected
PEM formats, same-key no-op, explicit rotation and Stripe Apps revocation. Actual
commands, counts, executable hashes and independent-review status are recorded
separately by the implementer and reviewer. No live agency result is implied.

## Configure an application through the existing Admin API and CLI

Use a CLI built from this prototype branch for `admin provider set-apex`.
To invoke it from a checkout, replace `nyxid` below with
`cargo run -p nyxid-cli --bin nyxid --`. The released CLI may not include it.
The [managed application contract](SERVICE_CONFIGURATION.md#managed-apex-oauth-applications)
is authoritative for configuration, key format, fences and transport limits.

Staging/sandbox and production use distinct provider UUIDs, registered clients,
private signing keys, API keys, JWKS URLs, subscriptions and connection tokens.
Keep real values and PEM files outside the repository. Example templates use
`.example` hosts and fictitious catalog identifiers, not agency contracts.

1. Preserve an existing generic disabled OAuth2 provider's UUID. For a new row,
   use the existing provider create operation with `credential_mode=user`,
   confirmed HTTPS authorization/token URLs, PKCE, and no client credentials;
   disable it while preparing the managed configuration. HTTP endpoints are
   refused for APEX at configuration and use (test-only loopback is exempt).
2. Apply the environment's empty bootstrap profile while the provider is
   disabled, then import its prepared unencrypted PKCS#8 P-256 signing key and
   expected public kid. Applying the profile alone leaves the row keyless and
   its JWKS route returns 404:

   ```sh
   nyxid admin provider set-apex PROVIDER_UUID \
     --profile-file cli/templates/catalog/apex-bootstrap.example.json
   nyxid admin provider set-apex PROVIDER_UUID \
     --signing-key-file /private/local/prepared-key.pem --expected-kid EXPECTED_KID
   ```

   The supplied fixture has `environment=sandbox` and `resources=[]`. Use an
   equivalent production profile for that environment. The profile and import
   may also be combined in one request. Import after a keyless profile requires
   no rotation flag and publishes only the imported identity after enable. The
   CLI selects admin credentials and `private_key_jwt` while applying the profile, reads at most
   8 KiB directly into Zeroizing memory and transmits it through the existing
   protected credential transport. It never prints or writes the private key.
   `expected_signing_kid` is required and verified server-side; public metadata
   is derived, never imported from a request. Contextual record writes must be
   enabled. Importing the same current key alone is a no-op. Replacing it requires
   `--rotate-signing-key`; previous public keys remain until retirement. Without
   a PEM, `--rotate-signing-key` generates a fresh key instead. These actions
   are mutually exclusive; importing never regenerates the supplied identity.
3. Enable the provider using an ordinary Admin PUT (`{"is_active":true}`).
   Only an active provider publishes its public keys; disabled providers return
   404. Then verify externally against the **actual deployed** backend:

   ```sh
   curl --fail --silent --show-error \
     https://DEPLOYED_BACKEND/.well-known/apex/PROVIDER_UUID/jwks.json
   nyxid admin provider show PROVIDER_UUID
   ```

   Check that the returned public `kid` exactly equals the prepared expected
   kid, EC/P-256/ES256 public parameters are present, and no private parameters
   appear. Enabling incomplete bootstrap publishes JWKS without enabling OAuth
   or agency operations. The provider GET and CLI show derived `apex_setup`:
   environment, current/published kids, `jwks_published`, client/API-key presence,
   audience presence, resource count, OAuth readiness and dispatch state/count.
   No deployment or successful public reachability is implied by local setup.
4. Register the deployed public JWKS URL and kid through the authorized Admin
   process. The hosted callback is `/api/v1/providers/callback`. When the approved
   contract supplies assertion audience and scopes, configure HTTPS audience
   through reusable provider `client_assertion` (CLI `--assertion-audience`,
   optional `--assertion-lifetime-secs`, 1–300 seconds, default 120). Create
   separate CPF and IRAS catalog services linked to the provider, HTTP bearer
   auth, no platform/master key, `service_category=connection`, and exact catalog
   operation policies. Apply the complete non-secret resource profile using
   `--profile-file`; [the fake profile](../cli/templates/catalog/apex-profile.example.json)
   illustrates its shape. Provider-wide defaults do not select APEX consent
   scopes; each resource's defaults are combined with additional scopes, or
   replaced by an explicit override, then checked against its own ceiling.
5. No real harmless CPF/IRAS GET is established by this prototype. Keep
   `sandbox_get_paths=[]` and deny-all catalog policies for auth-only setup.
   Only add an exact harmless GET after its current contract is reviewed.
   Profile paths are full upstream paths: a catalog base ending `/v1`, relative
   catalog rule `/validate` and profile path `/v1/validate` describe one request.
   Live base/endpoint/profile drift refuses dispatch. Optional reviewed token
   lifetime fallback is bounded to 86,400 seconds; absent usable expiry refuses
   completion. Refresh is off by default and requires a supported contract.
6. When the portal returns the registered client ID and application API key,
   put them in secure environment variables and complete configuration:

   ```sh
   nyxid admin provider set-apex PROVIDER_UUID \
     --client-id-env APEX_REGISTERED_CLIENT_ID --api-key-env APEX_APPLICATION_API_KEY
   ```

   Use ordinary AI Services Add/Connect or hosted connect, select the permitted
   personal/org owner, consent and grant the concrete connection to an agent.
   Connection labels/UENs do not establish employer authority. No per-filing
   login or permanent refresh grant is assumed.

Rotate the API key with `--api-key-env`; import a reviewed replacement using the
PEM/expected-kid pair plus `--rotate-signing-key`, or generate a fresh identity
with the rotation flag alone. Retire previous public keys explicitly using
`--retire-previous-keys` according to the actual overlap contract. Same-client
rotations preserve consent. Client-ID/environment changes require reconnect.
`clear_client_credentials` is refused for managed APEX; disabling closes access
and public JWKS. Local connection Disable/Delete makes no remote revoke call and
does not affect sibling connections.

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
connection pools (including pools created before APEX activation), node, WebSocket,
streaming request bodies and native credential-extraction paths.
Normal owner/org/agent admission remains required before token materialization.

Caller `x-apex-apikey` is stripped by the existing forwarding allowlist. The
selected app binding removes every effective value and supplies exactly one
matching application key after header merges. Configured catalog or connection
defaults for that header are rejected. The guard checks final origin/path,
canonical catalog, app revision and exact bound credentials, and follows no
redirect. Direct protected requests use a single attempt. Pool use is refused
before credential decryption/refresh or agency calls; ordinary pools are unchanged.

A still-valid bearer without a refresh token is usable until actual expiry even
when refresh is opted in; it then enters expired/reconnect state. Disabled APEX
providers refuse refresh before credential decryption or token-request construction. Network,
application-key and subscription errors are not automatically relabeled as token
expiry. No employer identity is inferred from an unverified JWT decode. Remote
APEX revocation is unsupported and `revocation_supported=true` is rejected.

## Full application live qualification

`apex_full_app_live_http_journey` boots the existing test-only startup child,
which calls the production `server_main` and constructs the full app state,
startup services, router and middleware. An external Python HTTP driver uses
only loopback peers and a disposable Mongo replica-set database. The test runs
in normal Unix backend CI, requires Python 3 and OpenSSL, and keeps the
ordinary 8 MiB test stack; its separate debug server uses 16 MiB. It exercises
real setup/login, Admin and Catalog Manager APIs, signing-key import, public
JWKS, consent/PKCE, assertion verification, refresh and guarded proxy dispatch.
Public PKCE `none` and confidential post/basic exchanges and refreshes share
the same fake-peer journey. No government endpoints are contacted.

The driver is `scripts/test-apex-live-e2e.py`. `--layer a --server PATH --cli PATH`
qualifies the normal compiled server and CLI with HTTPS configuration, keyless
bootstrap/import/enable, setup summaries and refused incomplete launches.
`--layer b --test-server --server TEST_BINARY` qualifies the full test-build app
against local HTTP OAuth/agency fixtures. The HTTP loopback exception is compiled
only into tests; the normal executable retains HTTPS requirements. Supply
`--root /tmp/nyxid-apex3169-e2e/RUN` and `--database-url` pointing to an owned
`nyxt*`, repository-fixture `nyxid_test_*` or `nyxid_apex3169_e2e*` database.
Optional explicit API/internal/fake ports must be free. `--expected-commit`
verifies the serving build stamp.

Local backend test runs set `NYXID_APEX_E2E_CLI` to the real compiled CLI to add
CLI subprocess checks. `NYXID_APEX_E2E_REPORT` retains the non-secret report at a
chosen path. CI exercises the complete HTTP protocol journey without requiring
a separately built CLI executable. The driver generates fresh 4096-bit RSA and
P-256 keys in a mode-0700 directory, scans API/CLI/server/audit evidence for
private canaries, stops its own server and fake peers and removes private key
files. The Rust parent also checks actual raw audit rows. A standalone local
run can supply `--mongo-container apex3169-mongo` for that raw audit check.
Requests, response bodies/headers, CLI output and raw audit rows remain in memory.
Reports contain only allowlisted check, route, status, listener and teardown
metadata. Generated private-key fixtures are removed; the existing Rust parent
consumes and deletes its generated-key canary fixture after checking raw audit
rows. The driver budget is 240 seconds, below CI's 300-second termination bound.
Label normal server, full-app test listener and smaller router/unit evidence
separately.

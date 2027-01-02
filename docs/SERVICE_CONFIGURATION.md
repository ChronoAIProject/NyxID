# Service configuration and vendor retirement

Administrators configure a catalog service's shared credential, platform-key
availability, audience, inference metadata, billing lanes, and endpoint policy in
the shared form used by Add Service and Manage/Edit Service. New shared keys
default to disabled with a restricted, empty audience. Blank credential input
preserves stored material; supplying a nonblank value explicitly rotates it.
Responses expose only whether a credential is configured. This read-only status
is inspected only for authorized administrators and uses the existing encryption
API, so encrypted-empty legacy values report false. Other callers receive null
without decrypting stored material.
Unreadable stored material reports null (shown as “stored but unavailable”); the
editor remains available for explicit rotation. Status reads never rewrite keys
or change private/public legacy access.

The endpoint policy applies to **every binding of the service**, including BYOK,
platform keys, and scoped agents. Rules are exact HTTP methods plus absolute path
templates with single-segment `{parameter}` placeholders. Empty rules deny all;
omission preserves the current policy, and explicit null removes the policy.
The existing optional `PLATFORM_REQUIRE_OPERATION_POLICY` gate still applies to
master-key execution. This policy does not validate request bodies or ownership
of downstream resource IDs.

Billing continues through the existing lane and legacy price services. Omission
preserves lanes, null clears them, and Lago synchronization retains the complete
plan charge array and IDs. The last lane's removal returns the service to legacy
billing. Shared credential rotation does not alter personal credentials.

## Providers and services

Creating a provider opens its detail page with a Linked services section. A
provider may back multiple services. Select an existing eligible service to link,
or create a linked service with the same Add Service form. Configure service
opens that catalog record's existing editor; provider OAuth credentials and
channel Platform Credentials remain separate.

The admin-only `GET /api/v1/providers/{provider_id}/services` inventories canonical
links and legacy provider requirements. `PUT` on
`/api/v1/providers/{provider_id}/services/{service_id}` links an existing record;
service creation accepts `provider_config_id`. Creation and linking are atomic.
Links to another provider, incompatible requirements, SSH/OIDC services, and
enabled platform keys on gateway-URL providers are rejected.
Before linking a provider to a service whose slug starts with `llm-`, clear
both [app access](SECURITY.md#app-access-to-private-services) and the refusal
list. The link would make the service available through the LLM gateway.

Direct-auth services (including `api-telnyx`) store the canonical provider ID and
their injection method on the service. Linking does not create a
ServiceProviderRequirement: those credentials live on UserApiKey, while a
requirement would demand UserProviderToken. Existing requirement-based services
retain their provider and injection semantics. Secondary requirements remain
editable; the primary requirement cannot be removed while canonically linked.
Linking never silently changes an
unrelated requirement. Requirement mutations and linking serialize through the
service row to prevent conflicting concurrent writes.

## Managed APEX OAuth applications

APEX is an optional managed OAuth profile on the existing provider. Platform
Admins configure `apex_profile`, the write-only `apex_api_key`, and the provider's
reusable signed client authentication settings. No new credential store or
collection is used. `private_key_jwt` requires OAuth2, admin credentials, PKCE,
and a validated protocol contract; the managed APEX profile is the supported
contract. Confidential providers retain `client_secret_post` and `client_secret_basic`;
explicit public PKCE uses `none` under the
[managed OAuth contract](MANAGED_OAUTH_CONNECTORS.md#connecting).
Unknown methods fail closed. The frontend provider editor is not an APEX
management surface; incompatible edits are refused by the server.

### Reusable signed client authentication

Provider-level `client_assertion` contains optional `audience`, `lifetime_secs`
(default 120, range 1–300), and server-owned `signing_kid`, `public_jwks` (at most
eight) and `revision`. The private P-256 key is contextually encrypted in
`client_signing_key_encrypted` using the existing provider field-version map.
The common closed client-auth builder signs ES256 with `iss=sub=client_id`,
`aud`, `iat`, `exp`, a UUIDv4 `jti` and the `kid` header. Code exchange and refresh
share this builder. Inherited RFC 7009 Basic revocation uses client ID and secret;
Stripe Apps token exchange/refresh retains its developer-secret Basic username.
No-credential revocation fallback for ordinary providers remains supported.

Authorization/token URLs and a configured assertion audience must be HTTPS in
the effective stored configuration and at use. Only test builds permit HTTP on
127.0.0.1. Bootstrap publication permits an unset audience; OAuth remains closed.
Applying a managed profile without a PEM or explicit rotation/generation flag
leaves a keyless provider keyless; its JWKS route returns 404. The profile can
be applied first and the prepared identity imported later without rotation.
An Admin generates a key only with `rotate_apex_signing_key`, or imports a single
unencrypted PKCS#8 P-256 PEM through write-only `client_signing_key_pem` plus
required `expected_signing_kid`. Import derives the public JWK and RFC 7638 kid
server-side. Mismatched IDs, non-P-256/RSA/Ed25519, encrypted/public-only/multiple
PEM blocks, trailing data and input above 8 KiB are refused without a write.
Import and generation are alternative actions: with a PEM, the rotation flag
permits replacement rather than generating another key. Same-key import alone
is a storage no-op. A different existing key requires the rotation flag. Rotation
retains previous public keys until `retire_apex_previous_keys` removes them.
Private material is excluded from responses, Debug, errors, logs and audit.

The single `client_assertion.revision` fences the entire application bundle,
including imports, rotations, endpoint and contract changes. Pending states and
transactional token installation observe it, and resource dispatch rechecks it.
Every ordinary provider update observes profile absence; first activation matches
the exact raw provider snapshot validated by that operation. Catalog Manager
authorization carries its raw provider snapshot through the conditional write,
including changes between permission checking and the service read. Neither direction
can cross activation using a same-millisecond timestamp collision. Issued tokens
bind provider/client/environment/catalog separately, preserving consent for
same-client key rotations. Changing client ID or environment requires reconnect.

### Application and resource contract

`apex_profile` owns the environment, resource origin, token lifetime/refresh
rules and per-catalog resource/scope ceilings. Each resource's defaults start
scope resolution; additional scopes are added and explicit overrides replace
those defaults. Provider-wide defaults never select APEX scopes. Every result
must fit that resource's allowed list. A bootstrap profile permits `resources=[]`
without an origin or token lifetime. Complete OAuth setup can retain empty GET
allowlists for auth-only connections. No real harmless CPF/IRAS GET is established
or seeded by this prototype. An optional reviewed fallback token lifetime is
bounded to 86,400 seconds when the response omits expiry.

The APEX allowlist contains exact **full upstream paths** at the configured
origin. The live catalog policy matches **service-relative paths**, including
catalog bases with path prefixes at whole segment boundaries. Catalog base,
connection endpoint, profile and policy drift are rechecked before egress.
Only reviewed harmless sandbox GETs without query/body are admitted; production
resource dispatch stays closed independently of catalog policy. BYO, platform
master-token binding, connection pools (including pools predating activation),
node/WS/streaming transports and custom routes are refused. Pool refusal runs
before APEX credential decryption/refresh or agency calls. Ordinary pools retain
their existing behavior. Owner/org/agent admission remains required.

The selected application API key is bound to the token's issuing application
and supplies exactly one `x-apex-apikey` after header merges. Catalog/connection
defaults cannot configure this header. Protected direct HTTP requests follow no
redirect and use a single attempt. With no refresh token, the bearer is usable
until actual expiry even if refresh is opted in, then enters expired/reconnect
state. Disabled managed providers refuse refresh before credential decryption
or token request construction. Supported refresh requires explicit opt-in and
an actual refresh token. Remote APEX revocation is unavailable;
`revocation_supported=true` is refused. Local disable/delete makes no revoke call.

### Publication and setup

The public route `/.well-known/apex/{provider_id}/jwks.json` serves public keys
for an active managed provider with a signing key; client ID, application API key
and resources are not required. Disabled providers return 404. Importing on a
disabled generic OAuth2 row, converting it to managed signed auth and enabling
it preserves its UUID and prepared key identity. Its incomplete OAuth and all
agency dispatch remain closed. No generic JWKS route is provided.

Provider responses derive `apex_setup` without storage: environment, current kid,
published kids, JWKS publication, client ID/API key presence, audience presence,
resource count, OAuth readiness, resource dispatch state and sandbox GET count.
The [prototype guide](APEX_CONNECTOR_PROTOTYPE.md) gives the Admin API/CLI order.
All API replicas/workers that materialize connections must run compatible
binaries before managed credentials exist; older binaries are drained and kept
out of service. Sandbox and production use distinct managed provider/application
identities, keys, registrations, subscriptions and connection tokens.

## PostHog regional connections

The Add Service dialog presents one PostHog card when the visible catalog has
exactly one US and one EU OAuth service. It recognizes PostHog-named entries
with HTTPS base URLs on `us.posthog.com` and `eu.posthog.com`, regardless of their
slugs. Selecting the card asks where the user's existing project is hosted and
then continues with that region's original catalog entry and provider. Search
matches both regional names and slugs. A single regional entry remains directly
selectable; multiple configurations for a region remain separate.

This groups discovery only. Regional service IDs, endpoints, provider credentials,
permissions, and existing connections remain intact. No database migration runs.
PostHog's shared OAuth host (`oauth.posthog.com`) can authorize both regions, but
consolidating the admin provider records is a separate configuration change and
must preserve regional API destinations. See the
[PostHog OAuth guide](https://posthog.com/docs/api/oauth).

## Retirement

Platform Operations is removed, including its user/admin routes, named MCP
operations, feature flag, vendor templates and execution services. Its old
collections are no longer read or written. Historical audit and usage data are
retained. Error codes 11800 and 11801 remain reserved.

Before serving traffic, startup inventories downstream services with both
`service_category = internal` and a `platform-` slug, plus already retired rows.
It sets their category to the durable `retired_platform_vendor` tombstone,
disables them and their existing legacy/unified bindings, disables shared-key
access, and installs a deny-all operation policy. Running this migration again
has the same result. Credentials remain encrypted in their original records;
no key is copied or overwritten. Ordinary connection services with a
`platform-` prefix are unaffected. The historical `internal` plus `platform-`
namespace remains reserved because an old writer's vendor and a new internal
service using that identity cannot be safely distinguished.

The small retirement module remains because older replicas can write legacy
vendor rows after the startup sweep. Discovery, provisioning, catalog execution,
explicit user-service execution, anonymous endpoints, and master-key authorization reject both the
tombstone and the historical internal/prefix shape on every request. Changing a
retired row's slug or re-enabling it does not bypass the tombstone. This is an
access guard for old credential stores, not a retained operation feature. Checks
use catalog identities; a user's platform-prefixed alias for an ordinary service
does not match the historical vendor predicate.

Upgrade all execution replicas before considering retirement complete: an old
binary still has its own removed routes and cannot enforce the new tombstone
guard on newly written rows. The migration prevents existing vendors executing
on old replicas by disabling their catalog records; updated replicas reject new
old-writer records immediately. No live database mutation is required from an
operator tool. There is no credential-transfer operation. Configure a new or
unconfigured ordinary service explicitly through its write-only credential field
after reviewing its audience and policy; retirement never fills or replaces a
destination credential.

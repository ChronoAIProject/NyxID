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
Admins configure `apex_profile`, a write-only `apex_api_key`, and
`rotate_apex_signing_key` through the provider update API. The server generates
an independent EC P-256 key; its private key and application API key use the
provider record's contextual encryption and version map. `private_key_jwt`
requires OAuth2, admin credentials and PKCE. Unknown authentication methods
fail closed. Code exchange, refresh and inherited revocation share the typed
client authentication builder. Refresh and revocation require explicit profile
support. Refresh defaults to unsupported; remote APEX revocation is unavailable
in the prototype and `revocation_supported=true` is rejected. Local disable and
delete perform no APEX revocation call.

The profile pins the government environment, assertion audience, a resource
origin and per-catalog rules: canonical service ID, exact harmless sandbox GET
paths, default scopes and allowed scopes. Defaults must fit the allowed set.
Each catalog has an independent scope ceiling. A bootstrap profile permits
`resources=[]` with no audience, origin or token lifetime and publishes only
JWKS; OAuth readiness and assertion construction stay closed. Complete OAuth
configuration can use empty GET paths for auth-only connections. No real harmless
CPF/IRAS GET is established by this prototype. If a token response omits expiry,
an optional reviewed bounded fallback lifetime is required. No government endpoints or credentials are
seeded. Production resource dispatch is disabled independently of catalog policy.
Managed APEX connections refuse BYO clients, platform credential bindings,
node/WS/streaming transports and custom routes. Existing org and agent admission
checks apply before credential materialization. The selected app API key is
bound to the token's issuing client/provider/environment and replaces every
`x-apex-apikey` value after ordinary header merges. Catalog and connection
defaults cannot configure that header for APEX.

Managed APEX configuration requires a compatible API/worker fleet. All connection
readers enforce the profile before credentials are configured; older binaries
that ignore these additive fields are drained and remain out of service while
managed APEX credentials exist.

Public keys are served at `/.well-known/apex/{provider_id}/jwks.json`, separately
from login keys. `kid` is an RFC 7638 thumbprint. Rotation retains previous public
keys until `retire_apex_previous_keys` explicitly removes them. Private material
is never returned. Pending OAuth states bind the application revision; the existing token-install
transaction conditionally writes that active provider revision and the active
canonical connection alongside the token and erasure receipt. Tokens bind their
canonical catalog and issuing client identity separately so same-client signing/API-key rotation
preserves consent. A changed client or environment requires reconnect.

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

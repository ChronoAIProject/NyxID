# NyxID OIDC Integration Guide

NyxID is a full OpenID Connect (OIDC) 1.0 identity provider. This guide covers
how to configure NyxID as an OIDC provider and integrate it with relying parties.

## Table of Contents

- [Issuer URL](#issuer-url)
- [Discovery Endpoints](#discovery-endpoints)
- [Authorization Code Flow with PKCE](#authorization-code-flow-with-pkce)
- [Resource Indicators](#resource-indicators)
- [Token Types](#token-types)
- [Scopes and Claims](#scopes-and-claims)
- [Client keys](#client-keys)
- [JWKS and Signature Verification](#jwks-and-signature-verification)
- [Token Introspection](#token-introspection)
- [Token Revocation](#token-revocation)
- [Dynamic Client Registration](#dynamic-client-registration)
- [Configuration Examples](#configuration-examples)
- [MCP Client Integration](#mcp-client-integration)
- [Troubleshooting](#troubleshooting)
- [Environment Variables](#environment-variables)

## Supported Specifications

| Spec | Description |
|------|-------------|
| OpenID Connect Core 1.0 | ID tokens, UserInfo, standard claims |
| OpenID Connect Discovery 1.0 | `/.well-known/openid-configuration` |
| RFC 8414 | OAuth 2.0 Authorization Server Metadata |
| RFC 7636 | PKCE (Proof Key for Code Exchange) -- **required** |
| RFC 7662 | Token Introspection |
| RFC 7009 | Token Revocation |
| RFC 7591 | Dynamic Client Registration |
| RFC 8693 | Token Exchange (delegated access) |
| RFC 8707 | OAuth Resource Indicators |
| RFC 9728 | OAuth 2.0 Protected Resource Metadata |

---

## Issuer URL

The default OIDC issuer is the configured `JWT_ISSUER`. Example issuer URLs include

```
# Development
http://localhost:3001

# Production
https://auth.example.com
```

The issuer appears in:

- The `issuer` field of `/.well-known/openid-configuration`
- The `iss` claim of tokens issued for this issuer
- The discovery URL pattern: `{issuer}/.well-known/openid-configuration`

By default, `JWT_ISSUER` is set to `BASE_URL`. You can override it via the
`JWT_ISSUER` environment variable, but this is usually unnecessary.

Set the relying party's **issuer** to the address it uses for sign-in. Without
`ISSUER_URL`, every address announces `JWT_ISSUER`. With it, that one address
announces itself, and every other address keeps announcing `JWT_ISSUER`. Access
and ID tokens name the issuer announced at the address that received the token
request, so a relying party that reads discovery and tokens at one address
always sees matching names. NyxID accepts `JWT_ISSUER`, `BASE_URL` and all API
aliases on incoming tokens.

An access audience equal to the default issuer follows the issuer. A distinct
audience, the ID token's client ID audience and internal refresh tokens stay
unchanged. A client can fix its issuer with `token_issuer`, which then applies at
every address. New apps and dynamic registrations store no choice. See
[Domain migration](DOMAIN_MIGRATION.md#4-verify-and-release-clients-gradually)
for setup, moving an app and going back.

JWT introspection reports the signed issuer. Agent-key introspection reports the
calling client's fixed issuer, or the one of the address it called.

---

Discovery publishes the browser authorization endpoint on `FRONTEND_URL`.
Exchanges and key retrieval use the advertised
API endpoints. See [Browser SSO operations](BROWSER_SSO_OPERATIONS.md#tenant-integration)
for tenant popup and redirect integration.

## Vendor URN namespace

Register NyxID extensions here under `urn:nyxid:params:oauth:<category>:<name>`.
The `params:oauth` namespace follows the structure of `urn:ietf:params:oauth:*`
so extension parsers can recognize the structure.

- `urn:nyxid:params:oauth:token-type:binding-id` identifies an
  `OauthBrokerBinding` handle as the RFC 8693 `subject_token_type` at
  `/oauth/token` with the token-exchange `grant_type`.

## Discovery Endpoints

### OpenID Connect Discovery

```
GET /.well-known/openid-configuration
```

Returns the OIDC provider metadata. Example response:

```json
{
  "issuer": "https://auth.example.com",
  "authorization_endpoint": "https://auth.example.com/oauth/authorize",
  "token_endpoint": "https://auth.example.com/oauth/token",
  "userinfo_endpoint": "https://auth.example.com/oauth/userinfo",
  "jwks_uri": "https://auth.example.com/.well-known/jwks.json",
  "introspection_endpoint": "https://auth.example.com/oauth/introspect",
  "revocation_endpoint": "https://auth.example.com/oauth/revoke",
  "response_types_supported": ["code"],
  "grant_types_supported": ["authorization_code", "refresh_token"],
  "subject_types_supported": ["public"],
  "id_token_signing_alg_values_supported": ["RS256"],
  "scopes_supported": ["openid", "profile", "email", "roles", "groups", "offline_access", "machine", "org_memberships:read"],
  "claims_supported": [
    "sub", "iss", "aud", "exp", "iat", "email", "email_verified",
    "name", "picture", "nonce", "at_hash", "roles", "groups",
    "permissions", "acr", "amr", "auth_time", "sid"
  ],
  "code_challenge_methods_supported": ["S256"],
  "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post", "none"]
}
```

### OAuth Authorization Server Metadata (RFC 8414)

```
GET /.well-known/oauth-authorization-server
```

Returns the same metadata plus a `registration_endpoint` for dynamic client
registration. MCP clients check this endpoint first before falling back to
the OIDC discovery endpoint.

### Protected Resource Metadata (RFC 9728)

```
GET /.well-known/oauth-protected-resource
```

Used by MCP clients to discover where to authenticate before connecting to
the NyxID MCP proxy.

### JWKS

```
GET /.well-known/jwks.json
```

Returns the public key(s) used to sign JWTs. See
[JWKS and Signature Verification](#jwks-and-signature-verification).

---

## Authorization Code Flow with PKCE

NyxID supports the Authorization Code flow with PKCE (S256). PKCE is
**required** for all flows -- there is no implicit or password grant.

### Step 1: Register a Client

Register an OAuth client through the admin API or via
[Dynamic Client Registration](#dynamic-client-registration).

You'll need:
- `client_id` -- assigned during registration
- `client_secret` -- for confidential clients (optional for public clients)
- `redirect_uris` -- one or more callback URLs

### Step 2: Generate PKCE Parameters

```bash
# Generate code_verifier (43-128 chars, unreserved URI chars)
CODE_VERIFIER=$(openssl rand -base64 32 | tr -d '=' | tr '+/' '-_')

# Generate code_challenge (S256)
CODE_CHALLENGE=$(echo -n "$CODE_VERIFIER" | openssl dgst -sha256 -binary | openssl base64 | tr -d '=' | tr '+/' '-_')
```

### Step 3: Authorization Request

Redirect the user to:

```
GET /oauth/authorize
  ?response_type=code
  &client_id=YOUR_CLIENT_ID
  &redirect_uri=https://app.example.com/callback
  &scope=openid profile email
  &code_challenge=CODE_CHALLENGE
  &code_challenge_method=S256
  &state=RANDOM_STATE
  &nonce=RANDOM_NONCE
```

| Parameter | Required | Description |
|-----------|----------|-------------|
| `response_type` | Yes | Must be `code` |
| `client_id` | Yes | Your OAuth client ID |
| `redirect_uri` | Yes | Must match a registered redirect URI |
| `code_challenge` | Yes | PKCE S256 challenge |
| `code_challenge_method` | Yes | Must be `S256` |
| `scope` | No | Space-separated scopes. Ordinary requests default to the registered scopes except [organization memberships](#organization-memberships). |
| `resource` | No | Repeatable RFC 8707 resource URI; see [Resource Indicators](#resource-indicators) |
| `state` | Recommended | CSRF protection token |
| `nonce` | Recommended | Replay protection (included in ID token) |

The user authenticates on the NyxID login page. After authentication, NyxID
redirects back to `redirect_uri` with an authorization code:

```
https://app.example.com/callback?code=AUTH_CODE&state=RANDOM_STATE
```

**Supported redirect URI types:**
- Standard HTTPS URLs
- With `auth:oauth-exact-redirects-v1` enabled for public clients, register the complete HTTP loopback callback. Only its port may vary. Register each loopback host separately.
- Register each complete native callback URI, including its scheme, authority and path. With exact redirects enabled, silent repeat consent requires the exact callback the person reviewed, including its port.

### Step 4: Exchange Code for Tokens

```bash
curl -X POST https://auth.example.com/oauth/token \
  -H "Content-Type: application/x-www-form-urlencoded" \
  -d "grant_type=authorization_code" \
  -d "code=AUTH_CODE" \
  -d "redirect_uri=https://app.example.com/callback" \
  -d "client_id=YOUR_CLIENT_ID" \
  -d "client_secret=YOUR_CLIENT_SECRET" \
  -d "code_verifier=CODE_VERIFIER"
```

Response:

```json
{
  "access_token": "eyJhbGciOiJSUzI1NiIs...",
  "refresh_token": "eyJhbGciOiJSUzI1NiIs...",
  "id_token": "eyJhbGciOiJSUzI1NiIs...",
  "token_type": "Bearer",
  "expires_in": 900,
  "scope": "openid profile email"
}
```

The `id_token` is only returned when the `openid` scope is requested.

Hosted NyxID requires clients to send [their own `User-Agent`](site/web/guides/developer-apps.md#3-exchange-code-for-tokens).

### Step 5: Refresh Tokens

```bash
curl -X POST https://auth.example.com/oauth/token \
  -H "Content-Type: application/x-www-form-urlencoded" \
  -d "grant_type=refresh_token" \
  -d "refresh_token=REFRESH_TOKEN" \
  -d "client_id=YOUR_CLIENT_ID"
```

Public OAuth clients send their registered client ID with the refresh token.
Confidential clients also authenticate with their registered secret using
HTTP Basic or a form secret. The global `auth:oauth-refresh-client-auth-v1` flag enables enforcement after clients have been updated.

NyxID uses **refresh token rotation**: each refresh returns a new refresh
token and invalidates the old one. A 120-second grace period handles network
retries. Reuse of a revoked refresh token outside the grace period triggers
revocation of the entire token family.

### OAuth consent disclosure

When an app declares `default_service_catalog_slugs`, interactive consent review
for a signed-in browser session runs [personal provisioning](PLATFORM_KEYS_AND_INFERENCE.md#personal-and-org-provisioning)
before matching active catalog entries. This applies to both the redirect and
the JSON consent URL. It never provisions or reconciles organization rows.
Silent probes (`prompt=none`), requests that skip review and token or API-key
callers do not trigger provisioning. If provisioning fails, review uses the
connections already available.

The page preselects matching personal and permitted shared connections by
`preselect_service_ids`. Both service pickers list `unmatched_defaults` by
name, explain that a connection is missing or unavailable, and direct the
person to connect available services in AI Services and sign in again.
These names are informational and grant no access.

The consent screen presents identity and OAuth permissions, access duration
and revocation, and service access separately. The final service summary uses
the same service selection as the submitted decision. A live announcement
reports the selection mode. It includes the count for a restricted selection.
Service names and permission details appear in the summary before approval.
All services lists the
currently included connections and includes future connections. The summary
shows retained access when existing authorization data is available.
Ordinary approval preserves the stored grant and issues authority
for the approved request. Incremental review lists newly requested permissions,
including long-lived and durable broker access. Incremental approval carries
forward the existing grant and adds the approved services.

Service disclosures describe the connected credential and known catalog
operations. They do not narrow full service access or replace credential,
resource, or approval checks. Unavailable details fall back to full-access
copy without blocking approval. Revoking app access in Authorized Applications
requires the app to obtain consent again. The screen lists the configured
standard and broker token lifetimes. The app's token flow determines which
applies. Refresh rotation can keep the app connected.

Authorized Apps identifies the saved base consent dates and shows Machine
permission separately. When reconnecting for Machine access, the application
starts a new authorization request with `machine` and a REST-proxy-compatible
scope. It can use `prompt=consent` to request review. NyxID settings displays
reconnect instructions because registrations contain callbacks and the app
owns the state and PKCE verifier.

See [the disclosure API](API.md#post-apiv1user-servicesconsent-disclosure)
for field and availability details.

---

## Resource Indicators

OAuth requests can carry repeated `resource` parameters. A connected user service
uses `{BASE_URL}/api/v1/proxy/s/{slug}`. The MCP transport uses `{BASE_URL}/mcp`
(a trailing slash is accepted). Access JWTs use the applicable NyxID audience and
carry the effective URIs in `resources`, with `allowed_service_ids` and
`allow_all_services` enforcing the service grant.

An MCP resource alone preserves the user's consented service selection on both
code exchange and refresh, whether `/oauth/token` repeats `resource` or omits it.
An explicit empty selection stays restricted to zero services. A mixed grant such
as `[service-A, mcp]` retains its original service-A boundary when a token request
selects only `mcp`.

For restricted grants with stored resource URIs, a token request must select a
subset of those URIs. Even a consented service URI cannot be added to a grant
that originally listed only `mcp`. Service URIs are resolved against live access
and intersected with the originally consented service IDs: deleting a service
and creating another under its slug never transfers the old grant. If the live
service URIs resolve but no original service ID survives that intersection, the
access token stays restricted to zero services. If a service resource no longer
resolves because the service is missing or inactive, the token request fails;
a refresh rejected for this reason neither rotates nor changes the stored grant.
Restoring the original service can make the refresh grant usable again.
MCP-only grants retain the original IDs; the proxy checks live service access.

Resource narrowing applies to the access token for that request. Code exchange
and refresh rotation persist the original consented grant, so a subsequent
refresh without `resource` can use that original boundary again. Grants created
without resource URIs can select resources within their consented service IDs.

---

## Token Types

All tokens are RS256-signed JWTs.

| Token | Default TTL | Audience (`aud`) | Key Claims |
|-------|-------------|-------------------|------------|
| Access Token | 15 min | Selected access audience | `scope`, `token_type: "access"`, optional RBAC |
| Refresh Token | 7 days | Default audience | `token_type: "refresh"` |
| ID Token | 1 hour | `client_id` | `email`, `name`, `picture`, `nonce`, `at_hash` |
| Service Account Token | 1 hour | Default audience | `sa: true` |
| Delegated Token | 5 min | Selected access audience | `act.sub`, `delegated: true` |

### Access Token Claims

```json
{
  "sub": "user-uuid",
  "iss": "https://auth.example.com",
  "aud": "https://auth.example.com",
  "exp": 1700000000,
  "iat": 1699999100,
  "jti": "unique-token-id",
  "scope": "openid profile email roles",
  "token_type": "access",
  "sid": "session-uuid",
  "roles": ["admin", "user"],
  "groups": ["engineering"],
  "permissions": ["users:read", "users:write"]
}
```

RBAC claims (`roles`, `groups`, `permissions`) are only included when the
corresponding scopes are requested.

### ID Token Claims

```json
{
  "sub": "user-uuid",
  "iss": "https://auth.example.com",
  "aud": "your-client-id",
  "exp": 1700003600,
  "iat": 1700000000,
  "email": "user@example.com",
  "email_verified": true,
  "name": "Jane Doe",
  "picture": "https://...",
  "nonce": "your-nonce-value",
  "at_hash": "base64url-hash",
  "acr": "urn:mace:incommon:iap:silver",
  "amr": ["pwd", "mfa"],
  "auth_time": 1700000000,
  "sid": "session-uuid"
}
```

---

## Scopes and Claims

| Scope | Description | Claims Added |
|-------|-------------|--------------|
| `openid` | Required for OIDC. Triggers ID token issuance. | `sub`, `iss`, `aud` |
| `profile` | User profile information | `name`, `picture` |
| `email` | User email address | `email`, `email_verified` |
| `roles` | RBAC roles and permissions | `roles`, `permissions` |
| `groups` | RBAC group membership | `groups` |
| `org_memberships:read` | Read your membership roles in organizations authorized for this application | `org_memberships` in UserInfo only |

### Organization memberships

A platform admin enables `org_memberships:read` in the client's `allowed_scopes`.
Developer self-service and dynamic registration cannot grant it. Request it
explicitly alongside `openid`. Consent lists `org_memberships:read` and follows
the [ordinary and incremental consent rules](#oauth-consent-disclosure).
Incremental requests retain previously granted scopes. Adding the scope to a
grant does not expand existing tokens.

By default, the client may see its owning organization (`created_by` when it identifies an
organization) and the organizations in its platform-admin-managed `org_ids`.
Use [PATCH on the client](API.md#patch-apiv1adminoauth-clientsclient_id) to set
both fields, including all other scopes the app needs.

```json
{
  "allowed_scopes": ["openid", "profile", "email", "org_memberships:read"],
  "org_ids": ["11111111-1111-4111-8111-111111111111"]
}
```

Consent covers this live set, including subsequent additions. A personal or
ownerless client with no list sees no organizations. For an ordinary human
OAuth access token with the scope, `GET /oauth/userinfo` returns the person's
unrevoked memberships in active, authorized organizations, sorted by `org_id`.
Pending invitations do not count. The only fields are the organization UUID
and the membership role (`admin`, `member`, or `viewer`).

```json
{
  "org_memberships": [
    {"org_id": "11111111-1111-4111-8111-111111111111", "role": "admin"}
  ]
}
```

With `organization_directory_enabled` set by a platform admin, the same
consent and scope cover all active organizations the person belongs to.
Each entry adds `name`, the organization display name (an empty string
when unset). Disabling approval restores the ordinary list and omits
`name` on the next call. See also [server-to-server checks](API.md#post-oauthorganization-memberships).

An empty match returns `[]`. UserInfo omits the field without the scope or
when the registration no longer allows it. Only direct human OAuth tokens
qualify. Memberships never appear in access or ID tokens. The principal's
`roles` and `groups` remain independent. Membership gives no service access
and service selections do not authorize additional organizations.

Each call checks live authority, client policy, memberships and organization
status. The next call reflects downgrades, removals, deactivations and list
edits. Revoking consent invalidates the token under the [online authority
rules](security/OAUTH_AUTHORITY_ROLLOUT.md). NyxID cannot end an application's
local session. For immediate enforcement, recheck UserInfo before each
protected action and deny access on failure or a missing match. Otherwise
bound the session or revalidation interval to the acceptable delay.

---

### Caller binding settings

Only a platform admin in a first-party session can [configure caller bindings](API.md#patch-apiv1adminoauth-clientsclient_id)
for an active confidential app with a secret. For a disabled app the admin
can only clear its service. Select one active catalog service
by ID in `caller_service_id`. It identifies the service whose callers the app
acts for. Only one active app can name a given service. Saving the setting
or reactivating the app checks this in the same transaction. An absent or
empty selection disables new exchanges. The idle
limit `binding_idle_days` counts from the last exchange and defaults to 7
days. Choose a whole number from 1 through 90. A shorter limit applies
immediately, measured from the last exchange. A longer limit can extend the
next window only after a successful exchange within the stored deadline.
If the limit is lowered and later raised again, an access can become usable
again as long as its own stored deadline has not passed.
The initial one-hour deadline never changes. Introspection, open binding
lists, key issuance and exchange use the same deadlines.

[Serving readiness](SECURITY_ROLLOUT_READINESS.md#caller-binding-settings)
is required for activation. Enable client key renewal as well. Both
capabilities must be available across the serving fleet. Clearing or
changing the service ends outstanding caller bindings permanently, even
if the original setting is later restored. The change revokes each binding
and its backing record and queues its receiver notification in the same
transaction. Existing consents remain
visible and revocable under Authorized Applications.

### Acting for a caller

Use [POST /oauth/bindings](API.md#post-oauthbindings) with HTTP Basic and
a fresh DPoP proof. Present the signed identity issued for a call to this
service, the person's own sign-in access token, or a personal access token
issued to this same app. The service must receive a signed principal for
the identity option. Its signed `owner_session` must refer to the same person's
live sign-in satisfying MFA policy, or `owner_turn` must identify their
running private turn. Calls made through connected apps and unattended
jobs do not carry sign-in evidence. Each signed identity can create one binding. NyxID
records its use atomically with the binding. Creation also records
`oauth_broker_binding_issued` in the person's activity with the client ID,
binding hash prefix, scope, sender constraint and source (`signed_identity`,
`sign_in` or `app_token`). Refusals and later exchanges add no issuance
event. A private NyxBot conversation
qualifies only during the exact running turn started by its owner. Guest,
shared, scheduled and webhook turns cannot create access. Neither can an
Agent Key or a service account.

NyxID checks the client, its rate limit, its settings and serving support
before it reports errors in the request body. An app can therefore send an
empty JSON object without a proof to learn whether the exchange is offered to it.
`400 invalid_request` means it is offered, and `403 exchange_not_allowed`
means it is not offered at this moment. The request writes no binding. Keep
the second answer for a few minutes at most, because it also applies while
serving support is still incomplete during an update.

The client and the person's existing consent must cover
`openid profile email roles proxy`. Each issuance uses those five scopes
and only the active connections on the explicit list that the person can
still use. A connection with an unresolved node route is omitted along
with its node grants. Each exchange rechecks this list, so restored connections return
automatically. An empty list grants no connection. A missing list
requires consent. The token's `resources` always name the app's own
service as well. The app needs this to accept the restricted token as one
made for it. It opens no connection, because `allowed_service_ids` alone
decides which connections can be used. The app
cannot select additional resources or request offline access. The exchange
itself never grants consent.

Keep the returned handle private. Use HTTP Basic and a fresh proof signed
by the original key for every exchange and for DELETE, even when other
proofs are optional. The proof binds this handle. The first and subsequent
access tokens are five-minute Bearer tokens. Existing proof-bound broker
tokens keep their DPoP requirement. A caller token cannot create another
binding, register a client, obtain a delegated token or act as a refresh
token.

Exchange the handle within one hour of creation. Receiving or using the
first token does not start the idle window. Subsequent exchanges reset
the idle window. Return the handle with DELETE when finished.
`POST /oauth/revoke` rejects caller handles with `400 unsupported_token_type`.
Withdrawing
consent ends the person's bindings and all their keys for this app.
Disabling the account ends its caller bindings. See the
[rollback checks](SECURITY_ROLLOUT_READINESS.md#caller-binding-settings)
before reverting an app or server.

### App consent inside NyxID

Enable [caller bindings](#caller-binding-settings) on the app first.
Direct the person to `/oauth-consent?app={client_id}` on the NyxID frontend.
Append `&service={connection_id_or_slug}` for each proposed connection.
Only `app` and `service` are accepted. A link may mix IDs and slugs.
The limit is 40 entries, counting duplicates. The page refuses a longer
link in full. It [prepares a review](API.md#post-apiv1usersmeapp-consentprepare)
for the signed-in person. NyxID checks an exact connection ID first,
then a personal slug, a shared organization slug and finally a catalog
slug with one matching connection. A disabled connection stays disabled.
If a name is missing during review, NyxID connects eligible personal platform
services for the signed-in person and checks the list once more.
If a disabled custom connection has the platform service's slug and the
person has no connection to that catalog entry yet, NyxID can create a
separate platform connection with the same slug, as on the Services page.
The review shows the new connection before approval. A link naming the
disabled connection by ID still fails.
For an unknown or inaccessible service, the page links to Services and says
“This link names a service that is not available to you.”

NyxID supplies the service names and owners. It preselects only proposed
connections whose catalog entry appears in the app's
`default_service_catalog_slugs`. Other connections appear under
**This link also asks for:** with empty boxes on every opening. The person
can uncheck any connection, including a preselected one. The app explains
which services it needs if the person leaves one out.
The registration must cover all five caller scopes. The page requests only
`openid profile email roles proxy`. Machine access requires its own
selection in the ordinary OAuth flow.

The page explains that the person's own agents can use this access.
After approval, NyxID asks the app to pick up access for the person.
Approval alone never issues credentials to an agent.

The review lasts 15 minutes and belongs to the same personal browser session.
Allow rechecks the app, its defaults, all proposed connections including
unchecked ones, the session and the withdrawal version. A failed approval
opens a fresh review with the registered defaults. An existing explicit grant keeps
its earlier permissions and expiry and adds the approved selection.

For a live grant covering all services, a link without services leaves
access unchanged and offers no approval. **Allow only these** requires
a nonempty selection. The signed `replaces_all` decision replaces the
service list with exactly the checked connections. The grant must still
match its reviewed fingerprint. It retains its expiry and earlier scopes
and adds any missing scopes from the five shown. If the app has active
Machine access, the review also warns that replacement ends that access.
NyxID shows this notice before approval.

> You allowed {{app}} to use all your services before. If you continue, it can use only the services listed here.
>
> Your earlier sign-in to {{app}} ends with this, so you may have to sign in there again.
>
> Keys that {{app}} already made for you, for example for a running Sandbox, keep their services until they end or you end them.

Under **Services & Credentials → Agent Keys**, choose **Revoke** on a key
to end it. Replacement changes the consent revision and grant time.
Earlier access tokens, bound and legacy refresh tokens, and broker and
caller handles for this person and app can no longer be used. A new
caller exchange receives the new list. Replacement preserves existing
keys. Withdrawing the grant ends app-issued keys.

The `oauth_consent_granted` activity records whether this was a replacement.

Approval returns to the originating NyxID screen when the browser supplies a known
local referrer. After the approval response, return as soon as the app
confirms delivery or ten seconds have elapsed since the press, whichever
comes first. If delivery is still unconfirmed at return, show the explanation
once on the destination screen. The app can pick up access on the person's
next call with their own NyxID sign-in. Without a known referrer the consent
page shows completion and any pickup explanation in place. It never
redirects to the app or issues an authorization code or token.

[Workspace creation](chat/14-guild.md#personal-cma-agents) and the
[NyxBot creation card](API.md#cma-creation-consent) use this same explicit
consent. Review and withdrawal are available under **Access & Authorizations**
at `/settings/consents`. The app keeps this permission after creation,
including a failed creation, until withdrawal or expiry.

Whenever a [CMA creation](chat/12-cma-sessions.md#owner-approval-for-cma-creation)
waits for the person's access, even if only the CMA sign-in expired, the
owner can approve the displayed connections in NyxID or sign in to CMA
again. The form, card and Sandboxes page show both choices together
until the workspace job records approval. The sign-in link then stays hidden.
Signing in preserves the existing grant. Until CMA accepts a creation
request approved for named services, the owner must review the list again
if the required services change or permission is withdrawn.

### Receiving access after approval

Every app using in-page approval implements **`POST /api/v1/nyxid-access`**
under its registered caller service base URL. The request has no body.
Verify the short-lived `X-NyxID-Identity-Token` for this service, audience
and issuer and require a person as the principal. Use the same procedure
as on that person's next signed request to renew access or
[create a caller binding](#caller-binding-settings) and resume waiting work.
The endpoint must be safe to repeat. **Only `204` is success.** Return it
when access is ready. NyxID ignores response bodies and follows no redirects.
Never log the signed identity, binding handle, token or proof, including
in error messages, traces and metrics.

NyxID calls once in the approval request after the transaction commits,
including when the approval widens an explicit grant or leaves it unchanged.
The call uses the live personal browser session, the normal catalog
destination checks and per-person limits, and a five-second timeout.

Each `oauth_app_access_requested` activity names the app and caller service
and indicates whether the request is a retry. After all checks, NyxID records
`sent` immediately before starting the request. If this write fails, NyxID
sends nothing, tries to record `skipped` and lets the page retry within
the usual limits. The `sent` record alone does not
confirm receipt. It remains if the browser disconnects before the outcome
can be recorded.

When the request finishes, NyxID records a second activity with `ready`
for HTTP 204 or `pending` for any other response, timeout or connection
failure. If a host name resolves to a forbidden address, the connection
fails and NyxID records `pending`.

If a check prevents the request, NyxID records just one activity. It uses
`not_configured` for an unsuitable base URL, service type, authentication
method or identity setting, and `skipped` for other checks such as the
per-person limit.

Failure leaves the approval intact. The open page can
[retry](API.md#post-apiv1usersmeapp-consentretry) up to five times
within two minutes, with a fresh signed identity each time. A 204 ends
the attempts. Leaving the page ends retries, even if the approval response
is still on its way. Switching accounts, including in another tab, stops
retries and clears the approving person's pickup notice. No background job signs this
request. If the app hasn't confirmed access, the page explains that the
app can pick it up on the person's next call.

## Client keys

A confidential app can create an Agent Key for a person and renew keys it
created. A platform admin must [enable client key renewal](API.md#patch-apiv1adminoauth-clientsclient_id)
first. The setting starts off. Enabling it requires support on every
serving replica. Switching it off stops creation, renewal and explicit
confirmation. Existing keys still work until they expire or end, and the
app can still end them.

Before rolling back to older servers, disable renewal for every app, end
all app keys and let cleanup finish, then verify that no app key or child
credential remains active.

Use HTTP Basic with the app's client ID and secret on all four calls. Send
JSON for creation and renewal. Include one nonempty `Idempotency-Key` header
and a positive integer `attempt` on both. Start at 1. Use a fresh header for
each new key and each new renewal. Keep that header for retries.

### Create a key

`POST /oauth/client-keys` takes these fields.

| Field | Meaning |
|---|---|
| `token` | The person's ordinary access token. It can come from another app. |
| `attempt` | The attempt number for this creation. |
| `name` | The name to show in the key list. |
| `scopes` | A space-separated list of the requested key scopes. Use `proxy`, `read` or both, for example `proxy read`. |
| `allowed_service_ids` | An array of exact UserService IDs. |
| `allowed_node_ids` | An optional array of exact node IDs. It defaults to an empty list. |

Optional fields are `description`, `platform`, `rate_limit_per_second` and
`rate_limit_burst`. An empty list grants nothing. There is no option to add
all services, all nodes or automatically connected services.

The token must allow the person to create an ordinary key. Agent Keys,
delegated tokens, service account tokens and channel relay or callback
tokens do not qualify. Each service must be available to the person and
covered by both the token and the person's consent to the calling app.
The node list must also fit the token and the person's access. NyxID
refuses the entire request if any selection fails.

NyxID records the calling app as the creator. The activity entry also
names the app that issued the person's token when it has a client ID.
Requests cannot set or change the creator.

### Renew a key

Send `POST /oauth/client-keys/{key_id}/renew` with `{"attempt": 1}`. A key
can be renewed for 90 days after expiry. An ended key cannot be renewed.

The new key belongs to the same person. It keeps the services, nodes,
scopes, operation permissions, bindings, name, description, platform and
rate limits. Both keys follow the same personal approval rules during
the overlap. A key and its successor together count as one of the 20
keys allowed in a personal approval rule, even before first use. Each key
lasts 30 days at most and never longer than the original lifetime.

Renewal and confirmation keep both lists intact. Removed or inactive
entries grant no access. NyxID checks access to active services and nodes.
A lost required membership returns `key_ended` before the account check.
An inactive account returns `account_inactive` before the consent check.
Consent must still cover switched-off services because they can return.
Only deleted services can be omitted.

### Save the answer and retry

Creation and renewal return `201` with `key_id`, `key`, `expires_at` and
`attempt`. Save the full `key` securely. It appears only once. Times are
in UTC. If the answer is lost, use the same header and increase `attempt`.
A higher number replaces an unconfirmed key. The latest attempt wins.
Creation groups attempts by app, person and header. Renewal groups them
by the old key's ID.

Errors have an `error` field. The following answers apply to renewal.
Creation uses the same attempt and consent rules.

| HTTP | Error | Meaning |
|---|---|---|
| 409 | `attempt_used` | The latest attempt was answered and remains unconfirmed. Try a higher number. |
| 409 | `attempt_superseded` | The number is below `last_attempt`. This is the only additional field, even after confirmation or End. |
| 409 | `renewal_confirmed` | For the latest or a higher number, the confirmed key still counts. The reply includes its `key_id`, `expires_at` and `attempt`. |
| 409 | `idempotency_key_mismatch` | A renewal is still open. Use its original header. |
| 409 | `consent_required` | Consent is missing or access is incomplete. See the IDs in `services`. |
| 409 | `key_ended` | The key ended, the confirmed replacement has since ended, or a required membership was lost. Stop using the key. |
| 409 | `account_inactive` | The person is inactive. |
| 410 | `renewal_window_over` | The 90 days have passed. |
| 403 | `renewal_not_allowed` | The setting is off. |
| 404 | `key_not_found` | The key is missing or belongs to someone else. |

A malformed request, including a missing or repeated `Idempotency-Key`
on creation or renewal, returns `400 invalid_request`. A refused personal
token returns `401 invalid_token`. All four calls can return
`401 invalid_client`, `429 rate_limited` with `Retry-After`, or
`503 temporarily_unavailable`. A 503 leaves the outcome unknown.
Retry later.

### Confirm or end a key

After saving the new key, send `POST /oauth/client-keys/{new_key_id}/confirm`.
It returns `200` with `{}` and ends the old key immediately, including
its child credentials and bindings. Repeating the call returns the same
answer. A replaced key returns `409 attempt_superseded`.

First use also confirms the new key. Renewing an unused key counts as
its first use. Its predecessor then works for up to ten minutes or until
its original expiry, whichever comes first. First use can move the old
key's `expires_at` earlier, never later. Explicit confirmation ends the
overlap immediately. Reading key details does not count as use.

`DELETE /oauth/client-keys/{key_id}` returns `200` with `ended_at`. It also
ends any unconfirmed successor. This works after expiry and needs no
consent. Repeating the call returns the same time.

Ending a confirmed key also ends its predecessor during the overlap.
This applies when the person deletes or rotates the key and when the app
ends it. Ending an unconfirmed key leaves its predecessor alone.

**Withdrawing consent ends every key the app created for that person
and all their child credentials immediately.** Deactivating the app
does the same for every person. Granting consent again or reactivating
the app never restores these keys. Create a fresh key with a new header.
A request already in progress may finish. An app that needs to stop a
running response should do so when it sees `key_ended`.

NyxID records a cutoff for the app or for the person and app together.
It refuses keys created at or before that time, including while cleanup
is paused. The cleanup worker checks up to 64 active app keys per pass
and retires withdrawn keys in separate transactions. A separate pass
retires up to 64 predecessors whose overlap has ended.

---

## JWKS and Signature Verification

All tokens are signed with RS256. To verify tokens:

1. Fetch the JWKS from `/.well-known/jwks.json`
2. Match the `kid` (key ID) from the token's JWT header to a key in the JWKS
3. Use the matching RSA public key to verify the RS256 signature

```
GET /.well-known/jwks.json
```

```json
{
  "keys": [
    {
      "kty": "RSA",
      "kid": "abc123def456",
      "use": "sig",
      "alg": "RS256",
      "n": "...",
      "e": "AQAB"
    }
  ]
}
```

The JWKS should be cached by relying parties and refreshed periodically
(e.g., every 24 hours or when a `kid` mismatch is encountered).

---

## Token Introspection

Rust servers can use the [Rust client](RUST_CLIENT.md) for sign-in, signatures, introspection and
membership checks.

RFC 7662 token introspection allows resource servers to validate tokens
server-side.

```bash
curl -X POST https://auth.example.com/oauth/introspect \
  -H "Content-Type: application/x-www-form-urlencoded" \
  -d "token=ACCESS_TOKEN" \
  -d "client_id=YOUR_CLIENT_ID" \
  -d "client_secret=YOUR_CLIENT_SECRET"
```

Response (active token):

```json
{
  "active": true,
  "sub": "user-uuid",
  "iss": "https://auth.example.com",
  "scope": "openid profile email",
  "token_type": "access",
  "exp": 1700000000,
  "iat": 1699999100
}
```

Response (inactive/invalid token):

```json
{
  "active": false
}
```

The client can send its ID and secret with HTTP Basic instead of the two form fields. A wrong client ID
or secret gets 401 `invalid_client`, which says nothing about the token.

---

### First-party Workspaces token

For the [assistant page](chat/14-guild.md#assistant-workspaces), the server signs
a separate RS256 profile with the active `kid` and `typ=nyxid-workspaces+jwt`.
Its only claims are `iss`, `aud` (the receiver's configured NyxID access
audience), `sub` (person UUID), `name` (display name when set), `sid`, `client_id`, `iat`, `exp` (at most
300 seconds later), a fresh `jti`, `token_type=access` and
`purpose=assistant_workspaces`. Ordinary access decoders require `scope`,
which is absent by design even on mixed-version fleets. Ordinary OAuth
registration and grants cannot use the reserved client identifier. This
internal profile has no consent record, refresh token or browser exchange.

Only the configured active confidential client can introspect it. Each mint
and introspection checks an active person, the exact authenticated, unexpired
and unrevoked session for that person, configuration and the personal flag.
The active response contains only `active`, `sub`, `client_id`, `token_type`,
`iat`, `exp` and the optional display `name`. Neither the token nor the response carries roles, permissions
or groups, including for platform administrators. A refusal returns only
`{"active":false}`. A valid profile presented to a draining replica returns
503, as does an unavailable authority. Neither response grants access.

With [workspace erasure enabled](ENV.md#workspaces), only the server
calls `findPersonRecords`, `createErasure` and
`getErasure` with a separate `purpose=workspace_erasure` profile.
It uses the same signature, client, audience, session and introspector,
a fresh ID and a lifetime of at most 20 seconds. It omits the name,
delegation and authorization details. Only this profile and its active
response carry `roles`, a single configured operator role. Mint and
introspection both require an active personal session satisfying MFA,
live platform administrator authority, and membership in the configured
role. Administrator cleanup is independent of personal Workspaces
enrollment. Older replicas reject the unknown profile. No bearer is
returned to a browser, recorded on a receipt or available to a worker.

Private owner turns use a delegated profile for [recurring work](chat/14-guild.md#recurring-work)
(`purpose=workspace_recurring`) and [workspace reports](chat/14-guild.md#work-and-return-routing)
(`purpose=workspace_facts`). Both require `delegated=true`, no session or
display name, and a lifetime of at most 20 seconds. They use the same
reserved client, signature, token type, subject and introspection restrictions.
Check the private source at mint and before release and the live person
and Workspaces flag at introspection. Replicas reject unknown purposes.

The signed marker excludes person authority at the receiver. Introspection
does not see the requested operation. NyxID confines the bearer to the
first-party GET reader for that purpose. The facts reader allows only
`getMe`, `getWorkspace`, `getPeriodUse`, `getUsage`, `getWorkStats`, `listMembers`,
`listAgents`, `listDepartments`, `getTeam`, `listWorkItems`, `getWorkItem`,
`getAsk`, `listAsks` and `getRuntime`. Reports on finished tasks and departments
use the same membership and appointment checks as the agent list. A private
template preview still requires active owner or administrator membership.
Use `getRuntime` only to verify the private runtime of the person's own
computer agent before preparing settings lines. Neither reader gives the
credential to an agent or accepts a destination from chat.

[Personal ask notices](chat/14-guild.md#answering-workspace-asks) use
`purpose=workspace_ask_notice` with the same short delegated profile.
The server checks the active person and personal flags at issue and
introspection. Only the notice reader uses this credential, for `getMe`,
`listAsks`, `getAsk` and `getWorkItem` on the configured service. Check
the active member ID before reading asks. This profile cannot act for an
agent or answer an ask.

A [private chat answer](chat/14-guild.md#answers-from-a-private-chat) uses
a separate reserved client, purpose `guild_answer`, delegated true and a
60-second maximum. It has no session, name or scope. Its sole RFC 9396
`authorization_details` entry has type `guild_answer`, `workspace_id`,
`ask_id`, `ask_revision`, `body_sha256` (lowercase SHA-256 of the exact
request bytes), `confirmed_by` equal to `private_chat` and an opaque
`confirmation_id`. Verify the live
owner, private chat and sealed user decision on every introspection.
Return the identical entry to Guild. The token is only for answerAsk.

An [approved setup request](chat/14-guild.md#workspace-setup-requests)
uses the same 60-second delegated profile with its own reserved client
and purpose `guild_request`. Its sole details entry has type `guild_request`,
`operation`, concrete `path` without query, `revision` only for
`updateDepartment`, `updateWorkspace` and `updateTrigger`,
`body_sha256`, `confirmed_by` equal to `page` and
`confirmation_id` equal to the request ID plus a hyphen and the one-based
entry number. The token has no roles. Introspection rebuilds the entry
from the owner’s sealed request and accepts only the entry in progress.
It returns the identical entry and a `roles` array with only the configured
request operator slug when currently held, or an empty array.

## Token Revocation

RFC 7009 token revocation. Always returns `200 OK` regardless of outcome.

```bash
curl -X POST https://auth.example.com/oauth/revoke \
  -H "Content-Type: application/x-www-form-urlencoded" \
  -d "token=REFRESH_TOKEN"
```

Access tokens are stateless and cannot be revoked individually (they expire
after their TTL). Revoke the associated refresh token to prevent further
access token issuance.

---

## Dynamic Client Registration

RFC 7591 dynamic client registration is available for public clients. This is
primarily used by MCP clients and native apps that perform automatic
registration.

Registration is public-only. Requests may omit `token_endpoint_auth_method` or
request `none`, `client_secret_basic`, or `client_secret_post`; NyxID always returns
the effective method `none` and never issues a client secret. Clients must use the
returned metadata: use PKCE S256 and send `client_id` in the token form. Discovery
advertises the token endpoint's broader methods for provisioned clients; it does
not promise confidential dynamic registration. Authorization-code requests read
client credentials from the form; Basic authentication is used by other endpoints
such as PAR and token exchange.

Only DCR clients tolerate unknown scope hints such as `claudeai`. Registration
drops unknown tokens; if any known scopes remain, they form the registered scope
set (`openid` is added when missing). If none remain, including omitted or blank
`scope`, the MCP defaults apply: `openid profile email roles groups proxy
offline_access`. The response's `scope` is authoritative. For example,
`openid email claudeai` registers only `openid email`.

Authorization, PAR, and consent revalidation apply the same DCR-only filtering.
Known scopes that were not registered still fail with `invalid_scope`. An
unknown-only ordinary authorization uses the client's registered scope set;
during incremental consent it instead preserves the current consent scopes, as
an omitted scope does. Admin and developer scope validation remains strict.
When the broker admin-capability policy is enabled, requesting the known broker
scope through DCR remains forbidden, even alongside unknown hints.

Future startup default reconciliation can widen only rows durably marked
`defaulted`. Explicit scope choices, later scope edits, and legacy rows with
unknown provenance are preserved. Metadata-only edits retain provenance, and
conditional migration writes protect concurrent administrator policy changes.

Supplied redirect URIs are validated, trimmed, and deduplicated using the same
validator as developer apps. Registration permits an omitted or empty list for
public native clients. Register callbacks before enabling `auth:oauth-exact-redirects-v1`.
With enforcement enabled, an empty list cannot authorize a callback. Limits are 16 redirect URIs of 2048 bytes each,
64 scope tokens of 256 bytes each, and a 256-byte client name. The existing request
body limit also applies.

Registration errors use RFC 7591 JSON: `error` and `error_description`. Invalid
metadata (including unsupported methods, malformed JSON, wrong field types, or
missing JSON content type) returns `400 invalid_client_metadata`; invalid redirect
metadata returns `400 invalid_redirect_uri`. Oversized bodies retain HTTP 413
with the same JSON shape. Internal failures return a generic `500 server_error`.
Each outcome emits one `nyxid::oauth::dcr` event with a stable reason. Names,
unknown-scope samples and redirect origins are sanitized and bounded; full
redirect paths, query strings, userinfo, request bodies and internal error details
are excluded.

```bash
curl -X POST https://auth.example.com/oauth/register \
  -H "Content-Type: application/json" \
  -d '{
    "client_name": "My App",
    "redirect_uris": ["https://app.example.com/callback"],
    "grant_types": ["authorization_code", "refresh_token"],
    "response_types": ["code"],
    "token_endpoint_auth_method": "none"
  }'
```

Response:

```json
{
  "client_id": "generated-client-id",
  "client_name": "My App",
  "redirect_uris": ["https://app.example.com/callback"],
  "grant_types": ["authorization_code", "refresh_token"],
  "response_types": ["code"],
  "token_endpoint_auth_method": "none",
  "scope": "openid profile email roles groups proxy offline_access"
}
```

---

## Configuration Examples

### Generic OIDC Relying Party

Use these values to configure any OIDC-compatible library or service:

| Setting | Value |
|---------|-------|
| Issuer / Provider URL | The app's **Issuer**, e.g. `https://auth.example.com` |
| Authorization Endpoint | `https://auth.example.com/oauth/authorize` |
| Token Endpoint | `https://auth.example.com/oauth/token` |
| UserInfo Endpoint | `https://auth.example.com/oauth/userinfo` |
| JWKS URI | `https://auth.example.com/.well-known/jwks.json` |
| Scopes | `openid profile email` |
| Response Type | `code` |
| PKCE | Required, S256 |
| Token Auth Method | `client_secret_post` or `none` (public) |

Most OIDC libraries only need the **Issuer URL** and will auto-discover
everything else from `/.well-known/openid-configuration`.

### Grafana Generic OAuth

Register a confidential client with the Grafana callback
`https://grafana.example.com/login/generic_oauth` and the scopes and organization
above. Set `GF_AUTH_GENERIC_OAUTH_CLIENT_ID` and
`GF_AUTH_GENERIC_OAUTH_CLIENT_SECRET` through your deployment's secret manager.
Use the following `grafana.ini` settings for one workspace. Replace the UUID
in both predicates for each deployment.

```ini
[auth.generic_oauth]
enabled = true
allow_sign_up = true
auth_url = https://auth.example.com/oauth/authorize
token_url = https://auth.example.com/oauth/token
api_url = https://auth.example.com/oauth/userinfo
auth_style = InParams
use_pkce = true
scopes = openid profile email org_memberships:read
role_attribute_path = org_memberships[?org_id == '11111111-1111-4111-8111-111111111111' && role == 'admin'] && 'Editor' || org_memberships[?org_id == '11111111-1111-4111-8111-111111111111' && (role == 'member' || role == 'viewer')] && 'Viewer'
role_attribute_strict = true
skip_org_role_sync = false
```

The JMESPath expression yields no role for an absent claim, an empty list,
another organization or an unknown role. Strict mapping denies sign-in in
those cases. Grafana evaluates this mapping at sign-in. Limit the Grafana
session lifetime or require a fresh login to apply membership changes.

### NextAuth.js

```javascript
import NextAuth from "next-auth";

export default NextAuth({
  providers: [
    {
      id: "nyxid",
      name: "NyxID",
      type: "oidc",
      issuer: process.env.NYXID_ISSUER, // e.g. https://auth.example.com
      clientId: process.env.NYXID_CLIENT_ID,
      clientSecret: process.env.NYXID_CLIENT_SECRET,
    },
  ],
});
```

### openid-client (Node.js)

```javascript
import { Issuer } from "openid-client";

const nyxid = await Issuer.discover("https://auth.example.com");
const client = new nyxid.Client({
  client_id: "YOUR_CLIENT_ID",
  client_secret: "YOUR_CLIENT_SECRET",
  redirect_uris: ["https://app.example.com/callback"],
  response_types: ["code"],
});

// Generate authorization URL with PKCE
const code_verifier = generators.codeVerifier();
const code_challenge = generators.codeChallenge(code_verifier);

const authUrl = client.authorizationUrl({
  scope: "openid profile email",
  code_challenge,
  code_challenge_method: "S256",
  state: generators.state(),
  nonce: generators.nonce(),
});
```

### curl Walkthrough

```bash
# 1. Discover endpoints
curl -s https://auth.example.com/.well-known/openid-configuration | jq .

# 2. Generate PKCE
CODE_VERIFIER=$(openssl rand -base64 32 | tr -d '=' | tr '+/' '-_')
CODE_CHALLENGE=$(echo -n "$CODE_VERIFIER" \
  | openssl dgst -sha256 -binary \
  | openssl base64 \
  | tr -d '=' | tr '+/' '-_')

# 3. Open authorization URL in browser
open "https://auth.example.com/oauth/authorize?\
response_type=code&\
client_id=YOUR_CLIENT_ID&\
redirect_uri=http://localhost:8080/callback&\
scope=openid+profile+email&\
code_challenge=${CODE_CHALLENGE}&\
code_challenge_method=S256&\
state=random123"

# 4. After callback, exchange code for tokens
curl -X POST https://auth.example.com/oauth/token \
  -d "grant_type=authorization_code" \
  -d "code=RECEIVED_CODE" \
  -d "redirect_uri=http://localhost:8080/callback" \
  -d "client_id=YOUR_CLIENT_ID" \
  -d "code_verifier=${CODE_VERIFIER}"

# 5. Get user info
curl -H "Authorization: Bearer ACCESS_TOKEN" \
  https://auth.example.com/oauth/userinfo
```

---

## MCP Client Integration

MCP clients (such as Claude Code or Cursor) integrate with NyxID using
standard OAuth discovery:

1. **Resource discovery**: The client fetches
   `GET /.well-known/oauth-protected-resource` from the MCP endpoint to find
   the authorization server URL.

2. **Server metadata**: The client fetches
   `GET /.well-known/oauth-authorization-server` to discover endpoints,
   including the `registration_endpoint`.

3. **Dynamic registration**: The client registers itself via
   `POST /oauth/register` (RFC 7591) as a public client.

4. **Authorization**: Standard Authorization Code flow with PKCE follows.

5. **Token usage**: The client sends the access token as a Bearer token when
   connecting to the NyxID MCP proxy at `/mcp`.

No manual client configuration is needed -- MCP clients handle discovery and
registration automatically.

---

## Troubleshooting

### "Issuer mismatch" errors

Verify that your `BASE_URL` matches exactly the URL your relying party uses
to reach NyxID. Common causes:
- Trailing slash mismatch (`https://auth.example.com` vs `https://auth.example.com/`)
- HTTP vs HTTPS mismatch
- Port mismatch (e.g., behind a reverse proxy)

Check the discovery document:
```bash
curl -s https://auth.example.com/.well-known/openid-configuration | jq .issuer
```

The returned `issuer` must match the `iss` claim in tokens and the URL the RP
uses for discovery.

### "Invalid token" errors

- Verify you're using the correct JWKS endpoint to get the signing key
- Check that the token hasn't expired (`exp` claim)
- Confirm the `aud` claim matches what your resource server expects
  - Access tokens use the selected audience above. Refresh tokens use the default audience.
  - ID tokens use `client_id` as audience

### PKCE errors

NyxID requires PKCE with S256 for all authorization code flows. Ensure:
- `code_challenge_method` is explicitly set to `S256`
- `code_verifier` is sent in the token exchange request
- The verifier matches the challenge from the authorization request

### CORS issues

The routes under `/oauth` and `/.well-known` allow any origin for GET and POST
without browser credentials. Cross-origin JavaScript can send `Authorization`,
`DPoP`, `Content-Type` and `Accept`. Use `credentials: "omit"`. The browser still
navigates to the authorization page for sign-in and consent.

The private API, including device sign-in under `/api/v1/auth`, allows
`FRONTEND_URL`, configured frontend aliases and `CORS_ALLOWED_ORIGINS`.

---

## Environment Variables

| Variable | Default | Description |
|----------|---------|-------------|
| `BASE_URL` | `http://localhost:3001` | Backend URL, used as the OIDC issuer |
| `JWT_ISSUER` | Same as `BASE_URL` | Override the OIDC issuer (usually leave unset) |
| `JWT_PRIVATE_KEY_PATH` | `keys/private.pem` | RSA private key for signing JWTs |
| `JWT_PUBLIC_KEY_PATH` | `keys/public.pem` | RSA public key for JWKS endpoint |
| `JWT_ACCESS_TTL_SECS` | `900` (15 min) | Access token lifetime |
| `JWT_REFRESH_TTL_SECS` | `604800` (7 days) | Refresh token lifetime |
| `SA_TOKEN_TTL_SECS` | `3600` (1 hour) | Service account token lifetime |

# Device login protocol and approval contract

This describes the implementation in the device-login branch. Deployment and
physical-device validation are separate steps. See [ADR-015](ADR-015-auth-device-login.md)
for rollout requirements when upgrading older replicas and [API.md](API.md#selectable-device-login-v2)
for HTTP response shapes.

## Request, approval and delivery

- A requester obtains one public `user_code` and a secret `device_code` from
  `/api/v1/auth/device/request` (legacy account only) or
  `/api/v1/auth/device/v2/request` (selectable account/Agent Key). The independent
  `/auth/agent-key` exchange is restricted to Agent Keys. The private poll secret
  selects the protocol; human code spelling does not grant capability.
- Legacy and v2 codes default to eight characters, displayed `XXXX-XXXX`, for
  installed app compatibility. `AUTH_DEVICE_EIGHT_CHAR_CODES=false` restores
  `2-XXXX-XXXX` v2 issuance for rollout rollback. Incompatible readers/writers
  must be drained before eight-character v2 issuance. Both readers remain.
  Normalize case, separators and I/L→1, O→0, U→V. Ambiguous retained matches in
  either collection fail closed. Reservations survive insertion failures until TTL.
- Only `/login` → Continue with the NyxID app (including the `/login` MFA app
  option) opts into the optional server-returned `app_verification_uri` for QR
  payloads. It is built from origin-only HTTPS `BASE_URL` and
  `/login/device?user_code=…` only when Apple or Android identity is configured
  and frontend/API origins differ. Configuration does not prove OS association.
  On coarse-pointer devices, only tapping the ready, live QR button opens the
  shared “Open NyxID app?” confirmation. Cancel/Escape/Close return focus to the
  QR. Only the affirmative link opens the selected URL in a new tab with no
  referrer, preserving the original tab's private poll. No automatic opening runs
  on request creation, regeneration, mount, polling or resume. The dialog binds
  the exact request object and URL; tap/confirmation recheck the original deadline.
  Close, expiry, terminal state, replacement or eligibility loss retire it.
  Fine-pointer `/login` keeps a plain native QR for external scanning. Every
  non-opted-in consumer, including `/login/device`, `/login/agent-key` request-bound
  verification and onboarding, uses `verification_uri_complete` with no web
  handoff. External scans remain OS-dependent. There is no installation detection
  or universal handoff guarantee. Verified iOS/Android links can load the public
  preview without a camera; approval still requires an authenticated, explicit
  decision. The app asks the user to return to the original browser, which
  finishes through its private poll and cookie session.
  When the OS leaves the link in the browser, the backend redirects to the fixed
  `FRONTEND_URL` approval page, forwarding only the validated public code.
  Older responses and HTTP development use `verification_uri_complete` for a plain
  QR with no tap target. The original browser must collect the approved delivery
  within the existing 60-second post-approval window, including when that window
  extends beyond the original QR deadline. At QR expiry, the browser hides the
  QR/tap/manual-code controls and checks private delivery. No new poll starts at or
  after the original deadline plus 60 seconds. An already in-flight read may finish
  for up to 10 more seconds, solely to receive an existing response; this does not
  extend server approval or delivery deadlines. An error after the poll-start
  cutoff ends collection without retrying. A hung read is discarded at the finite
  response deadline; close, regeneration and unmount fence local adoption sooner.
  Restricted handoffs retain their own strict expiry. Visibility/pageshow resume
  polls promptly after the minimum interval, preserving slowdown/rate-limit backoff.
  The installed scanner accepts trusted frontend/API host payloads. A QR identifies
  a request; opening/scanning/signing in never approves it. No poll secret, token,
  or arbitrary return URL is included. CLI-originated links still omit the code:
  the human copies the separately displayed `user_code` into the approval page.
  See the [app-link runbook](../mobile/docs/APP_LINKS.md) for association setup.
- Step 1 shows the preview and code. Signed-in approvers acknowledge the
  request. Signed-out approvers choose browser persistence and verify inline.
  Step 2 offers full account or restricted access only when the server permits
  it. Step 3 shows the selected key's effective access. For a new key it also
  distinguishes original requester hints, matching filters, and the editable
  grant. The shared card shows the owner and expiry above service rows and lets
  the approver edit a new key's name. Missing requirements identify the scope,
  node or connection to review. Lists of up to five rows open in full.
  Longer lists initially open rows that need a choice and preserve manual
  disclosure changes. Current and future resource grants remain visible when
  details close. Customize holds filters and secondary settings. The final
  approval button authorizes the request. A new key uses “Create key & approve
  device”. Denial is terminal. The approving identity remains visible and
  changeable.
- Human authorization and resource/organization eligibility remain server-owned.
  Existing-key approval issues an independent child credential, without revealing
  or rotating the parent's secret. New-key creation and approval are transactional.
  An account grant produces an account session. Only the requester holding the
  private poll secret can collect the selected result once. Approval starts the
  bounded delivery window; abandoned delivery is cleaned up.
- Normal `/login` retains the legacy account-only browser exchange. Restricted
  credentials are not silently installed as browser sessions. The existing v2
  browser-poll login-code result is a separate explicit exchange, not a scoped
  browser session.

## Mobile request review

The mobile review groups the login code and expiry, reported device, client and
platform, request time, requester address, location, network and reported timezone
in one card above the actions. Staging environment labels and negative
origin/timezone signals stay visible. Hardware, locale and raw user agent are
available under More details within the same card. Code matching and the full
account access explanation precede the explicit approval and rejection actions.
Expanding details never approves a request; a new request starts with the details collapsed. A foreground
refresh of the same request preserves the current disclosure state.

## Production iOS approvals for staging

The production iOS scanner accepts account sign-in QRs from `https://staging.nyxid.ai` and `https://staging-api.nyxid.ai` for users with the production feature flag `auth:staging-qr-login`. The user reviews the request and chooses Approve or Reject on the existing device-login screen. Staging requires an existing active personal account with the same verified email as the active production account. Both environments enforce MFA for accounts with MFA enabled. The resulting session belongs to the staging user. The flag covers camera scans of `/login/device` for account access. Restricted Agent Key issuance uses its existing environment-specific flow.

1. Deploy the backend changes to staging with `BASE_URL=https://staging-api.nyxid.ai` and `STAGING_QR_PRODUCTION_PUBLIC_KEY_PATH` pointing to a mounted copy of the production JWT public PEM. Staging keeps its own JWT keypair. Refresh the mounted public key and restart staging when rotating the production signer.
2. Deploy the backend to production and distribute the updated iOS app. The feature flag defaults off.
3. In production Admin → Feature flags, enable `auth:staging-qr-login` for the intended users. To verify, initiate a staging web sign-in, scan its QR in the production app, and approve. The initiating staging browser receives the staging account. Disabling the flag blocks subsequent staging previews and decisions, including approval of an already previewed request.

The phone sends a staging scan to the production API using its ordinary session. Production signs a 20-second assertion for a fixed staging endpoint. Each decision binds the reviewed staging request ID, the action and both account IDs. Staging validates the assertion with its pinned public key and uses its own device-login transaction and private poll for delivery. Production session credentials stay on the production side.

## Requester hints in `/login/device` and `/login/agent-key`

Both pages use the [web language preference](MULTILINGUAL.md#choosing-a-language)
throughout verification and access review, including when signed out. The
requester's reported locale is a device detail. Approval links accept no
language override.

| Parameter | Accepted values / limit | Meaning |
|---|---|---|
| `user_code` | One valid eight-character code or prior v2 marker | Public request lookup; never sufficient authority to approve |
| `show_details` | `true` or `false`; default `false` | Expand the public requester details on initial load; presentation only, with no effect on identity, scope or approval |
| `login_type` | `full` or `agent`; device default `full`, agent-key default `agent` | Suggested access tab; agent-key cannot choose full |
| `key_source` | `existing` or `new`; default `existing` | Suggested source, without selecting/creating a key |
| `key_name` | 1–64 characters | New draft name |
| `expiry_days` | `7`, `30`, `90`, `365`, `none`; default `90` | Draft expiry choice |
| `platform` | `generic`, `codex`, `claude-code`, `openclaw` | Attribution hint |
| `permissions` | Repeated/CSV; ≤1,024 decoded combined characters | NyxID scopes: `read`, `write`, `admin`, `openid`, `profile`, `email`, `services:read`, `services:write`, `proxy` |
| `services` | Repeated/CSV; ≤4,096 decoded combined characters | Catalog slugs, each 1–128 lowercase letters/digits/underscore/hyphen, starting alphanumeric |
| `service_permissions` | Repeated/CSV; ≤8,192 decoded combined characters | Catalog `slug::scope`; bare provider scopes remain accepted as filters |

`expiry_days` prefills the date picker with the UTC date that many days ahead;
date-only choices expire at 23:59:59 UTC on that date, following backend parsing.
The grant summary and approval payload use that same instant. A `none` hint
starts the new parent at 90 days. The approver can explicitly choose No expiry
for this owner. Clearing a date uses the finite 90-day server default.
A new child credential defaults to 90 days, clamped to the parent expiry. An
existing parent is never modified when issuing a child. Stored legacy child
nonexpiry remains unchanged during authentication and delivery. See
[API key issuance and deployment](API_KEY_ISSUANCE.md) for replica/client rollout.

Raw query length is bounded to 49,152 characters. Unknown names, malformed percent
encoding, control characters, empty list entries, invalid enum values and duplicate
single-value parameters fail visibly. `key_name`/`key_source` require agent mode.
Unknown provider permissions and services remain unresolved until the approver
corrects or removes the matching filters. The original hints remain visible.
New drafts start with requested scopes and disclose proxy as a dependency for
service requirements, including bare provider filters. With no scope or service
hints, the main review offers “Use built-in read only” and “Use your connected
services”. The second choice selects proxy and includes built-in read.
Creation waits for a scope choice. Only the approver's final confirmation
authorizes the grant.

Never trust URL-supplied owner/org IDs, actual service/node UUIDs, key IDs, allow-all
flags, capability flags, provider grants, consent snapshots, authentication kinds,
redirect destinations, credentials, access/refresh tokens or requester identity.
Those are not supported request-hint parameters. Browser `resume` is a narrowly
scoped internal resumption token, not a grant/configuration hint.

Valid hints remain in the request page during inline password/MFA verification.
For a review link with requester details already expanded, append
`&show_details=true` to the server-issued verification URL. The user can collapse
the details again; returning through the stepper keeps that choice. Clicking
“Review request” returns to step 1 and expands the details. Neither action exposes
credentials or skips identity verification.
On an explicit social-verification click, tab-local storage retains the context ID,
expiry and query (never a credential). The callback returns to a fixed trusted
frontend request URL and restores the saved hints only for that same code and
unexpired context. Anonymous preview writes no storage. Legacy bounded `resume`
links remain readable; missing/expired resumption fails visibly. Terminal decisions
clear the resumption entry.

## Constructing an approval link

Start a real request on the intended deployment. For an AI agent that must receive
restricted access, use the independent Agent Key exchange:

```sh
nyxid login --agent-key --no-wait --output json --profile mail-agent \
  --key-source new --key-name "Mail and code assistant" \
  --scopes read,proxy \
  --service-permission 'api-google-gmail::https://www.googleapis.com/auth/gmail.readonly' \
  --service-permission 'api-github::repo' \
  --expiry-days 30 --platform codex
```

Use `--device` instead of `--agent-key` when the human may choose either full
account or restricted access. The two flags are mutually exclusive. On that
selectable exchange, `login_type=agent` suggests a choice; it does not prevent
the human from granting full account access. The CLI accepts the following options
and encodes their values into the approval URL:

| CLI option | URL parameter | Behavior |
|---|---|---|
| `--login-type full\|agent` | `login_type` | Defaults to `agent` when any preferences are supplied; `--agent-key` rejects `full` |
| `--key-source existing\|new` | `key_source` | Suggest the key-selection view |
| `--key-name` | `key_name` | Prefill the new-key name |
| `--scopes` (alias `--permissions`) | `permissions` | Requested NyxID scopes |
| `--service` (alias `--services`) | `services` | Requested catalog slugs |
| `--service-permission` (alias `--service-permissions`) | `service_permissions` | Requested `catalog-slug::provider-scope` values |
| `--expiry-days` | `expiry_days` | Prefill new-key expiry |
| `--platform` | `platform` | Prefill attribution |

Scope/service options accept repeated or comma-separated values. The CLI requires
catalog qualification for provider scopes so it cannot accidentally match an
unrelated service. It validates enums, control characters, empty entries and the
browser's decoded length limits before creating a request. Preferences conflict
with `--password`, `--callback`, `--code` and `login resume`; scoped preferences also
conflict with `--login-type full`. Hinted requests never fall back to the full-account
browser callback if the backend lacks the requested protocol.

The explicit `--callback` full-account path uses a CLI-held random PKCE verifier
and sends only its S256 challenge, a random state, the loopback port and CLI user
agent to `/cli-auth`. After human confirmation and any required MFA step-up,
`POST /api/v1/auth/cli-token` with `code_challenge` and
`code_challenge_method: "S256"` returns only a 60-second single-use code. The
prepared access/refresh/session delivery is encrypted in the existing native
sign-in delivery store; session and refresh rows are installed transactionally
only on redemption. The browser navigates to the exact
`http://127.0.0.1:<port>/callback?code=…&state=…`; bearer tokens never enter a URL.
The CLI checks the exact callback path and unique code/state, then posts the code
and private verifier in the body to `/api/v1/auth/cli-code/redeem`. That route
shares the native sign-in redemption implementation (S256, expiry, one-time
transactional claim), with an encrypted purpose discriminator that prevents CLI
and mobile-social cross-redemption. Mobile-social writers omit the default purpose
to preserve the existing BSON payload; readers treat an absent purpose as
mobile-social. CLI writers include the explicit purpose inside the authenticated
ciphertext. Credential-bearing HTTP requests forbid redirects and
require HTTPS except literal loopback development targets. The callback reader
bounds headers to 4 KiB and each connection to five seconds within the overall
120-second wait. Invalid requests do not finish login.

The page rejects callback requests lacking state or a valid S256 challenge before
issuance, so older CLI callback clients fail closed and can use ordinary device
login. A newer page also rejects an older backend response containing tokens
instead of a code. Direct JSON callers of `/auth/cli-token` without challenge
parameters retain the body-only token response and the same first-party human
and derived-MFA requirements. The SPA keeps `form-action 'self'`; no loopback
form or browser connection allowlist expansion is required.

The CLI prints `request_id`, `user_code`, the unchanged bare `verification_uri`,
**`verification_uri_complete`**, `expires_at`, `interval`, `profile` and `auth_kind`.
Share the URL and `user_code` separately. The CLI retains the
`verification_uri_complete` field for compatibility, but it contains only approval
preferences, never `user_code` or `device_code`. Without preferences it equals the
bare `verification_uri`. Text output and interactive browser opening use that same
code-free URL. The human must copy/paste or type the displayed code before reviewing
the request; `--clipboard` can copy it locally without adding it to a URL. With
`--no-wait`, the CLI stores the private polling secret locally and returns without
opening a browser or polling.

Direct API clients can build their own hinted URL from the returned challenge.
Start from the bare `verification_uri` and display `user_code` separately for
manual entry. Never append either code to a CLI login link, generate a code locally,
or substitute a different approval route. The backend's completed URL remains
available for the separate browser-owned QR flow.

For a direct API integration, this builder supports either challenge shape:

```js
function buildAgentApprovalUrl(challenge) {
  const url = new URL(challenge.verification_uri);
  url.search = "";
  url.hash = "";
  const hints = {
    login_type: "agent",
    key_source: "new",
    key_name: "Mail and code assistant",
    permissions: "read,proxy",
    service_permissions:
      "api-google-gmail::https://www.googleapis.com/auth/gmail.readonly,api-github::repo",
    expiry_days: "30",
    platform: "codex",
  };
  for (const [key, value] of Object.entries(hints)) {
    url.searchParams.set(key, value);
  }
  return url.href;
}
```

`URLSearchParams` encodes spaces, commas, colons and provider-scope URLs once. Do
not pre-encode the values. Here `permissions=read,proxy` describes NyxID access;
`service_permissions` describes requested provider access. Discover catalog slugs
and `scope_catalog` entries from `GET /api/v1/catalog?include_all=true` on the
target deployment. Use its scope values, not human labels or guessed permission
names. The Gmail/GitHub example must be adapted if that deployment lacks them.

Show the resulting link to the human. After they review and explicitly approve,
resume using the CLI's local `request_id`, not the public `user_code`:

```sh
nyxid login resume <request_id> --output json
```

The saved request retains its destination profile. Inspect the delivered
`auth_kind` and grant before using it. Never self-approve or silently substitute
full account credentials when restricted access was required. Expired or denied
requests require a new request and human approval. URL prefilling requires the
updated approval frontend; this branch specification is not a deployment guarantee.

## Service discovery before and after approval

Before authentication, call `GET /api/v1/public/config` without an `Authorization`
header; an Agent Key on this human-only route is rejected. It advertises configured social
providers, email/password availability and the invite-code registration gate.
`POST /public/mcp` with JSON-RPC `tools/list` discovers only operations covered by
enabled anonymous endpoint rules; it is not the full service catalog and cannot
execute tools. `GET /api/v1/catalog-specs/{spec_key_or_catalog_slug}/openapi.json`
serves registered static provider overlays, without proving deployment enablement
or user authorization.

The service catalog requires authentication. With an existing authorized profile:

```sh
nyxid catalog list --all --profile mail-agent --output json
nyxid catalog show api-google-gmail --profile mail-agent --output json
nyxid catalog endpoints api-google-gmail --profile mail-agent --output json
```

`catalog --public` suppresses saved credentials; it does not bypass the current
catalog routes' authentication requirement. Authenticated catalog metadata
describes visible service templates. `scope_catalog` is a curated provider menu,
not proof of a connection's actual granted scopes. `GET /api/v1/keys` returns
caller-filtered connections, including disabled rows; require `is_active=true`
before checking credential health.

The approval UI resolves the human's eligible connections after verification.
With first-party human authentication, `POST /api/v1/auth/device/options` and
`POST /api/v1/auth/agent-key/options` accept `{"user_code":"<server-issued user_code>"}`.
`POST /api/v1/auth/login-code/options` takes no body and discovers choices for
minting one-time login codes. Request-only browser verification uses
`GET /api/v1/auth/approval/{id}/inventory`, which requires its verified approval
cookie and returns both `options` and `catalog`. Agents cannot use their keys to
call human-only options or self-approve; they should share the issued login URL
and let the human choose.

After delivery, discover operations using the granted profile:

```sh
nyxid whoami --profile mail-agent --output json
nyxid mcp discover --profile mail-agent --output json
```

`mcp discover` calls `GET /api/v1/mcp/config` with that credential. It returns the
server's service/node-scope-filtered services, operation IDs, input schemas,
recommended skills and diagnostics. It does not merge in the public catalog or
switch to another profile when access is refused. A revoked Agent Key is not
retried with a full account session. Discovery is a current view; live approval
policies, provider permissions and service availability still apply at execution.
`mcp config` remains the separate command for client connection configuration.

## Signed-out approvers and insufficient authority

1. Public preview shows the requester without granting credentials or exposing the
   approver's service connections. CLI links open `/login/device` with optional
   approval preferences, and require manual code entry. Browser-owned QR payloads
   use `/login/device?user_code=XXXX-XXXX`, preserving installed scanner support.
2. The signed-out approver chooses **Only for this request** (default) or
   **Keep me signed in** on the request page. The shared login component offers
   configured Google, GitHub and Apple providers, the NyxID app, and email/password
   when enabled. Password and its configured NyxID MFA verification stay inline.
   Social providers return to this request with tab-local hints and handle their
   own authentication challenges, matching ordinary social login. Password and
   social identity require NyxID MFA when enrolled. App verification uses an
   existing first-party human session: verified parents retain their assurance;
   unverified legacy/mobile-exempt parents may skip the extra prompt only with
   the account's approved-sign-in preference enabled.
   The original request expiry keeps running throughout verification.
3. **Only for this request** creates an opaque, HttpOnly browser proof accepted
   exclusively by `/api/v1/auth/approval`. It is bound to the actual request ID,
   flow, code, verified human and expiry (at most ten minutes). It cannot authorize
   `/users/me`, general account APIs, or another request. It creates no ordinary
   session or access/refresh token. An existing browser session is not revoked.
4. **Keep me signed in** also creates a normal browser session, atomically with
   completed identity verification. It survives approval or denial. Browser
   persistence and the requester's access are independent choices.
5. The approver chooses full account access or an eligible existing/new Agent Key,
   then explicitly approves or denies. Verification never approves the requester.
   Password authentication requires NyxID MFA when enabled on the account. Successful decisions
   close the proof; replay cannot grant again. Cancellation and expiry also end it.
6. An identity change clears key/connection choices. Pending responses from the
   previous identity cannot settle approval. An ended proof must be verified again.

Under `/api/v1/auth/approval`, the dedicated identity API supports begin
(`POST /` with `flow`, `user_code`, `keep_signed_in`), status/cancel (`GET`/`DELETE
/{id}`), password/MFA (`POST /{id}/password`, `POST /{id}/mfa`), app request/poll
(`POST /{id}/app`, `POST /{id}/app/poll`), inventory
(`GET /{id}/inventory`), and final decision (`POST /{id}/approve` or `POST /{id}/deny`).
Unsafe requests require the configured frontend Origin. The browser proof is a
host-only cookie scoped to `/api/v1/auth`; responses are `no-store`. Context IDs
and validated hints may be held in session storage; credentials never appear in
URLs or storage. Social verification requires tab storage so a provider redirect
cannot discard the context and silently become a normal login.

App verification requests use the installed eight-character device-code protocol
and carry a server-only `login_approval_id`. Approval records the verified human
without issuing tokens or a session. Only the bound browser proof and private
device secret can complete identity verification. The identity proof, app delivery
claim, and optional browser session commit together. Ordinary device poll routes
cannot redeem an app identity request. Identity verification leaves the original
request pending for explicit access review and approval.

Deploy support for request-bound app verification on every backend replica before
publishing the approval frontend that offers it. Older replicas do not understand
`login_approval_id` and must not handle these new identity requests. Existing
ordinary login and installed app/CLI protocols remain available throughout this
backend-first rollout. To roll back the backend, first revert the updated approval
frontend and drain outstanding app identity requests (at most ten minutes). The
public-code rollout also follows [ADR-015](ADR-015-auth-device-login.md).

Being signed out differs from lacking authority. An Agent Key or third-party OAuth
credential cannot approve a new login. The approver must prove their human identity
through an existing first-party session or the dedicated verification flow. Neither
choice creates missing organization rights, provider connections or scopes. Choose
an eligible key/connection, arrange access with its owner, or deny; never silently
substitute full account access. Normal `/login` retains its existing behavior.

## What choosing an account grants

For a **new Agent Key**, each selected service connection (`UserService` ID)
grants its complete provider permissions. The review shows Personal or the
owning organization. Labels alone cannot establish the upstream identity.
An email address requires authoritative connection data. Selecting a connection
keeps the current NyxID sign-in. The final create-and-approve action binds the
reviewed connections and permission snapshots. Missing connections direct the
approver to AI Services or to matching filters in Customize.

Account-only scopes require no service connection. Every key includes read
subject to its resource restrictions and authorization rules. Read is shown as
text. The review shows write included by admin as a dependency. To narrow
provider access, choose a connection with narrower provider permissions.

For an **existing Agent Key**, the card reviews effective bindings including
per-key credential overrides. To change the grant, the approver chooses another
key or creates a new one. Approval issues an independent child credential.

## Matching and consent freshness

Search edits matching filters. The selected-filter panel counts permission
filters independently of connection choices and groups them by service with
removable pills. Group selection uses the full group
during search. Enter selects the highlighted item when present. Escape returns
focus to search, and pill removal keeps focus in the panel. Filter edits retain
the prior draft, and the review identifies retained access and any differences
from the original request. The form's submitted draft drives the final grant.

Options return live `connections`. Each eligible key returns `effective_services`
and `permission_snapshot`; effective provider credentials resolve that key's
`AgentServiceBinding` override before the default user connection. Platform-bound
services use the catalog platform credential path, which precedes user overrides
in execution; consent reads availability metadata without decrypting credentials.
Their provider scopes are unreported and cannot satisfy specific provider-scope
filters or an exact-access claim. Catalog joins use
`catalog_service_slug`. Every requested permission/service must match, including
usable NyxID `proxy`/legacy `proxy:*` access. Exact matches precede extras; identity
permissions, extra services/nodes, future wildcards and unreported access remain
visible. Unknown access is never called exact. Legacy OAuth provider-token fallback
is classified as unreported provider access because execution may synchronize
scopes from another row. Provider filters do not narrow a stored connection.

Restricted keys with `allow_auto_connected_services` resolve their current IDs
through `key_service::effective_allowed_service_ids`: active rows owned by the key
owner with `source=auto_provision` or `credential_binding=platform` are included.
Both `ResourceSummary.auto_connected` and `EffectiveService.auto_connected` use
that classification. The grant includes future platform rows for that same owner,
and is always disclosed as extra access. It never implicitly grants another
owner's platform rows. Personal keys may separately select eligible organization
resources under the existing scope policy; organization keys stay within their
owner. `personal_owner_id` from options anchors draft ownership.

The draft's platform-grant setting uses the existing platform scope control. Owner
changes clear selected resources and wildcard grants. Approval snapshots include
all current implied platform connections as well as explicit connections; provider
filters cannot narrow those grants. The durable flag itself is part of existing-key
consent. New platform rows added later remain covered by the disclosed future grant.

A new draft prefills a connection only when exactly one eligible personal,
non-node-backed exact connection exists for the requested service. Broader,
ambiguous, unknown and node-backed connections require an explicit choice.
The form and final action show the count and names of services still requiring
a connection after prefill and as selections change.
The review summary and each service row count known extra permissions separately
from connections whose provider access is unreported. For new and existing keys,
only NyxID permissions beyond the matching filters and their dependencies count
as extra. The review includes built-in `read` on every key, `proxy` for service
or provider permission filters, and `write` for an `admin` filter. All granted
permissions remain visible. Each reported provider scope counts once per
connection after alias normalization. An empty reported scope list has no
provider permissions. An absent list means the access is unknown.
The rows show selected connections, their effective provider permissions,
missing requirements and optional access. Ready to approve means the draft
passes validation and meets current filters. Customize holds filters and
secondary settings. “Remove optional extras” is available in new drafts with
removable access. It keeps chosen connections for requested services and
covering bare provider filters, removes wildcards and unrelated grants, and
preserves eligible node access already granted for retained connections.
When it removes `admin`, it keeps `write` if the matching filters request it.
It uses built-in read as the baseline when no scope remains. The review
recalculates missing choices and continues to show retained provider
permissions and unknown access. Changes take effect only upon explicit final
approval.

New web clients send `selection.permission_snapshot` for existing keys or
`selection.connection_snapshots: [{service_id, permission_snapshot}]` for new keys.
The server compares the snapshot inside the issuance transaction and fences the
reviewed resource records against concurrent writes. The fence uses the counter
that execution bindings leave out, so an approval never stops running assistant
turns. A changed grant returns a refresh/review conflict. Unchanged unavailable extras do not invalidate an otherwise
usable existing key. Fields are optional for installed clients predating this
extension. Snapshots do not replace ownership, scope or session checks. Ordinary
OAuth access-token refresh does not change a permission snapshot when stable
credential identity and scopes remain equal.

## AI discovery and distribution

- This document is the canonical URL and approval contract; [API.md](API.md#selectable-device-login-v2)
  defines HTTP shapes and `frontend/src/schemas/login-request.ts` enforces hints.
- The NyxID skill routes login-link tasks to
  [references/device-login.md](../skills/nyxid/references/device-login.md). The CLI
  skill installer includes that reference in its fallback file list.
- [AI_AGENT_PLAYBOOK.md](AI_AGENT_PLAYBOOK.md#human-approved-agent-login-links)
  provides the public login recipe. Both `/llms.txt` and `/llms-full.txt` serve this
  playbook without authentication, with deployment-specific URLs. The server
  embeds it at build time; editing the source does not update running deployments.
- The MCP transport currently exposes tools, with no device-login specification
  resource or login-link builder. Public documentation and the installed skill
  are the available discovery paths, including before an agent has credentials.

## Source and test pointers

- CLI preference validation and URL construction: `cli/src/auth/login_hints.rs`
  and `login_exchange.rs`; command-level regressions: `cli/tests/login_resume.rs`.
- Public metadata and credential-scoped operation discovery:
  `cli/src/commands/catalog.rs`, `cli/src/commands/mcp.rs` and `backend/src/handlers/mcp.rs`.
- Request lookup, issuance/reservations: `backend/src/services/auth_device_service.rs`,
  `auth_device_service/public_code_tests.rs`; indexes: `backend/src/db.rs`.
- Capability, verification URI, legacy decisions/delivery: `backend/src/handlers/auth_device.rs`.
- Key options, binding resolution and consent fences:
  `backend/src/services/auth_agent_key_login_service/consent.rs` and `tests.rs`.
- UI and terminal/request state: `frontend/src/components/auth/device-approval.tsx`.
- Bounded raw query parser: `frontend/src/schemas/login-request.ts`; social resumption:
  `frontend/src/lib/login-resume.ts`; comparisons: `frontend/src/lib/login-permissions.ts`.
- Real React runtime/browser regressions: `frontend/e2e/device-approval.spec.ts`.
- Unchanged installed scanner: `mobile/src/features/auth/__fixtures__/installed-deviceUserCode.ts.txt`
  from `78cb26b3^`, exercised by `installedScanner.test.ts`. This proves source/parser
  compatibility, not physical-iPhone behavior.

## Agent Key login

`nyxid login --agent-key` authorizes a CLI profile with a child login
credential attached to an existing or newly created Agent Key. The [key
issuance spec](API_KEY_ISSUANCE.md) governs parent permissions and credential
lifetimes. The links and approval code in [Constructing an approval
link](#constructing-an-approval-link) also apply to this exchange.

- **Routes**: `POST /auth/agent-key/{request,poll,preview}` are public with shared per-IP limits. `POST /auth/agent-key/{options,approve,deny}` live in `api_v1_human_only`; session/access JWTs for people are required, and API-key, service-account, delegated, and relay tokens are rejected. Approver actions have per-IP and per-user limits. `GET/DELETE /auth/agent-key/self` live outside the human-only group and require the calling child credential; DELETE can revoke itself even without a write scope. `GET /api-keys/{id}/credentials` and `DELETE /api-keys/{id}/credentials/{credential_id}` inherit key-management auth and personal/org ACLs; API-key callers are rejected by that router, and mutation requires write authority.

- **Credential model**: `api_key_credentials` stores only a SHA-256 hash of each `nyxid_ag_` secret, its parent ID, copied owner, sanitized label, request ID, lifecycle metadata, and bounded expiry. `validate_api_key` returns the live parent plus `api_key_credential_id`; scopes, restrictions, bindings, rate limits, and audit attribution stay on the parent. Existing-key selection never edits or rotates that key. New-key creation uses the existing scope-authorized validation path, defaults both allow-all flags to false, and discards the primary secret; delivery always uses a child.

- **Exchange**: `agent_key_login_requests` stores domain-separated HMACs of the opaque `nyx_akl_` device code and user code. Approval atomically commits the pending claim, optional key insertion, child issuance, and encrypted delivery in a MongoDB transaction. Pending requests last 10 minutes; approval opens a 60-second delivery window. Poll atomically claims approved -> delivered once and unsets ciphertext. Deny races only on pending. Failed approval transactions commit no orphaned key or credential. Poll/preview expiry and the `AGENT_KEY_LOGIN_SWEEP_INTERVAL_SECS` sweep (default 60; 0 disables) revoke undelivered children; terminal TTL never removes an unfinished cleanup marker. New rows set legacy `key_was_created=false` with separate `key_created_by_approval` attribution, so old sweepers cannot delete reused parents. Legacy pending-created parents remain ineligible for new consumers until delivered.

- **Revocation**: logout revokes only the calling child (`logout`); the key detail page revokes a child (`web_revoke`). Parent revoke/rotation deactivates children (`parent_revoked`/`parent_rotated`), and parent/child expiry is checked live. Metadata-only approval, denial, delivery, and revocation audits never contain codes or secrets.

- **Anti-phishing and privacy**: share the CLI's code-free `verification_uri_complete` and `user_code` separately; the human must enter the code manually. CLI links contain only validated preferences. Browser-owned QR links retain their existing code-prefill contract. The public `/login/agent-key` page follows the device approval URL contract: validate and retain the code/hints, perform a non-mutating preview for a valid URL code, and require Continue for manually entered codes. Malformed input fails visibly. Phone QR contains a user code, never a credential; scanning/deep linking prefills both web and mobile. Preview, scanning and verification never approve. Review echoes the code through final confirmation and instructs the approver to match the requesting device/terminal and reject a mismatch (RFC 8628 §§3.3.1, 5.4). Approval always requires review, key selection, permission confirmation, and an explicit decision with >=750 ms throttling. `/login/code` minting is unaffected. The computer's QR path uses anonymous preview polling at >=5 seconds, component state only, and clears temporary state at terminal/unmount without storing account credentials or cookies.

- **CLI profiles**: atomic mode-0600 `token`, `auth_kind=agent_key`, safe `agent_key.json`, and existing `base_url` handling. Stale account access/refresh/user files are removed. Saved Agent Key credentials never refresh, parse JWT expiry, or prompt for account login. `whoami` uses [GET /users/me?view=identity](API.md#get-apiv1usersme) for Agent Keys from any credential source and plain `GET /users/me` for account credentials. Saved Agent Key JSON uses the minimal identity object in place of the previous `auth` metadata object. Deploy a backend that supports this response before updating the CLI. On an older backend, `whoami` surfaces the 403 without retrying with the child-self endpoint. `status` still gets saved login metadata from `GET /auth/agent-key/self` and shows the account section as unavailable. `session refresh` exits 3. Bounded logout clears the matching local login after best-effort child revocation, preserving a newer concurrent login.

## MFA skip for app-approved sign-ins

`PUT /api/v1/users/me/security` accepts only
`{"skip_mfa_for_approved_sign_ins": true|false}` from a first-party human.
`GET /users/me` exposes that boolean in `profile_config.security`. Absent policy
is on, including accounts created before this preference existed. Only an explicit
false disables it. Turning it back on for an MFA-enabled account requires a live
verified session; disabling requires no step-up. Accounts without MFA can save
either choice. Disabling MFA preserves the preference and rotates its revision.

This covers legacy and v2 account QR login, v2 Agent Key grants and bound browser
handoffs, request-only/persistent app identity, and dedicated Agent Key login.
The server cannot distinguish a QR scan from a manually typed request code.
Approval remains explicit. Sid-less bearers cannot use the exception. Password
and social identity, ordinary login-code issuance/redemption and unrelated
credential derivation stay strict.

Skipped factors remain `mfa_assured: false`. Delivered account sessions carry
`mfa_exemption: approved_sign_in_policy`; they authenticate and refresh while
retaining their actual assurance. Exempt grants/proofs carry a server-authored
`mfa_policy_revision`. Every exempt approval and final delivery writes the live
user policy in the same transaction as its claim. Turning off rotates the
revision, so neither concurrent delivery nor off/on can revive old authority.
Denied undelivered sessions/refresh tokens and child credentials are revoked;
delivery ciphertext is cleared and cleanup is audited. Completed sessions retain
normal expiry/revocation; turning off prevents further exempt derivation.

Missing revisions use a reserved nil UUID generation without a migration. The
transaction fence accepts an absent boolean as on and always rejects explicit
false. The first preference change or MFA-disable revision invalidates nil-stamped
grants. Audits distinguish default policy use with `policy_default: true`.

Use a coordinated traffic cutover to a fully upgraded backend fleet before
publishing the frontend. Default-on approvals immediately write the new exemption;
old replicas cannot deserialize it and may return 500 during a mixed-fleet rollout. Before a backend rollback,
revoke every session matching `mfa_exemption: "approved_sign_in_policy"` and drain
outstanding exempt grants/proofs. Old readers ignore grant revision fields and
fail closed for unverified approval authority.

# AI Services Architecture

Admin service creation, provider linking, and legacy vendor retirement are documented in [SERVICE_CONFIGURATION.md](SERVICE_CONFIGURATION.md).

## Overview

NyxID's AI Services system lets users manage external API credentials, SSH services, and proxy routing through a unified interface. Users interact via the **AI Services page** (`/keys`) or the **`nyxid` CLI**.

---

## Service cards and saved views

The External Services grid groups catalog-backed connections by `catalog_service_id`.
Custom connections remain separate by ID. Each group starts collapsed with a
288px fixed collapsed height and two reserved description lines; expanding a group keeps its connection comparison
table inside the parent. Connection details and history remain on their existing detail pages.

The expanded table shows Classification (personal, named organization with role,
or an actual platform connection), Status, Activity (latest configuration change
with actor and date, or creation), and the exact Slug. Each row links by connection
ID to its detail page, so identical slugs in different organizations remain
distinguishable. Repeated descriptions, endpoints and configuration belong on
the full service page. **Service details** opens
`/keys/services/{groupId}` for the complete catalog group (or one custom service).
This page has Connections, Service information and History tabs. History is
selected by connection ID, and each connection links to its existing full
configuration page. Last-caller attribution remains explicitly unreported when
absent from the API; credential preparation and provisioning-app metadata are
never presented as the last service use.

Standalone **Organization** and **Service** multi-select menus precede search.
Each supports searching and immediate checkbox selection. Active values appear
as individual removable pills (`Org: ChronoAI`, `Service: Aevatar`,
`Service: Codex`). Values within one field match with OR; the two fields combine
with AND. Empty selections mean all. Options come
from actual connection owners and grouped services, keyed by organization ID and
group ID. Clearing either selector leaves other criteria intact. Missing saved
selections remain visible as unavailable until cleared. These selections are
included in account defaults. Organization ownership uses a small circular org
avatar with the existing initials fallback on cards, table rows, filter choices
and pills. Platform sources use the NyxID icon.

The toolbar keeps Organization, Service, and search as its filtering controls;
the additional Filters menu has been removed. Search applies on submit or blur.
Non-default scope, service-state, type, and hidden auto-connected criteria appear
as removable pills so they cannot silently hide connections. Display controls label
the current scope and whether auto-connected entries are Included or Hidden.
Clear filters restores all accessible services, including auto-connected entries. Active criteria can
also be cleared together. In sticky mode Connect Service becomes **+ Connect** and
Personal/All services becomes its active view icon, with accessible labels and
hover tooltips. The preview refresh button is removed. Returning to the normal position restores their text. Explicit
12px toolbar padding and a 10px gap separate controls from the selected pills;
pills retain their own 6px gaps and fit within two rows before scrolling.
These controls apply to both the grid and table. All services is the default scope,
including organization-only and platform-only groups. Personal is an optional
preset: a group is included when it has a personal connection, and its accessible
organization and platform counterparts remain visible.
All states/types and auto-connected services are included by default.
Source options come from the current connection list. Enabled/disabled
uses `UserService.is_active`; it does not assert credential health or readiness.
Personal scope selects groups; the other criteria filter individual connections.
Organization/platform source filters still match only those connection classes.
Expanded tables show only matching
rows and the parent displays the matching count against the group total. With no
filters all siblings are visible. The full service page always contains every
accessible connection in the group, independent of list filters.

Source avatars sit at the bottom right of the card body without a visible label.
Hovering or focusing a stationary circle brings it forward and shows its source
name. Extra sources remain reachable through the overflow count.

Billing checks the service configuration before credential supply. A service with
no configured NyxID usage charge shows **—** for every connection, including
supplied API keys, OAuth apps, disabled connections and nodes. Its tooltip is
exactly **Not billable by NyxID**. For a service with billing configured, a
connection shows **NyxID managed** when NyxID supplies the selected key or
OAuth developer app, **BYOK** when the person or organization supplies it, and
**Unverified** when the supplier or service configuration cannot be established.
A connection requiring no provider credential is also **NyxID managed** when service billing
is configured. Free grants, allowances, promotional credits, caller rollout and
wallet debits never change this classification. A bill covered entirely by a
grant remains **NyxID managed**; grant coverage of an additional fee on a supplied key does
not turn BYOK into **NyxID managed**. The label identifies the connection's
relationship to the platform; the payer and usage charges remain separate.

The service-wide gate is true if any credential class has a configured charge.
It is distinct from the selected connection's price lane: a service can have
platform pricing while a BYOK connection has no NyxID fee. Grouped cards count all
represented categories, including disabled connections; all-unpriced groups show
one dash. Hover lists each connection and its actual/configured charge separately.
Clicking opens the first NyxID connection's billing panel, or the first connection
when none uses NyxID credentials. Expanded rows use the same classifier.

Card billing summaries show **Platform managed** beneath the billing count when
every displayed connection uses a confirmed NyxID key/app or is auto-connected.
Mixed groups show the number of managed connections. This indication also appears
for free managed connections; payment, grants and connection ownership do not
establish management. Restricted or unavailable insights do not infer it.

The additive insight fields `service_billing_configured` and `credential_supplier`
carry the service-wide gate and selected credential provenance. Existing
`credit_billing_configured`, `rates` and `charge_status` describe the connection's
charges. Restricted metadata stays null. Disabled connections preserve known
configuration/provenance; unavailable agent overrides never borrow the default
connection's supplier. None of these reads decrypts a credential or changes billing.

`/keys` also exposes `oauth_app_source` (`platform` or `byo`), separately from
personal/organization ownership. Successful OAuth authorization and refresh
atomically record `oauth_app_observation` with the app source, credential epoch
and timestamp. Source comes from the actual credential-resolution branch,
including embedded BYO apps whose legacy owner-reference field is empty.
The shared read-only resolver honors explicit selection and current observations;
disagreement stays unknown. An epoch change or newer authorization invalidates
an old observation. It batch-loads legacy provider-token records to match owner,
provider, token association and identical copied ciphertext. Ciphertext is never
decrypted or exposed. Missing or ambiguous evidence remains unknown; connection
IDs, retained developer apps and token expiry are not provenance evidence.
Managed APEX observations additionally bind provider UUID, a domain-separated
client-ID fingerprint, government environment and canonical catalog UUID.
The single provider-level `client_assertion.revision` fences installation atomically with the active
provider and connection in the existing token-installation transaction. Execution
checks client/provider/environment/catalog identity independently of signing/API
key rotation, so rotating keys for the same client preserves consent. Missing or
mismatched provenance requires reconnect before token/API-key materialization.
An APEX token without a refresh token stays usable until its actual expiry, even
when refresh is opted in. No known usable lifetime, or expiry without a usable
refresh grant, returns `CredentialUnavailable` and never takes the generic stale-token
fallback. APEX reauthorization clears omitted old refresh/scopes; other providers
retain their existing optional-field compatibility. The managed profile and
resource transport contract are defined in [Service configuration](SERVICE_CONFIGURATION.md#managed-apex-oauth-applications).

Observation writes never alter execution's credential source or pricing lane.
Explicit platform binding wins over a retained user key. A legacy OAuth execution
class of `user_owned` does not prove BYOK.
Non-OAuth stored key records identify the supplied-key path; a user binding alone
does not prove a credential exists. Agent provenance comes from the selected
override rather than the connection default.

Older servers use permitted catalog/connection metadata. Successfully loaded
catalog entries without billing and custom services without catalog links show
**—**. Missing or failed catalog reads remain unknown, including private catalog
entries omitted from discovery. OAuth connections without published provenance
remain unverified until the backend field is deployed. The dash tooltip stays
beside its content; longer details align below, with viewport collision handling.

The label is not evidence of a settled debit. Shared-app OAuth currently uses the
BYOK price lane in execution. A service with only platform-key pricing therefore
has no OAuth usage fee even when the credential supplier is NyxID. The UI must not
attach the platform-key price to that OAuth connection. See the reviewed decision
table and rollout limitations in [Billing labels](plans/service-billing-labels.md).

Agent keys are counted once across the group's connections; partial inventories
show a `+`. Agent key count and last-use time share one compact line. Hover or
keyboard focus shows the key names, recorded caller/application and exact time.
The lower-left **Last edit** summary uses the latest `authorship.last_change` event,
including its actor, and opens that connection's history. Creation and credential
preparation timestamps are not substituted for edits or usage.

BYOK means a supplied API key or developer app. A user's OAuth token is not proof
of their own app: the internal BYOK price lane also includes NyxID's shared OAuth
app. Verified `nyxid_platform_oauth_app` shows **NyxID developer app**; a master key
shows **NyxID key**. The older-server compatibility view recognizes a supplied
OAuth app through its public `oauth_client_id`. Its absence does not establish
platform ownership: an OAuth login or user binding alone cannot identify the app.
It reads legacy catalog credit pricing as well as credential lanes, honors known
platform-only exclusions, and never invents free usage or a numeric plan rate.

Credential source, NyxID charges, and funding are separate. A platform credit grant
can fund an eligible NyxID fee even when the caller supplies their own provider key;
it does not change the provider credential's owner. Conversely, signing into an
account through NyxID's app is not BYOK. This preview shows the configured funding
order; identifying the actual allowance, grant, or wallet used requires per-request
settlement data and is not claimed here.
Personal credentials normally use the personal account, organization credentials
use the owning organization's account, and a platform key uses the acting person's
personal account. These details remain separate for every connection in the table.
The pool summary shows the number of member connections and selection strategy;
the next line shows the pool name and configured failover. Multiple pools show
their count and how many have failover enabled. Hover/focus lists each pool's
members, strategy, policy and slug. Expanded connection rows link to their pools.
These membership links wrap the full pool name and selection strategy within
the connection column. Pools use a network icon; selection strategies use
branching arrows for priority/fallback, a scale for weighted balancing, and a
circular arrow for round robin. Direct connections use a cable icon. The same
strategy icons appear on cards, membership links, routing details, and in the
pool editor. The failover label remains authoritative about enabled retries.
Grouping by catalog does not create a pool or change an individual connection slug.
Click the pool summary to inspect the pool slug, strategy, priority/weight, credential supplier,
billing account/rates, and operation-scoped eligibility/cooldown in a table inside
the card. All members of the selected pool are shown, including members of other
catalog services. Pool management inventory is currently personal or organization
admin only; incomplete access is labeled instead of asserting there are no pools.
AI service routing details are read-only. **Manage in Service Pools** opens the
selected pool under its personal or organization owner and scrolls its expanded
card into view. Pool configuration, member ordering and policy edits live in
**Service Pools** only.

Personal discovery preference is separate from pool selection. `Discovery #n`
pills belong to individual connections: the shared connection table shows each
authorized dense rank, while a collapsed group chip names its best-ranked
connection from the complete group and expands that card. Filters hide rows
without renumbering ranks; groups remain alphabetical and connection rows retain
inventory order. Inline Agent order controls use the complete service group and
preserve filters, saved views and the expanded card without writing service-view settings.
Within equal relevance, discovery preference refills only that catalog service's
occupied slots; unrelated services retain their slots. NyxBot also enforces
personal-first saved order at execution within each catalog group. Exact calls
are refused when out of order, never silently moved to different credentials.
Other clients retain advisory discovery ordering. Owner one-turn selection and
bounded server-verified fallback are described in
[NyxBot service execution](NYXBOT_SERVICE_EXECUTION.md).

Priority pools support bounded failover; round-robin and weighted pools select a
single member per request. Omitted/null priority policies use server defaults, not
"failover off". Disabled pools, disabled members and failed inspection remain
explicit. Eligibility is metadata inspection, not proof of a successful upstream
request. The Same API inspector applies the entered method/path on Inspect; AI
chat inspection uses POST chat/completions. Reads refresh every 15 seconds while
open. A failed read discards cached eligibility.

The pool editor saves settings and membership in one revision-checked PUT. Dragging
or using reorder arrows creates a strict priority sequence, preserving weights,
models, enabled state and compatibility declarations. Equal numeric priorities
configure rotation within a tier. The old local-storage-only priority preview is
removed. The Service Pools routing view uses equal-height collapsed cards with
one open route at a time and the same inline routing/billing table.

Each pool attempt retains its own billing identity, credential class and payer.
Known consumption can charge more than one attempt. Within a selected billing
account, eligible allowances fund usage before credit grants and then wallet
credits. This funding order does not select another connection or payer; local
NyxID billing failures remain terminal. See [Service pools](SERVICE_POOLS.md).

The **Saved views** menu saves named filter combinations and lets the user choose
a default. Saving/updating is contained in that menu, with no toolbar Update default
button. Explicitly saved defaults still take precedence on a fresh visit. Search
text is included in each view. Restoring a saved view discards draft filters. **Clear filters** shows everything for
this visit; save a view and mark it as default to reopen that selection. Card expansion is
session presentation state and is never persisted to the account. Draft filters
survive detail-page navigation, but reset on sign-out/account change or reload.

`GET /api/v1/users/me` includes `profile_config.services_view` (null until saved).
`PUT /api/v1/users/me/preferences/services` replaces that one preference group:

```json
{
  "search": "",
  "organization_ids": [],
  "service_group_ids": [],
  "source": "org",
  "state": "enabled",
  "service_type": "all",
  "show_auto_connected": true
}
```

The PUT returns the saved filter object. It derives ownership from `AuthUser`,
rejects unknown fields/enum values, limits search to 200 Unicode characters and
each identifier to 128 characters and each selection list to 100 entries, and uses a dotted MongoDB update to preserve other settings. Existing users need no
migration: legacy singular organization/service fields are read as one-item
arrays (null as empty). Writes use the plural array fields and deduplicate IDs.
Selection order does not change default-view equality. This endpoint changes display preferences only; it does not change
routing, service access, or connection priority.

Older backends omit `services_view`; filtering remains available, but account
saving is disabled until the supporting backend is deployed. The UI never falls
back to browser storage while claiming the preference was saved to the account.

### Named service views

`profile_config.service_views` contains up to 20 private named views and a nullable
`default_id`. Each view has a unique `id`, a trimmed name of 1–100 Unicode
characters, and `filters` using the existing service-filter contract.
`PUT /api/v1/users/me/preferences/service-views` replaces this workspace with
`{ "views": [{ "id": "...", "name": "Team services", "filters": { ... } }], "default_id": "..." }`.
The server validates all filters and the default reference before atomically
saving the workspace and its default filters in `services_view`, preserving all
other profile settings. With no saved default, a fresh visit shows all accessible services, including
auto-connected entries. Deleting the default clears the default reference without changing the
current draft filters.

The Saved views menu creates named views, restores their filters, updates the
selected view with current filters, chooses or removes a default with its star,
and confirms deletion. Saving a new view does not change the default. Existing
single defaults appear as “My default” and are carried into the workspace on the
first named-view save. Views store filters only; card expansion and grid/table
layout retain their existing behavior. Servers without `service_views` keep
restoration available but disable named-view writes.

## System Components

```mermaid
graph TB
    subgraph "User Tools"
        CLI["nyxid CLI<br/>Login, manage services,<br/>API keys, proxy requests"]
        WEB["AI Services Page<br/>/keys<br/>2 tabs: External Services + API Keys"]
        AI["AI Agent<br/>Uses nyxid CLI via<br/>playbook/skills"]
    end

    subgraph "NyxID Backend"
        API["REST API<br/>/api/v1/*"]
        PROXY["Proxy Engine<br/>/proxy/s/{slug}/*"]
        CATALOG["Service Catalog<br/>Default-seeded + custom"]
        AUTH["Auth + JWT<br/>SSO, MFA, Sessions"]
    end

    subgraph "User Data (4 collections)"
        UE["UserEndpoint<br/>Target URLs"]
        UAK["UserApiKey<br/>Credentials"]
        US["UserService<br/>Routing Config"]
        ASB["AgentServiceBinding<br/>Per-agent credential overrides"]
    end

    subgraph "Node Infrastructure"
        NODE_CLI["nyxid node subcommand<br/>Register, credentials,<br/>OAuth, SSH"]
        NODE["Node Agent<br/>WebSocket connection<br/>Local credential store"]
        TARGET["Target Service<br/>API endpoint or<br/>SSH server"]
    end

    CLI --> API
    WEB --> API
    AI --> CLI

    API --> UE & UAK & US
    API --> CATALOG
    API --> AUTH

    PROXY --> US
    US --> UE
    US --> UAK

    PROXY -->|"Direct"| TARGET
    PROXY -->|"Via Node"| NODE
    NODE --> TARGET

    NODE_CLI --> NODE

    ASB --> US
    ASB --> UAK
```

## Service-Pool Routing Boundary

A `ServicePool` owns a stable slug and a set of concrete `UserService` members.
Priority ingress captures the pool revision, plans eligible candidates without
materializing credentials, and uses the exact selected member for authorization,
approval, dispatch and per-attempt billing. Round-robin and weighted strategies
retain single-member selection. See [Service pools](SERVICE_POOLS.md) and the
[architecture proof](SERVICE_POOL_ROUTING_PROOF.md).

Node routing selects transport below that concrete member. Node failover does
not replace pool selection, change connection ownership, or combine billing
accounts. The card presents these saved pool policies without changing the normal
resolution behavior of individual connection slugs.

## Data Model Relationships

```mermaid
erDiagram
    ServiceCatalog ||--o{ UserEndpoint : "defaults from"
    ServiceCatalog ||--o{ UserService : "catalog_service_id"

    UserEndpoint ||--o{ UserService : "endpoint_id"
    UserApiKey ||--o{ UserService : "api_key_id"

    ApiKey ||--o{ UserService : "scope controls access"

    UserService {
        string id PK
        string user_id
        string slug "auto-generated"
        string endpoint_id FK
        string api_key_id FK
        string auth_method "bearer, header, query, etc"
        string auth_key_name "Authorization, X-API-Key, etc"
        string node_id FK "optional: route via node"
        string service_type "http or ssh"
        string catalog_service_id FK "optional: from catalog"
        bool is_active
    }

    UserEndpoint {
        string id PK
        string user_id
        string url "target URL (may be empty on NyxID when the node stores it locally)"
        string label
        string catalog_service_id FK "optional"
    }

    UserApiKey {
        string id PK
        string user_id
        string credential_type "api_key, oauth2, bearer, node_managed, ssh_certificate"
        bytes credential_encrypted "optional if node-managed"
        string status "active, expired, revoked, pending_auth"
    }

    ApiKey {
        string id PK
        string user_id
        string name
        string scopes "proxy read write"
        bool allow_all_services
        bool allow_auto_connected_services
        bool allow_all_nodes
        string allowed_service_ids "UserService IDs"
        string allowed_node_ids "Node IDs"
        int rate_limit_per_second "optional per-agent"
        int rate_limit_burst "optional per-agent"
        string platform "claude-code, codex, etc"
    }

    AgentServiceBinding {
        string id PK
        string api_key_id FK
        string user_id
        string user_service_id FK
        string user_api_key_id FK
        datetime created_at
        datetime updated_at
    }
    ApiKey ||--o{ AgentServiceBinding : "has bindings"
    UserService ||--o{ AgentServiceBinding : "bound to"
    UserApiKey ||--o{ AgentServiceBinding : "overrides with"

    ServiceCatalog {
        string slug PK
        string name "OpenAI, Anthropic, etc"
        string base_url "default endpoint"
        string service_type "http or ssh"
        string provider_type "api_key, oauth2, device_code"
        string auth_method "default auth method"
    }
```

## Service Lifecycle: Disable vs Delete

There are exactly **two** lifecycle actions on a connection, and they are
exposed under exactly two names on every surface. Use these words — the UI
previously carried four (`Deactivate`/`Activate`/`Pause` and `Revoke`/`Delete`)
for these two actions, which made them read as more than two things.

| | Verb | Reversible | Effect |
|---|---|---|---|
| Pause | **Disable** / **Enable** | Yes | `UserService.is_active = false`. Nothing else is touched. |
| Remove | **Delete** | No | Hard-deletes `UserApiKey` + `UserEndpoint`, cleans agent bindings and org role scopes, optionally revokes upstream. |

Both make the service unusable: the proxy, MCP catalog, discovery and scope
checks all resolve through active-only queries, so a disabled service 404s
exactly like a deleted one.

Naming note: `revoked` is a **credential status** (`UserApiKey.status`) that a
card can render *while the service is otherwise fine*. Keep it out of button
labels for the delete action or the two meanings collide.

### `DELETE /user-services/{id}` is a misnamed disable

Despite the verb it calls `deactivate_user_service`: it sets `is_active = false`
and cleans agent bindings and org role scopes, but **keeps the credential and
endpoint**. Nothing in the product calls it — not the frontend, CLI, mobile or
SDK — and it is reachable only by direct API use.

Before disabled services were listed, this endpoint looked like a delete: the
row vanished while its credential stayed stored. It now correctly shows up as
`Disabled`. Prefer `PUT /user-services/{id} {is_active: false}` to disable and
`DELETE /keys/{id}` to actually delete.

### Delete leaves a tombstone

`Delete` soft-deletes the `UserService` row (`is_active = false`) and hard-deletes
the credential and endpoint. The credential stays when another active service
of the same owner uses it. The tombstone is invisible everywhere, including
the management listing, because `list_keys` drops any row whose endpoint is
missing.

[Personal connection transfer](ADMIN_OWNERSHIP_TRANSFERS.md#connections)
uses the same tombstone and removes both dedicated backing rows. Acceptance
creates a new destination bundle through the [history writer](SERVICE_HISTORY.md#capture-and-ordering).
The accepting person starts its history. NyxID records the source deletion
as a system operation. The original UUID, change journal
and execution references remain scoped to the sender.

### Two listings, deliberately different

| Function | Includes disabled? | Used by |
|---|---|---|
| `list_user_services_with_sources` | No | proxy discovery, MCP catalog, OAuth resource indicators, API-key scope, assistant readiness |
| `list_user_services_with_sources_including_disabled` | **Yes** | `unified_key_service::list_keys` → `GET /keys` **only** |

A disabled service must stay in the management listing or the pause is
unreversible in the product — it would vanish from the screen carrying the
Enable control. It must stay out of every other listing or a disabled service
becomes reachable by an agent.

**Never** point a credential-resolving or catalog path at the
`_including_disabled` variant.

### Resolution asymmetry (do not "fix" this)

`find_user_service_for_actor` (`handlers/keys.rs`, the `/keys/{id_or_slug}`
resolver) matches a **disabled row by UUID but not by slug**:

- **UUID → resolves.** `/keys/{id}` is the management path that hosts Enable.
- **Slug → does not.** Slugs are unique only among *active* rows (the
  `user_services` unique index is partial on `is_active: true`), so a disabled
  slug match is ambiguous — and slug is the shape the proxy uses.

This asymmetry has been removed once before, by `c63ab733`, on the reasoning
that the UUID path was the odd one out. The paths it compared against were
already closed, which is precisely why this one was load-bearing: it was the
last route to the Enable control, so closing it made Disable a one-way door for
five months. `get_key_resolves_disabled_service_by_uuid_but_not_by_slug` asserts
both halves.

### Authentication classes

General API keys can GET `/keys`, `/keys/{id_or_slug}`, `/keys/{id_or_slug}/authorization`,
`/user-services`, `/endpoints`, `/endpoints/{id}/authorization`,
`/endpoints/{id}/openapi-endpoints`, `/api-keys/external`, and
`/api-keys/external/{id}/authorization` under `/api/v1`, without an extra scope.
API-key reads never auto-provision or reconcile services and never lazily reconcile
pending OAuth placeholders. Sessions, access JWTs, and delegated `account:read`
tokens retain their existing behavior, including provisioning and reconciliation.

Service lists omit `source=auto_provision` rows without an active catalog
service. This applies to `/user-services`, read-only `/keys` inventory, proxy
discovery and MCP connection lists. The check uses the current catalog and
leaves stored rows for ordinary reconciliation. Explicit bindings, including
connections using a person's own credentials, keep their existing visibility.

Restricted keys see only their effective `UserService` allowlist, including the
existing auto-connected expansion. Endpoint and external-credential reads require
a backing allowed service. Resolvable out-of-allowlist details return 403
`ApiKeyScopeForbidden`; missing resources retain their normal 404 behavior.
Personal keys list personal and org-shared services through active Member/Admin
memberships and effective role scopes; Viewer-only org services are excluded for
API keys. Org-owned keys act as the org and list its own rows with the existing
`credential_source.type: "personal"` tag because the actor is the owner.
`/endpoints?org_id=` still requires Direct or org-admin access.
The endpoint and external-credential lists retain their existing owner selection:
`/endpoints` defaults to the actor's own endpoints, and `/api-keys/external` lists
the actor's own credentials. Org-shared service discovery uses `/keys` and
`/user-services`; backing-resource detail reads enforce membership ACLs and key scope.

All inventory writes and the entire NyxID `/api-keys` management router remain
human-only for API keys. Relay and scheduled-invocation tokens remain denied on inventory reads; delegated read parity is unchanged. CatalogEditor service accounts with platform-admin-saved `catalog:skills:read` scopes use matching token/live scopes for `/keys` catalog metadata across all existing and future services. Existing role-based editors retain their legacy checks until an explicit admin scope save. Responses use catalog UUIDs and `resource_type: "catalog_service"`, without private connection access or per-resource grants. General and legacy Curation service accounts have separate grant-filtered `GET /keys` and exact-UUID `GET /keys/{id}` metadata projections, requiring `user-services:read`, a live admin-issued key read grant, and current owner access. They perform no credential resolution or reconciliation; other inventory routes remain denied. See `SERVICE_ACCOUNTS.md` → Connection metadata reads.

### API contract for consumers

`GET /keys` returns disabled services, subject to API-key allowlist filtering.
**Anything consuming it must read
`is_active`** rather than assuming every row is usable — including when
rendering status, since `status` is the *credential's* status and stays healthy
(`active`) while the service is disabled. The CLI centralises this in
`commands::service::display_status`; the frontend renders a `Disabled` badge in
the card, table and chat-plugin surfaces.

Both `GET /keys` and `GET /keys/{id}` keep a service visible when its stored
`api_key_id` no longer resolves. Such rows return `credential_missing: true`;
consumers must present that separately from `credential_type: "none"`, which is
also the healthy representation for a service that requires no credential.
The degraded row may be reconnected or deleted, but it cannot be enabled until
a replacement credential has been attached.

Auto-connected rows (`auto_connected: true`) are platform managed. Their
`endpoint_url` is omitted from both key-list and key-detail responses; clients
must render a neutral platform-managed label rather than treating the missing
field as an unknown or empty user endpoint. `GET /endpoints` follows the same
contract by returning `auto_connected: true` and omitting `url`. The stored
`UserEndpoint.url` remains intact for proxy routing and MCP configuration, and
user-facing endpoint or service mutation routes reject changes to these rows.

Because a disabled row keeps its slug while a new active service may reuse it,
this listing can contain two rows with the same slug. Consumers that resolve by
slug should prefer the active row.

Automatic catalog provisioning checks active rows and user-disabled rows whose
endpoint still exists, for both personal and org owners. Disabled connections
continue to block provisioning, preserving the user's choice and allowing Enable
on the original slug. A deleted tombstone (inactive non-auto row with its endpoint
gone) does not block a fresh automatic connection; the active-only slug lookup and
partial `(user_id, slug)` index let it reuse the catalog slug. We retain non-auto
tombstones rather than reviving deleted endpoints or changing a user's binding.
Inactive automatic rows are reconciled away to release their unique
`(source, source_id)` before recreation.

### Automatic no-auth connections and optional providers

For services with an explicit `platform_key`, see
[personal and org provisioning](PLATFORM_KEYS_AND_INFERENCE.md#personal-and-org-provisioning).
Otherwise, when a listing is allowed to provision, active HTTP catalog services with
`auth_method = "none"`, no required user credential, and category `connection`
or `internal` may auto-connect under the existing visibility and consent rules.
Optional `ServiceProviderRequirement` (SPR) rows do not block these connections;
any required SPR does. Repeated listing and adding optional SPRs preserve an
eligible automatic `UserService` and `UserEndpoint`, including their IDs.

Making an SPR required immediately makes the held automatic route ineligible
at execution. The next provisioning/reconciliation pass removes its automatic
row and orphan endpoint without recreating them. Making it optional again can
provision a new pair of IDs. Missing or malformed requirement policy fails closed.
The implicit legacy public/internal master-credential fallback still blocks on
**any** SPR; explicit catalog `platform_key` eligibility and grants are unchanged.

REST, MCP, both LLM gateway routes, and utility inference share a narrow optional
inheritance path for automatic, no-auth, credentialless connections. It verifies
the persisted row and binds its authorized effective owner, catalog, endpoint,
and resolved destination before selecting that owner's legacy `UserProviderToken`.
An absent token permits execution without its optional injection. It never picks
an arbitrary modern `UserApiKey` by provider or uses the billing payer as owner.
Explicit credentials, manual connections, node-managed or platform-bound routes,
and explicit multi-account connection/target selection keep their existing paths.

Catalog-owned automatic endpoints follow catalog URL changes without changing
connection or endpoint IDs. With no SPRs, no provider token is inherited even if
the owner has one. Optional inheritance keeps its stricter destination fence:
until the stored endpoint has been reconciled to the live catalog, it refuses
before materializing tokens. After repair, the owner's legacy token may reach the
new admin-configured catalog destination under the existing optional SPR policy.
A held target for the old host remains refused, including after repair. Manual,
custom, gateway-URL and node-routed destinations retain their existing rules.

### Image consent on an existing X connection

An active personal X OAuth connection must already have all three text
permissions (`tweet.read`, `users.read`, `tweet.write`). Only when these are
recorded and neither `media` nor `media.write` is granted does the card show
**This connection cannot send images yet** and **Allow images**. Use ordinary
reconnect for missing or unknown text grants. Provider defaults stay unchanged.
Agent sign-in, reauthorization cards, connection handover, scope pickers and
platform entry reviews treat `media` and `media.write` as equivalent for X.
All other recorded grants match exactly as whitespace-separated scopes.

The [OAuth launch](API.md#get-apiv1providersprovider_idconnectoauth) uses PKCE
and an explicit `allow_images=true` flag. Ordinary reconnects keep their existing
behavior. The server limits image consent to ten starts per person per hour
across servers. It preserves every existing grant, including `offline.access`,
and adds only `media` once. It binds the attempt to the owner, service, key,
credential revision, provider and OAuth app. Only the latest image attempt can
replace the credential. Its versioned nonce cannot match an older callback
writer's bare nonce. A successful swap invalidates older authorization requests
for the same key in the same transaction. An ordinary reconnect that finishes
first invalidates the pending image attempt by changing the key revision.

The server refreshes expired access before checking the account. For legacy
connections it uses the current shared token and updates all eligible copies
as the proxy does. If the grant has ended, the owner must reconnect normally.
The server calls `GET /2/users/me` at most once before redirect and
once after token exchange. Both responses must identify the same account by
`data.id`. Missing or partial grants, account mismatch, denial and stale
callbacks leave the working tokens and grants intact. Success updates only the
selected key. A legacy key gains its staged connection ID at that write.
Splitting a key from a shared grant requires a fresh refresh token from X.
If it is missing, the owner can retry and both keys keep using the shared
grant. A key with its own refresh token can keep it when X omits one.
Sibling keys keep their existing permissions.

After a manual launch, the dialog immediately offers **Start again** in case
the provider window closes without a result. The credential version increases
on success, so the dialog links to **Approvals** to grant agents permanent
permissions again when they next request access.

### Legacy provider credentials

REST proxy and MCP requests can trigger lazy OAuth refresh when a legacy
key has no access token or expires within five minutes. Refresh updates each
eligible key for the effective owner and provider in its own transaction.
Refresh, reauthorization and provider API key replacement preserve each key's
original `source` and `source_id`, including missing IDs. They skip revoked,
failed, node-managed and independent multi-connection keys.

For a required delegated provider, REST proxy, MCP and both LLM gateway routes
preserve the [reason a connection check failed](chat/08-nyxagent-engine.md#service-tool-outcomes).
The public message names the required provider using `ProviderConfig.name`
with control characters removed, whitespace trimmed and at most 80 Unicode
characters. A missing or blank name leaves the message generic. A managed APEX
credential that requires a new sign-in counts as an ended connection.

Required OAuth refresh classifies a refusal by status and the closed OAuth
error codes. It never interprets provider prose.

- HTTP 408, 429 and server errors are temporary even if the body says
  `invalid_grant`. Transport failures and the OAuth codes
  `temporarily_unavailable` and `server_error` are temporary too.
- On other 4xx responses, `invalid_grant` ends the connection. HTTP 400, 401
  and 403 also end it when the body is a JSON object without an OAuth error
  code. A terminal transition marks the grant and its eligible linked keys
  `refresh_failed` and triggers the existing expiry notification once.
- Client and request errors, unfamiliar codes, HTML, empty bodies, malformed
  JSON and non-object JSON leave the reason unknown on other client refusals.
  Temporary and unknown failures keep the grant available for retry. A
  temporary failure during proactive refresh can still use a live access
  token. An expired token cannot substitute for a failed refresh.

Optional providers and node injection keep their existing fallback behavior.

An explicit provider-token copy reuses only the destination owner's
`user_created` key under the live source and owner fences. The unique
`(source, source_id)` index covers all owners and statuses for string IDs.
The token owner's copy normally uses the token ID. Copies for other owners
use `{token_id}:{destination_owner_id}`. Both forms qualify for reuse by the
destination owner, regardless of status. Reuse never reactivates a revoked
key. Hard deletion frees the identity for a new copy of a still-authorized token.

A collision on this index triggers one fresh transaction. It repeats the
fences and the lookup, then uses the destination-specific ID if an older
copy elsewhere holds the token ID. A second collision returns a conflict.

### Known gaps

1. Creating a service on a disabled row's slug is accepted, then re-enabling the
   old row fails with a raw `E11000` surfaced as a 500. Should be a clean 409 at
   create time.
2. A deleted tombstone can be flipped back to `is_active = true` via
   `PUT /user-services/{id}`, which does not check for the hard-deleted endpoint
   and credential. The result is a zombie: listed in `/user-services`, absent
   from `/keys`, 500 at the proxy.

## Proxy Request Flow

In HTTP and WebSocket paths, propagate the caller's User-Agent unless
`UserService.custom_user_agent` or `DownstreamService.custom_user_agent`
sets the service override. When neither the caller nor the service supplies a
User-Agent, use `NyxID-Proxy/{version}`.
Drop a configured legacy identity header named `User-Agent` so it cannot
override that precedence.

```mermaid
sequenceDiagram
    participant User as User / AI Agent
    participant CLI as nyxid CLI
    participant API as NyxID API
    participant Approval as Approval Check
    participant US as UserService
    participant UE as UserEndpoint
    participant UAK as UserApiKey
    participant Node as Node Agent
    participant Target as Target Service

    User->>CLI: nyxid proxy request openai /chat/completions -d '{...}'
    CLI->>API: POST /proxy/s/openai/chat/completions<br/>Authorization: Bearer {access_token}

    API->>US: Find UserService by slug + user_id
    US-->>API: endpoint_id, api_key_id, auth_method, node_id

    API->>Approval: Check approval requirement + mode
    alt Approval required (per_request mode, default)
        Approval-->>API: Build action_description, create request, notify user
        API-->>CLI: 403 approval_required (request_id, action_description)
        Note over User: User approves via mobile/Telegram
        User->>CLI: (retry after approval)
        CLI->>API: (retry request)
    else Approval required (grant mode)
        Approval-->>API: Check for existing grant
        Note over Approval: If no grant, create request + notify
    else No approval required
        Note over Approval: Pass through
    end

    alt Direct Routing (no node_id)
        API->>UE: Get endpoint URL
        API->>UAK: Decrypt credential
        API->>Target: Forward request with credential injected
        Target-->>API: Response
    else Via Node (node_id set)
        API->>Node: Send proxy request via WebSocket
        Note over Node: Node resolves URL + credential locally
        Node->>Target: Forward request
        Target-->>Node: Response
        Node-->>API: Forward response
    end

    API-->>CLI: Response
    CLI-->>User: Display result
```

## Two Routing Modes

```mermaid
graph LR
    subgraph "Direct Routing"
        D_USER["User"] -->|"credential on NyxID"| D_NYXID["NyxID Backend"]
        D_NYXID -->|"injects credential"| D_TARGET["Target API"]
    end

    subgraph "Node Routing"
        N_USER["User"] -->|"no credential on NyxID"| N_NYXID["NyxID Backend"]
        N_NYXID -->|"WebSocket"| N_NODE["Node Agent"]
        N_NODE -->|"injects credential locally"| N_TARGET["Target API"]
    end
```

| Aspect | Direct | Via Node |
|--------|--------|----------|
| Credential stored on | NyxID backend (encrypted) | Node agent (local, encrypted) |
| Endpoint URL | NyxID (UserEndpoint) | Node agent (local config) |
| OAuth refresh | NyxID backend | Node agent locally |
| Use case | Cloud services, simple setup | Self-hosted, privacy-sensitive |

## CLI Tools

```mermaid
graph TB
    subgraph "nyxid CLI (user operations)"
        LOGIN["nyxid login<br/>device-code (default) / --callback / --password"]
        CATALOG["nyxid catalog list/show<br/>Browse services"]
        SERVICE["nyxid service add/list/show/delete<br/>Manage AI services"]
        APIKEY["nyxid api-key create/list/rotate/delete<br/>Manage API keys with scope"]
        PROXY["nyxid proxy request/discover<br/>Make proxy requests"]
        SSH_CMD["nyxid ssh exec/terminal/issue-cert<br/>SSH operations"]
        MCP["nyxid mcp config<br/>Generate AI tool configs"]
        NODE_CMD["nyxid node list/show/register-token<br/>Manage nodes"]
        OPENCLAW["nyxid openclaw setup<br/>OpenClaw integration"]
    end

    subgraph "nyxid node subcommand (node agent)"
        REGISTER["nyxid node register<br/>Register with NyxID"]
        START["nyxid node start<br/>Start WS connection"]
        SETUP["nyxid node credentials setup<br/>Catalog-guided local setup"]
        CREDS["nyxid node credentials add<br/>Add API key credentials"]
        OAUTH_NODE["nyxid node credentials add-oauth<br/>Local OAuth flow"]
        OC_NODE["nyxid node openclaw connect<br/>OpenClaw via node"]
    end

    LOGIN --> SERVICE
    CATALOG --> SERVICE
    SERVICE --> PROXY
    NODE_CMD -.->|"register-token"| REGISTER
    REGISTER --> START
    START --> SETUP & CREDS & OAUTH_NODE & OC_NODE
```

## API Key Scoping

```mermaid
graph TB
    AK["API Key<br/>nyxid_abc123..."]

    AK -->|"allow_all_services: true"| ALL["Can access ALL services"]
    AK -->|"allow_all_services: false"| SCOPED["Restricted to specific services"]

    SCOPED -->|"allow_auto_connected_services: true"| PLATFORM["Active same-owner auto-connected services<br/>including future additions"]
    SCOPED --> S1["UserService: llm-openai"]
    SCOPED --> S2["UserService: api-github"]
    SCOPED -.-x S3["UserService: llm-anthropic (blocked)"]

    AK -->|"allow_all_nodes: true"| ALL_N["Can route via ALL nodes"]
    AK -->|"allow_all_nodes: false"| SCOPED_N["Restricted to specific nodes"]

    style S3 fill:#f66,stroke:#333,stroke-dasharray: 5
```

For a restricted key, `allowed_service_ids` stores explicit selections.
`allow_auto_connected_services` (default false) adds the IDs of active
`UserService` rows with the same owner and `source = "auto_provision"` whenever
NyxID constructs its auth scope. This union is evaluated on each key
request, so reconciliation can replace row UUIDs and new platform services can
appear without rewriting the key. No provisioning runs on the authentication
path. `allow_all_services` takes precedence, while both flags may be stored.

Service pickers show platform rows separately and offer both individual
selection and an “Allow all auto-connected platform services (includes ones
added later)” control. Turning that control off restores the explicit choices.
Org keys only see their own rows; personal platform services cannot cross the
owner boundary. API responses badge explicit selections with
`allowed_services[].auto_connected`. Scope plans expose the durable flag and
annotate their current service preview, while preserving the historical digest
for false/absent flags.

## Adding a Service: User Flows

Agent Keys can request a [hosted custom HTTP connection](API.md#third-party-connector-integration). Only a human can approve provisioning. The key's existing service permissions apply.

```mermaid
flowchart TD
    START["User wants to add an AI service"]

    START --> HOW{"How?"}
    HOW -->|"CLI"| CLI_ADD["nyxid service add llm-openai"]
    HOW -->|"Web UI"| UI_ADD["AI Services page > + Add Service"]
    HOW -->|"AI Agent"| AI_ADD["Paste prompt into AI assistant"]

    CLI_ADD --> ROUTE{"Routing?"}
    UI_ADD --> ROUTE
    AI_ADD -->|"AI runs CLI"| CLI_ADD

    ROUTE -->|"Direct"| DIRECT["Enter credential<br/>(API key, OAuth, device code)"]
    ROUTE -->|"Via Node"| NODE["Select node<br/>Configure on node agent"]

    DIRECT --> DONE["Service created<br/>Ready to proxy"]
    NODE --> NODE_SETUP["Run on node:<br/>nyxid node credentials setup --service <slug><br/>or use add/add-oauth for manual setup"]
    NODE_SETUP --> DONE

    style DONE fill:#4f8,stroke:#333
```

## Agent Isolation Data Flow

When a proxy request arrives with an agent-scoped API key (`nyxid_ag_` prefix):

1. **Auth middleware** (`mw/auth.rs`) resolves the API key, extracts `api_key_id` and `api_key_name` into `AuthUser`
2. **Per-agent rate limiter** (`mw/rate_limit.rs`) checks per-agent rate limits from `ApiKey.rate_limit_per_second` / `rate_limit_burst` if configured, using a separate bucket per `api_key_id`
3. **Proxy handler** (`handlers/proxy.rs`) passes `AuthUser` to credential resolution
4. **Credential resolution** checks `agent_service_bindings` for a binding matching `(api_key_id, user_service_id)`
5. **If binding exists**: Uses the override `user_api_key_id` instead of the service's default credential
6. **If no binding**: Falls back to the service's default `api_key_id`
7. **Response header**: `X-NyxID-Agent-Id` is returned on proxy responses when the request was made with an API key
8. **Audit logging** includes `api_key_id` and `api_key_name` in event data for per-agent attribution

```mermaid
sequenceDiagram
    participant Agent as AI Agent
    participant API as NyxID API
    participant RL as Rate Limiter
    participant US as UserService
    participant ASB as AgentServiceBinding
    participant UAK as UserApiKey
    participant Target as Target Service

    Agent->>API: POST /proxy/s/llm-openai/chat/completions<br/>X-API-Key: nyxid_ag_...
    API->>API: AuthUser { api_key_id, api_key_name, rate_limit_* }
    API->>RL: Check per-agent rate limit
    RL-->>API: Allowed
    API->>US: Find UserService by slug + user_id
    API->>ASB: Lookup (api_key_id, user_service_id)
    alt Binding found
        ASB-->>API: Override user_api_key_id
        API->>UAK: Decrypt override credential
    else No binding
        API->>UAK: Decrypt default credential
    end
    API->>Target: Forward request with credential
    Target-->>API: Response
    API->>API: Audit log { api_key_id, api_key_name }
    API-->>Agent: Response + X-NyxID-Agent-Id header
```

## Platform credential binding (0.20)

`UserService.credential_binding` is optional (`platform` or `user`). Absent keeps
legacy resolution: no `api_key_id` plus `source=auto_provision` selects the historical
platform path; other rows use the user path. Catalog `platform_key` grants are live,
owner-scoped, and independent of catalog provider linkage. Person UUIDs grant that
person; org UUIDs grant proxy-capable active members and org-owned connections.
For stored platform keys, public grants auto-connect active people in their personal section only. Restricted
grants auto-connect directly allowlisted people and org owners reached through active
`can_proxy()` memberships. Reconciliation and the idempotent startup sweep remove
public-audience org automatic rows and orphan endpoints. Explicit org platform
bindings retain public execution access. Explicit connections remain manageable
after revocation but cannot execute.

`POST /keys {service_slug, label, use_platform_key:true}` creates a server-held
connection without credential, OAuth, destination override or node inputs.
`PUT /keys/{id} {use_platform_key:true}` switches an existing row after live ACL
validation. `false` requires a fresh credential or the existing OAuth-provider flow.
The previous personal key row is retained when switching to platform. Disable/Enable
and Delete keep their existing meanings. Platform-bound connections use the live
catalog URL/auth, never a user-controlled destination or credential node. Normal
routing edits require switching back to BYOK.

`GET /keys` adds `credential_binding`, `platform_key_available`,
`platform_key_pricing`, and `byok_pricing`. Agent keys with
`allow_auto_connected_services` include active same-owner platform-bound rows in
their effective service union, including explicit selections. Grants do not override
normal org membership, operation policy or delegated execution checks. See
[the design](PLATFORM_KEYS_AND_INFERENCE.md) for complete pricing and upgrade rules.

### Credential replacement and admin catalog editing

Admin catalog `PUT /services/{catalog-id}` accepts a write-only master `credential`
through envelope encryption and metadata-only auditing; it never returns credential
bytes or lengths. Absent legacy public master configurations display as “enabled,
public (implicit)”. See [credential replacement and audit](PLATFORM_KEYS_AND_INFERENCE.md#credential-replacement-and-audit).

### Editing platform connections

Explicit platform connections allow label, admin-only visibility, recommended skills,
User-Agent and default-header edits, plus Disable/Enable. Endpoint/auth/node/identity/
delegation settings require switching to a user key; automatic rows stay managed.

### Node transport hardening

Platform master credentials, including legacy internal master rows, always use server
transport. Existing owner-node bindings for those rows are ignored as intentional
hardening; nodes inject their own credentials only.

### Org provisioning and reconciliation

Human and delegated key listing, Agent Key login delivery (login options), and device-code
approval/onboarding for the acting person's own account invoke shared provisioning,
which may idempotently create org-owned auto-connected rows only through that
person's own active Member/Admin memberships with `can_proxy()` and explicit
platform-key grants. The 0.19.0 guarantee remains: org-targeted device
approval/onboarding resolves existing org services and never provisions rows for
the target org as a side effect of targeting. Org views identify
them as auto-connected. Removing the org grant immediately blocks execution and the
next owner reconciliation removes automatic rows and orphan endpoints. This side
effect is limited to explicit platform configurations; inherited legacy no-auth
provisioning remains personal-only. JWT/API-key authentication itself never provisions rows.

Key listing shares one membership and active-owner grant snapshot across org row
loading and availability rendering. Human and delegated callers also reuse it for
personal/org provisioning and stale-row reconciliation; API-key reads skip both.
Provider eligibility is batch-loaded once for the request. Catalog, MCP and LLM
listings likewise reuse grants and provider rows rather than issuing ACL queries per
service. These snapshots last for one request only; the next request rechecks live
membership, owner activity, provider eligibility and catalog configuration.

## Aurinko account credentials

`api-aurinko` is a normal owner-scoped catalog connection backed by an encrypted account bearer credential. Existing active-service, agent-binding, scope, and approval rules apply. The AI Services UI and CLI support account-token entry and the authenticated `/v1/account` probe. The email channel bot stores its own encrypted account token plus the separate application signing secret; credential rotation and deletion are independent across these surfaces. Managed OAuth is not exposed because official Aurinko contracts do not document the PKCE support required by NyxID. See [Aurinko integration](./AURINKO_INTEGRATION.md) for the documented contracts and decision.

## Service authorship and history

Service cards and tables include authorized creator/latest-editor summaries. Instance detail pages, including platform-managed instances, have a History tab. Deleted UUID histories remain discoverable from Services → Deleted service history under current personal-owner/org-membership/resource-scope checks. The transactional journal covers service, endpoint and credential writers; ordinary timestamps, usage and routine refresh do not count as configuration edits. See [SERVICE_HISTORY.md](SERVICE_HISTORY.md) for capture, safe values, writer inventory, audit publication and required MongoDB replica-set migration.

### Connection comparison and configuration visibility

The grid starts with one collapsed card per catalog service. Expanding a card keeps
its connection table inside the parent, replaces the fixed-height summary with a
compact header, and animates the card and neighboring grid positions using native
view transitions where supported. Reduced-motion users receive immediate updates.
The standalone table and service overview use the same comparison component.

Rows combine connection name/slug/type, ownership/avatar/role, service and credential
state, configuration summary, and latest recorded change. Row disclosure exposes
additional metadata without nested connection cards. History has a separate action
for every visible connection; it is not conditional on a recorded creator.

`GET /keys` and `GET /keys/{id}` include an additive `can_edit_configuration` flag:
true for personal owners and scoped org admins, false for auto-connected rows and
org members/viewers. It only gates editing affordances in the new comparison UI.
Responses keep their existing fields for every reader, so API clients and the CLI
(for example `nyxid ssh terminal` default principals and `nyxid service show`) are
unchanged; `/user-services` and endpoint discovery keep their existing contracts.
The full connection detail page keeps its existing read-only view for org members.

History access is unchanged: personal owners and scoped org admins can read it under
the checks in [SERVICE_HISTORY.md](SERVICE_HISTORY.md). Other readers who open a
row's History see the existing "unavailable" message. Last editor and
credential-preparation time are never labeled last caller or successful upstream
execution.

### Billing and caller information inside service cards

Collapsed cards show credential sources, the latest recorded request, and a billing
summary for their active connections. The expanded comparison table exposes
**Owner / credential**, **Access & requests**, and **Billing & usage** alongside identity,
state, and configuration. Each connection can open one inline panel: permitted
agent keys and credential overrides, its latest three recorded requests, or payer
and rates. Users do not need to open an individual connection page to inspect
these fields. Billing's **For** selector previews the viewer or a managed agent
key, including an applicable credential override.

`GET /api/v1/service-insights?ids=<comma-separated-UUIDs>` returns up to 100 exact
connection projections; optional `api_key_id` selects a managed agent's billing
context. It deliberately lives outside `/keys/{id_or_slug}` so no user slug is
reserved. Sessions, access tokens, and delegated account reads use existing live
owner/membership/resource checks. API keys, service accounts, and relay tokens
cannot enumerate the management projection. Responses are private and not cached
by HTTP intermediaries; a failed frontend refresh drops privileged summaries.

Billing is a read-only explanation built from the execution owner resolver,
credential class, rollout flags, and pricing configuration. A NyxID credential
does not imply NyxID pays: the resolved account is displayed separately. Synced
rates retain exact decimal values. Unknown legacy prices remain conditional;
missing data is never represented as free. Provider charges may be separate, and
the preview is not a settled debit or proof that a provider credential works.
Inspecting the page does not decrypt credentials, reserve credits, or call providers.

On servers without the insights route (404/405/501 only), the frontend reads the
existing managed-key inventories, binding metadata and catalog credential prices.
This compatibility projection is labelled **configured scope** and **expected
payer**, with a credential → payer → charges flow inside the connection row.
It does not assert live execution permission, credential health, a resolved payer,
or an effective price; synchronization status accompanies configured prices.
Restricted/network errors do not fall back. Incomplete inventories and unknown
overrides remain explicit, and exact caller history remains unavailable rather
than appearing as zero requests. Agent-specific billing remains on the new
server resolver; the compatibility view only describes the connection default.

Agent access describes current scope grants, not use. Members see their own key
inventory and requests; scoped organization admins can also inspect organization
keys and permitted connection activity. Other members' private keys are excluded.
Request counts and the latest three events cover 30 days, with the privacy filter
applied before aggregation. Requests use verified auth identities; an agent's
platform label or the service's provisioning application cannot establish which
application executed a request.

Cards keep separate **Billing**, **Last used**, and **Agent keys** summaries in
both collapsed and expanded states. Billing includes the NyxID payer, rate summary
and separate provider-charge disclosure. Last used includes the exact connection
slug, recorded personal/organization/platform layer, caller/application and time.
Its source comes from the audit event's credential class and owner under current
visibility checks, never today's credential binding or a shared credential's
`last_used_at`. Denied admission and unknown dispatch do not count as recorded use;
they remain in request history. Missing source evidence stays unrecorded. Historical
coverage is bounded to 30 days. The latest dispatched request is aggregated
separately from the three recent events, so newer denials cannot hide recorded use.
The compatibility key parser accepts omitted non-expiring expiry and zero binding
count fields, matching the deployed API contract; incomplete inventory never reads
as a definitive zero keys.

The `service_request` event is appended through the existing audit hash chain for
resolved HTTP proxy, node, streaming, WebSocket, LLM, and MCP requests. It records
the exact `user_service_id` and a server-generated execution ID shared with the
billing request, plus verified caller and application identities when available.
Response received and connection opened are distinct from completed streams;
explicit admission denials are recorded as denied, and unclassified early exits
remain unknown. Historical and uninstrumented events keep coverage partial.
Catalog IDs and timestamps are never used to allocate old activity to duplicates.

Raw usage meters also retain the exact connection ID. Charged hourly and daily
rollups retain it in existing cost-partition metadata, preserving established
bucket/replay identities during mixed-version deployment. These metadata additions
do not change pricing, settlement, or the routing policy.

## Agent discovery order

The acting person's flat `service_preferences` document stores connection UUIDs,
version and BSON timestamps. Its position has meaning only within a catalog
service group. Existing grouped cards keep normal display order; an expanded
card or service overview provides inline drag handles, Move up/down, disabled-row
positions and confirmed Reset to default. All group rows remain visible during
editing even if filters change. No global editor replaces the page and editing
does not write saved-view settings. A content-sized summary shows the preference
or honest saved/default/unknown state on one line, with enabled/disabled counts
beneath it. Known preferred names use stronger foreground beside the muted
label. The single primary Reorder discovery CTA sits
beside this discovery summary, below the card's Hide connections toolbar or
below the overview's Connections/History tabs. Editing replaces it with a
readable Discovery order label, one primary Save button and one outline Cancel
button beside the same summary. Explicit gaps keep the summary and controls
together, with natural wrapping and no expanding spacer. This compact row and
its availability status remain sticky and operable while scrolled. Save targets a
dedicated native order form outside the connection table, so unrelated panel
buttons cannot submit the order. Invalid/failed submissions focus and reveal
one error below the sticky cover, including repeated same-error attempts.
The named **Info** button sits beside the preference text in that same shared
section. Its tooltip explains saved discovery order, NyxBot's personal-first
execution enforcement and one-turn connection choice, and enabled accessible
HTTP discovery. The model note explains eligible model routing and the separate
Service Pool strategy. Only applicable short protocol notes are added.
The tooltip is noninteractive, with no links or buttons; Service Pools retain
their existing settings navigation. Normal LLM copy is at most about 85 words.
Implementation details remain in this documentation. No separate help row,
inline explanatory area or extra settings box sits above the table. The tooltip
leaves table geometry unchanged. Hover and keyboard focus open it; mouse/keyboard activation keeps it open,
while touch taps toggle. Escape, blur, outside click/tap and the
second trigger tap dismiss it without saving or discarding. Keyboard focus
stays on the Info button. Failed/loading/404 reads keep a short honest availability
line, Retry when applicable, and known `/keys` pills while disabling entry.
Production404 says “Saving agent order requires the backend update”; it refers
to preference saving and never Service Pools availability. One live state
element announces actual loading/errors even when the preferred connection is
known. Hide connections keeps its existing ChevronRight and retains the
standard ghost hover background/text while expanded, scoped to this control.
Connection labels keep a usable minimum width in normal/editing
headers; readiness wraps below when necessary and order pills remain beneath it. Conflicts preserve the
draft and offer scoped Reload/Overwrite, bound to the original identity.

| Choice | Behavior |
|---|---|
| Present preferred Anthropic alternatives to agents | Refill that catalog group's discovery slots; preference applies within equal search relevance |
| Run a named tool or connection slug | Execute exactly the addressed connection; NyxBot first checks preference, target choice and consent |
| Route/fail over across alternatives | Explicit service pool, addressed by its pool slug; its strategy is unchanged |
| Resolve an implicit LLM provider/model without `pool:` | NyxBot selects the first eligible preferred connection for that provider/model; other clients retain their existing routing |

The card's agent-key count is keys with access, not connections. HTTP rows are alternatives
with different tool-name prefixes. Non-HTTP rows keep saved positions but have
no connected MCP discovery rank or tool prefix. Enabled does not mean verified or executable;
discovery can include an unavailable credential with `executable: false`.
Disabled stored rows show `Saved #p · disabled` and no discovery rank. Restricted callers
see dense ranks over their permitted discovered connections: the owner's REST
Discovery #2 and #4 can become MCP #1 and #2. A disabled Saved #1 is excluded
from those MCP ranks. These technical contracts describe the behavior behind
the concise product help; it does not promise that the model picks a row.

Scoped saves merge only currently authorized IDs of the requested group, preserve
all unrelated/hidden/stale IDs and their order, and append stored visible IDs
omitted by a stale nonempty draft. Reset `[]` removes only authorized IDs in that
group. Capacity is 200 IDs account-wide. Hidden IDs are removed only by the
explicit confirmed human-only hidden DELETE, against the full authorized
inventory; accessible custom singleton IDs and disabled rows are retained.
GET exposes only authorized catalog groups, version and timestamp, with no counts.

Visibility and caller scope precede ranking. Owner, relay and guest discovery
apply the human subject's order after their live filters; org/service-account
subjects normally have no human document. Preference is never consulted for
execution, retries, approvals, authority digests, platform grants, billing, pools,
catalog digests or the implicit gateway in Part A.

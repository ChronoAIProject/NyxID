# Platform models

## Operator quick start

Admin → Platform Models now includes **Provider credentials**. Admins write;
operators can inspect the metadata and current route references. The feature-off
UI is read-only. After fleet readiness, use an admin-only
`inference:platform-models` override to stage configuration before enabling it for
customers. No save, list or replacement probes a real provider.

1. **Credential:** add a Google Cloud service-account JSON file (Vertex AI),
   OpenAI key or Anthropic key. Inputs are masked; stored credentials cannot be
   viewed. JSON is checked locally and with the executor's closed service-account
   parser at save, including RSA validity and standard Google authorities. External
   accounts, credential sources and unknown JSON fields are refused. This checks
   key shape, not whether the provider accepts the key or grants access.
2. **Model + billing identity:** create a disabled draft and leave **Create billing
   identity automatically** checked, or select an existing offering. The UI creates
   the draft, creates the empty offering, then links it with the draft revision.
   If linking fails, retry only that step. If a create response is uncertain, reload
   the inventories before creating again; open the existing draft and select the
   existing identity. An unlinked offering has no credential and is safe to retain.
3. **Routes:** choose the credential by name and kind; configure the private target
   and exact native model. Only `model_route` records appear in this picker.
4. **Access:** allow the intended people, organizations or groups; denies win.
5. **Price:** choose the family’s v2 certified contract. The editor fills its
   version and fixture digest and offers only supported accounting options.
   Review model limits, features and prices; enter a verification link or note and
   check **I verified this model’s limits, features and prices**. Create, publish
   and verify the complete tariff and sync status.
6. **Enable:** activate the model and routes after their readiness checks pass.
7. **Flag:** roll out `inference:platform-models` to the intended customer cohort.

CLI equivalents (human login required; never pass a secret as a command argument):

```sh
nyxid admin models credentials list
chmod 600 /path/to/service-account.json
nyxid admin models credentials add --kind gcp-service-account --name 'Vertex production' --file /path/to/service-account.json
nyxid admin models credentials add --kind openai --name 'OpenAI production' --key-env OPENAI_API_KEY
nyxid admin models credentials add --kind anthropic --name 'Anthropic production' --key-env ANTHROPIC_API_KEY
nyxid admin models credentials rotate CREDENTIAL_ID --file /path/to/replacement.json
nyxid admin models credentials rotate CREDENTIAL_ID --key-env OPENAI_API_KEY
nyxid admin models credentials disable CREDENTIAL_ID
nyxid admin models offering create --name 'Model billing identity'
nyxid admin models create --file model.json
nyxid admin models update MODEL_ID --revision REV --file contract-with-billing-service-id.json
nyxid admin models routes set MODEL_ID --revision REV --file routes.json
nyxid admin models access set MODEL_ID --revision REV --file access.json
nyxid admin models contracts list
nyxid admin models prices create MODEL_ID --revision REV --file tariff.json --contract openai.responses.v2 --attest 'Provider documentation link or verification note'
nyxid admin models prices publish MODEL_ID
nyxid admin models prices verify MODEL_ID
nyxid admin models update MODEL_ID --revision REV --file enabled-contract.json
```

Refresh the model revision between writes. The CLI reads key files in zeroizing
memory and refuses symlinks and group/world-accessible files on Unix. API-key
input uses an environment variable; it is never printed. JSON and table output
are allowlisted metadata only. Rotation reads the current catalog timestamp and
fences replacement inside the existing catalog transaction; stale writes return
409 without automatic replay. Disable refuses while a current enabled route
references the credential, even if its model is disabled. Retired route revisions
do not block it. Concurrent route changes can still make a route unavailable;
execution always rechecks the credential's live enable state.

`GET /api/v1/admin/platform-models/contracts` is read-only admin/operator metadata,
available flag-off and without provider/readiness probes. It derives versions,
fixture digests, transports, required/optional/forbidden flags, allowed cache TTLs
and modality partitions from the same definitions used by execution validation.
It lists `gemini.generate.v2`, `anthropic.messages.v2` and `openai.responses.v2`.
The UI and CLI compose `contract-attested-v1:<public model> <reference>`;
the full source is bounded to 1000 UTF-8 bytes without control characters.

The CLI’s paired `--contract` / `--attest` options fill the contract identity and
required defaults. The manifest still supplies prices, bounds and variant, and
may override supported accounting options. Defaults use aggregate accounting,
all allowed cache-write TTLs, and Gemini tool-input billing; each selected class
needs a price or an explicit-free component. These defaults certify no model
limits or feature claims. Removing TTLs changes the contract and must reflect the
model you verified. Accounting modality partitions are distinct from accepting
image input. Without these options the manifest-only command is unchanged.

Historical v1 revisions remain readable, publishable and usable only for their
four historical models. A new revision of a supported family defaults to v2 even
when using a v1 price as a template, and always requires fresh confirmation.
Open MaaS has no v2 contract and keeps its existing advanced manifest/editor path.
The editor does not silently fall back to manual v2 authoring if metadata fails;
upgrade serving replicas before using the new controls. No persisted schema,
fixture bytes, historical evidence or execution-readiness requirement changes.

Admin/operator metadata endpoints are `GET /admin/platform-models/credentials`
(and `/{id}`) and `GET /admin/platform-models/offerings`, with 100-row keyset pages
and `after` / `next_after`. Admin-only writes are `POST` to either collection and
`PUT /admin/platform-models/credentials/{id}` with `expected_updated_at` plus a
replacement `credential` or `enabled:false`. Writes require the effective feature
flag; reads remain available while it is off. These endpoints use the existing
catalog create/update paths, encrypted storage, readiness and live-role fences.
They do not change ordinary catalog behavior or persisted closed structs. Kind is
only a display label derived from the catalog endpoint (standard Google, OpenAI
or Anthropic endpoint); older custom endpoints retain a neutral label. No secret
is decrypted to discover its kind. A route's closed target remains authoritative.

This is the approved platform-model contract for
[#2274](https://github.com/ChronoAIProject/NyxID/issues/2274), including the owner's
public-name, credential and first-release scope decisions. It supersedes the
design's earlier brand-neutral naming and keyless-first recommendations.

**Current implementation: PRs 1–5 on the NyxID side — registry, authorization, tariffs, bounded execution, admin/customer/CLI surfaces, and the assistant Chat adapter.**
It stores configuration, evaluates live entitlements and executes the certified
stateless Chat text/image/function subset through complete immutable model tariffs
and the existing billing path. Web and CLI surfaces inspect and administer these
contracts. The paired NyxAgent bridge and real-runtime certification remain open;
this does not yet satisfy the real-conversation acceptance of #2274.
No models, credentials, prices, connections or cloud resources are seeded.

Public IDs are immutable real model names under `nyxid/`, for example
`nyxid/claude-opus-5-5`. The model is public; its route, upstream, project, account
and region are private. Every route must serve that same model. The foundation
accepts exact names or a dated spelling (`@YYYYMMDD` or `-YYYYMMDD`). Other
version equivalences require an explicitly reviewed adapter mapping; an arbitrary
alias cannot substitute another model.

## Implemented foundation: configuration and API

New collections are `platform_models` and `platform_model_routing_revisions`.
Model configuration embeds a bounded entitlement policy, so the kill switch,
policy and authorization revision change atomically. Route sets are immutable
revisions referenced by the model; old revisions remain readable. Every write
uses `expected_revision`, a transactional compare-and-swap, live admin-role
fencing and a chained metadata audit. The public ID and family cannot be changed;
retired IDs cannot be reused. A stale edit returns 409. A lost write response is
recovered by reading the model and its revision, not overwriting it blindly.

First-party human admins write; admins/operators read private configuration:

| Method and path (under `/api/v1`) | Purpose |
| --- | --- |
| `GET /admin/platform-models?after=nyxid/...&limit=50` | Private paginated inventory |
| `POST /admin/platform-models` | Create a disabled draft |
| `GET /admin/platform-models/{id}` | Private contract, routes and readiness |
| `PUT /admin/platform-models/{id}` | Revision-checked metadata/lifecycle edit |
| `PUT /admin/platform-models/{id}/routes` | Publish an immutable draft route revision |
| `PUT /admin/platform-models/{id}/entitlements` | Replace the bounded access policy |
| `GET /admin/platform-models/{id}/access?user_id={person}` | Explain effective person access without inference |
| `GET /llm/models?after=nyxid/...&limit=50` | Entitled public metadata only; empty while the flag is off |

Create example:

```json
{
  "public_id": "nyxid/claude-opus-5-5",
  "display_name": "Claude Opus 5.5",
  "description": "Claude Opus 5.5",
  "family": "claude",
  "capabilities": {
    "protocols": ["anthropic_messages", "openai_chat"],
    "input_modalities": ["text"],
    "output_modalities": ["text"]
  }
}
```

Capabilities are declarations, not adapter certifications. Unknown capability
values remain absent; authoring them never activates an executor. Updates include
`expected_revision`, display text, capabilities, lifecycle, enabled and optional
`billing_service_id`. Only an active model can be enabled. Activation requires the local execution
capability to be durably recorded and supported by every live observation.
Disabling, retirement, reads and entitlement revocation remain available.

An entitlement body has `expected_revision` and `entitlements`:

```json
{
  "expected_revision": 1,
  "entitlements": {
    "all_people": false,
    "rules": [
      {"subject_kind": "person", "subject_id": "PERSON_UUID", "effect": "allow"},
      {"subject_kind": "org", "subject_id": "ORG_UUID", "effect": "allow"},
      {"subject_kind": "group", "subject_id": "GROUP_UUID", "effect": "deny"}
    ]
  }
}
```

Default deny; a matching deny wins over every allow, including `all_people`.
Organizations require a live active owner and active `can_proxy()` membership;
viewers do not qualify. Groups use live direct `User.group_ids` membership, with
an existing group row; parent groups are not inherited. Inactive people and
org-principal identities cannot acquire personal entitlements. Admin role never
bypasses execution entitlements. A membership/database error is not permission.
For [organization workspace jobs](chat/14-guild.md#organization-execution)
only, an active organization can use its own explicit organization entitlement.
A matching deny wins. Personal, group and all-people grants do not qualify
the organization itself. The approved logical offering, live workspace
claim and scoped thread key remain independent gates.
Membership snapshots are request-local. Listing applies policy **before** keyset
pagination, so cursors do not disclose inaccessible model names.

The logical offering retains existing service/key and org-resource ceilings.
Restricted keys must name an active authorized connection, respecting live
membership, inherited resource scope, `admin_only` and stored operation scopes.
Entitlements do not fund usage or broaden a specialist's service grants. PR 5 adds
the paired NyxAgent actor-bound inference contract; service-account, relay and
non-assistant delegated discovery remain excluded.

## Private routes and credentials

Routes use closed typed targets:

- `vertex_publisher`: `publisher` (`google` or `anthropic`), project, location and
  native model; Gemini and Claude family checks apply.
- `vertex_openapi_maas`: project, location, publisher and native model; only the
  open-model family. The adapter will certify each publisher/model usage shape.
- `direct_provider`: `openai` or `anthropic` and native model; the same public
  model/family constraint applies.

Each route includes a UUID, credential catalog-service UUID, enabled state,
priority and positive weight. No target accepts a URL, caller route override,
secret or arbitrary pool. The executor constructs trusted authorities and
resolves the active route set server-side. No customer API returns the private
route plan. An internal metadata plan is **not** a decrypt/send permit.

`PlatformKeyConfig.purpose` is additive and defaults to `ordinary`. Existing
catalog records retain their behavior. Admins can stage dedicated records through
existing catalog APIs:

- `model_route`: private catalog master credential; restricted audience with no
  owner grants. Ordinary credential authorization, server-selected master use,
  generic proxy resolution, platform discovery and provisioning refuse it.
- `model_offering`: logical model service with no credential, not a generic proxy.
  It supplies a stable identity for later grants and billing.

Enabling a model-only catalog record requires registry fleet readiness. Its
purpose cannot be reset or changed by catalog updates; legacy forms omitting the
field are refused. A database predicate and the catalog authority transaction
fence stale saves racing a purpose transition. Generic execution checks the
restriction independently of the feature flag and readiness. Do not convert an
existing directly offered service to hide its routes: create a separate dedicated
record so current customers retain their existing product.

Credential material stays in the existing encrypted catalog field. The executor
validates a GCP key strictly as `service_account`, rejects executable/external/file
sources and untrusted token URLs, and mints/caches short-lived tokens using the
fixed Google OAuth token authority. ADC/WIF is deferred behind the token-provider abstraction.
This foundation does not claim that merely storing JSON certifies a GCP key.

## Deployment and readiness

`inference:platform-models` is a code-declared, default-off flag using existing
person/org/global overrides. No new environment variable is introduced.

The registry, billing and executor advertise `inference:platform-model-registry-v1`,
`billing:model-prices-v1` and `inference:platform-models-v1`. PR 3b adds
`inference:platform-model-images-v1`; the PR 5 adapter adds
`assistant:platform-models-v1` and separately requires the live paired NyxAgent
bridge handshake. Flag enables and active-model
publication use serving readiness: durable activation must exist and every live
generation must support the required capabilities. Roster/drain declarations
are optional diagnostics; an undeclared fleet converges automatically after 90 seconds. Fabricating future capabilities in heartbeat rows cannot make a PR 1
binary activate. NyxAgent exposure additionally needs the paired assistant
capability. `nyxid/` requests cannot fall through to provider-name heuristics.

Before enabling model-only credentials, upgrade/drain all API replicas and every
alternate/internal credential consumer and writer. No readiness roster/drain declaration or unique instance name is required. Older binaries ignore `purpose`, so
optional/defaulted serialization alone is not a security rollout guarantee.
Old binaries must not rejoin after restricted credential records are enabled.

PR 3 supplies bounded admission and the four serving families described below.
PR 5 adds the paired NyxAgent contract. Prices never fall back silently to legacy
lanes. Metadata access or a manually inserted flag cannot bypass live execution
readiness, entitlement and funding checks. Ordinary services, pools and billing
retain their existing paths with the flag off.

## Approved execution contract and remaining integration

The first release includes **all four** serving families and the paired NyxAgent
integration. A picker or registry alone does not complete #2274. Public IDs such
as `nyxid/gemini-3-pro`, `nyxid/claude-opus-5-5` and `nyxid/gpt-oss-120b` are
illustrations, not seeded or certified offerings. A materially different model
gets a new ID. Routes may use equivalent endpoints/versions of that same model;
they may never silently substitute another model or family.

| Serving family | Upstream contract | Activation condition |
| --- | --- | --- |
| Gemini native on Vertex | `generateContent` / `streamGenerateContent` on `projects/{project}/locations/{location}/publishers/google/models/{model}` | Native usage extraction and certified translation for the advertised caller protocols |
| Claude on Vertex | `rawPredict` / `streamRawPredict`, Anthropic Messages envelope, `anthropic_version: vertex-2023-10-16` | Claude usage/cache fixtures and supported model/region |
| Open MaaS on Vertex | Documented OpenAI-compatible Chat Completions API | Per-model certified usage fixtures; no assumed cache or hidden token counters |
| Direct OpenAI/Anthropic | Existing admin-managed master credential and native provider protocol | Same public model, equivalent supported features and certified exact usage |

Vertex regional authorities are `{location}-aiplatform.googleapis.com`; the
supported global form uses `aiplatform.googleapis.com` with `locations/global`.
Adapters construct authorities from validated fields. A global endpoint is not a
residency promise. Project IAM, model enablement/terms, region availability and
usage fixtures must be verified before activation. Model Garden is a catalog of
several serving families, not a universal Chat Completions endpoint. Customer
endpoint deployment/training and uncertified models remain out of scope.

GCP credentials must be encrypted service-account JSON with
`type: service_account`. Reject external accounts, executable/file sources and
caller-controlled token authorities; never send the JSON itself as a bearer.
Use a token-provider abstraction with bounded, single-flight, short-lived token
caching keyed by credential identity/version and early refresh. Rotation
invalidates cached authority. Trusted Google token authorities are constructed or
strictly validated, never followed from arbitrary credential input. ADC/WIF and
impersonation onboarding are deferred. Secrets, identifiers from credentials,
prompts and completions do not belong in logs or attempt diagnostics.

The executor resolves a public model to a private route set server-side. It
intersects the exact request's protocol, tools, modalities, limits, residency,
credential authority and evidence contract. Clients cannot select a private
route, account, project, region or upstream. Reuse bounded priority/weight,
health/cooldown and deadline primitives; one planner owns retries. No mutable
user pool, recursive alias, generic proxy or caller destination may bypass this
boundary. A metadata plan is not a decrypt/send permit: the executor revalidates
the live actor, model, route/revision, credential, operation and funded admission.

A retry/fallback requires proof the request was unsent or rejected with zero
consumption. An HTTP status alone does not prove zero consumption. Never retry
after stream commitment, ambiguous dispatch, caller cancellation, lost authority
or lost funding lease. Known consumption settles its attempt and normally ends
the request. Missing final usage remains a recoverable hold, never a zero-cost
success or guessed final charge. The [review policy](#pr-3-execution-contract)
governs release of these holds. Provider and Lago failures retry through the
existing recovery machinery without releasing an unsettled debit.

### Public/private boundary

Users know the model; only admins and trusted internal configuration see route
identity. Extract native usage before translating responses. Public output uses
allowlist DTOs and the requested public model ID. Replace native model/resource,
response and trace identifiers with safe NyxID identifiers; omit topology,
project/quota/debug headers, upstream error bodies, destination URLs and native
continuation/artifact URLs. Billing, exports, activities, metric codes and invoice
labels contain public model/component identities, never routing identities.

Future stateful continuations use owner-authorized NyxID handles bound to actor,
model, route, credential epoch and expiry. They cannot migrate provider state to
a different route. Stateless text/tools are the initial contract; media jobs,
cache storage and hosted tools require their own recovery and billing adapters.
Opacity applies to NyxID-controlled metadata. It does not promise to censor model
names from generated prose or suppress legally required publisher/grounding
attribution; incompatible features stay disabled pending review.

## Approved pricing and exact accounting contract

Reuse ordinary `usage_meter`, credential classes, funding, settlement, ledger,
rollups, Integrity and Lago. No separate wallet or billing pipeline is introduced.
A model selects one complete immutable retail tariff, independent of its private
route's cost. Model prices **never** fall back to a base or legacy lane price.
Missing, invalid, retired or partially synchronized prices refuse new admission.
Old services retain their existing lane/fallback semantics.

Immutable tariff revisions reference the logical offering and complete component
set; CAS publication changes only future admission. Freeze rates, units, model
and tariff identity with the reservation. Retain historic revisions and retired
rate-cache rows for settlement and historical explanations. Sync every component
before activation. Use stable, collision-checked, bounded Lago codes shaped as:

```text
platform_svc_<logical_slug>_<pk|byok>_mdl_<immutable_model_key>_t<tariff_revision>_<component_key>
```

The code must never contain upstream, project, account, region or route. The
`byok` shape leaves room for later support; new GCP BYOK onboarding is not part of
the first release. Existing BYOK products remain unchanged.

| First-release component | Required evidence |
| --- | --- |
| Input/output tokens | Provider integer counters with explicit inclusion rules |
| Cache reads/writes | Exact counts; writes qualified by TTL where priced differently |
| Reasoning tokens | Exact disjoint split; otherwise price aggregate output once |
| Image/audio input/output tokens | Exact disjoint counters; never estimate from bytes/duration |
| Image generation | Final images with dedupe; no billing of previews as additional finals |
| Requests | Defined billable request event and durable identity |
| Search/grounding | Only with adapters that explicitly enable and meter those tools |

Cache storage, hosted runtime, durations, deployments and other infrastructure
units remain follow-ups. Each observed price-bearing class must be charged once,
explicitly free, or explicitly included in an aggregate; unknown classes close
the route for new admission and preserve evidence for reconciliation.

Strict normalization distinguishes **zero, absent, inapplicable and invalid**.
Reject fractional/out-of-range counters; no float truncation or byte estimates.
Deduplicate cumulative/terminal stream frames. Provider-specific rules include:

- OpenAI cached input is a subset of inclusive input; reasoning is a subset of
  output. Subtract a separately priced subset exactly once.
- Claude ordinary input excludes separately reported cache creation/read counts;
  do not subtract caches twice. Preserve 5-minute/1-hour write distinctions.
- Gemini separates prompt, cached, candidate, thought and tool-use counters.
  Cached input is a prompt subset and thinking must be charged once, according
  to the certified model's counter semantics.
- Open MaaS gets no assumed cache or modality split without per-model fixtures.

Admission reserves a bounded complete component bundle atomically, using
actual-quantity metric-matched allowances, then soonest-expiring grant credits,
then wallet credits. No partial admission or unintended overdraft. All money uses
checked i128 picocredit `Credits` and Decimal128; derive the wallet share by
subtraction. Metering-only rows consume no benefits. Existing Lago-owned tax
applies only to wallet-funded usage, through the existing settlement path.

Only wallet-funded quantities go to Lago, using cumulative-floor durable residues
and claim-fenced funding outputs. Settlement preserves existing charge/dedupe
identities, v2 balanced hash-chained ledger postings, wallet locks, account
checkpoints, tax handling and recovery. Reconcile checks ledger chains, accounts,
Lago drift, missing evidence and pending/failed settlements. Disabling the feature
never releases or erases accepted obligations.

Normal usage rows, hourly/daily rollups, flat `query_*` mirrors and covering
indexes gain compatible public-model/component dimensions and measures together.
Do not duplicate request or token totals across financial component rows. User
billing/usage, admin usage, execution history, CLI and invoices show the public
model and readable units. Historical charge/explain selection uses the same
frozen tariff derivation; native `reported_model` values never reprice old usage.
See [exact accounting](BILLING_EXACT_ACCOUNTING.md),
[billing operations](BILLING_OPERATIONS.md) and
[platform pricing](PLATFORM_KEYS_AND_INFERENCE.md).

## Approved NyxAgent and internal-consumer contract

NyxAgent integration is required in the first release. A paired versioned
contract lets NyxAgent list/accept public IDs and call the NyxID gateway with
actor-bound authority. Admins configure private routes; neither the picker nor an
external caller supplies route selectors. Other first-party consumers enter the
same server-side model authorization boundary.

Intersect live model entitlement with service/key/operation, agent/specialist and
org-resource authority. Revalidate at list, turn start and dispatch; a stale list
or unreachable model-list provider cannot authorize a platform selection. Reject
revocation and unavailable selections with the assistant's existing
`model_unavailable` (12103) contract and actionable guidance. Never silently
switch model, identity or funding owner. Scheduled/replayed turns retain their
original scope ceilings and current authorization checks.

Platform inference is billed **once at the gateway**; any existing orchestration
charge remains distinct. Active org membership grants access, not sponsorship:
platform-master usage bills the acting person through the existing owner
resolver. Org-principal, service-account and guest use requires a separately
reviewed actor/payer contract and is refused for the new offering until then.
Existing products retain their current payer rules.

## Delivery and acceptance

| PR | Scope and release gate |
| --- | --- |
| 1 (this foundation) | Registry, readers, public/private DTOs, CAS/lifecycle, typed routes, credential confinement, entitlements, default-off flag/readiness. No executable capability. |
| 2 | Immutable complete tariffs, strict units/evidence, shared explain selector, Lago synchronization and compatible usage/rollup readers. No legacy-price fallback. |
| 3 | All four first-release serving families, GCP token provider, bounded atomic admission, opaque transport, retries, stream/cancel and recovery. |
| 4 (implemented) | Admin model/route/access/rate tools; public discovery, CLI and public-model billing/usage labels. No inference execution. |
| 5 (NyxID side implemented) | Paired NyxAgent actor-bound integration, selection, revocation and single inference charging. Real NyxAgent bridge/certification remains required for release. |
| 6 | Additional certified protocols/families and stateful/media/tool/storage/BYOK lifecycles, one bounded contract at a time. |

Each PR merges safely with the flag off. Do not advertise readiness before its
entire boundary works. Upgrade all admission, billing, reconciliation, rollup and
reader processes and drain older writers before new enum units, tariff fields or
credential restrictions can be authored/activated. Optional fields do not make
old binaries safe readers. Runtime admission checks local and fleet readiness;
upgraded workers continue settling accepted work after readiness loss.

Stage without seeding; verify credentials, terms, supported regions and complete
usage/prices with authorized provider canaries; enable an explicitly entitled
staff cohort before expansion. No provider resources or paid probes are created
by PR 1. Rollback disables every effective user/org override as well as the global
flag (a more-specific true overrides global false), suspends new admissions and
drains work while upgraded readers/reconcilers stay running. Never rewrite or
delete financial history to permit a binary downgrade.

Required tests include live entitlement revocation and deny precedence, membership
and key ceilings, source-free public DTOs, CAS races and alternative-ingress
credential denial; adapter/auth/usage fixtures; complete-tariff and atomic-funding
failure cases; stream ambiguity, recovery and duplicate settlement; usage/rollup
and bill parity; wallet-only Lago residue, ledger/account/drift verification; and
paired NyxAgent list/turn/dispatch/revoke tests.

**#2274 done-when:** an authorized person chooses a Model Garden model in NyxBot,
uses it in a real conversation, and sees that model's usage charged at its own
configured rate on the bill. Demonstrate exact funding/settlement, no double
charge, and no private routing disclosure for that conversation. PR 1 alone does
not satisfy this end-to-end release gate.

## Official API references

Verified during the approved design on 2026-11-06; revalidate model-specific
availability and usage at adapter certification. Some Google links redirect to
Gemini Enterprise Agent Platform documentation while retaining the Vertex API.

- [Model Garden scope](https://cloud.google.com/vertex-ai/generative-ai/docs/model-garden/explore-models)
- [Gemini generateContent](https://cloud.google.com/vertex-ai/generative-ai/docs/reference/rest/v1/projects.locations.publishers.models/generateContent)
- [Gemini streamGenerateContent](https://cloud.google.com/vertex-ai/generative-ai/docs/reference/rest/v1/projects.locations.publishers.models/streamGenerateContent)
- [Gemini response and UsageMetadata](https://cloud.google.com/vertex-ai/generative-ai/docs/reference/rest/v1/GenerateContentResponse)
- [Claude on Vertex](https://cloud.google.com/vertex-ai/generative-ai/docs/partner-models/claude/use-claude)
- [Open MaaS calls](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/maas/call-open-model-apis)
- [Supported managed open models](https://cloud.google.com/vertex-ai/generative-ai/docs/maas/use-open-models)
- [Locations and global endpoints](https://cloud.google.com/vertex-ai/generative-ai/docs/learn/locations)
- [Vertex/Model Garden pricing](https://cloud.google.com/vertex-ai/generative-ai/pricing)
- [Claude cache semantics](https://cloud.google.com/vertex-ai/generative-ai/docs/partner-models/claude/prompt-caching)
- [429 and capacity handling](https://cloud.google.com/vertex-ai/generative-ai/docs/provisioned-throughput/error-code-429)

## PR 2: immutable tariffs and exact units

PR 2 introduced `billing:model-prices-v1`; PR 3 adds execution readiness. PR 5's
separate paired assistant gate is described below. Upgrade **all** API, worker and
reader binaries and confirm serving readiness before authoring tariffs or
allowances using the new units. Supported roster warnings permit publication once
activation is recorded; roster/drain assertions are not required. No new environment
variable, price, model or rate is seeded.
The platform-model flag stays default-off; inference requires the PR 3 execution
capability across the fleet.

The `platform_model_tariffs` collection stores immutable economics. A lane's
`model_prices` contains model UUID + exact variant bindings, separate active and
pending tariff IDs, and derived allowance-unit metadata. Prices exist only in
the immutable revision. Ordinary catalog saves preserve bindings and recheck
against the live record transactionally; they cannot publish, forge or clear them.

Admin API additions (first-party humans only; admin writes, admin/operator reads):

- `GET /api/v1/admin/platform-models/{id}/tariffs`: latest 100 revisions.
- `POST /api/v1/admin/platform-models/{id}/tariffs`: create a pending revision.
  `revision` is the model's current revision (CAS); the new tariff consumes the
  next model revision. Read the model and tariff list after an ambiguous response.
- `POST /api/v1/admin/platform-models/{id}/tariffs/{tariff_id}/retire` with
  `{"revision": CURRENT_MODEL_REVISION}`: stop new selection, preserve history.
- The existing `/admin/billing/services/{service_id}/resync` retries publication;
  bounded billing reconciliation also retries pending revisions automatically.

The create body includes `revision`, `lane` (`byok` or `platform_key`), exact
`variant` (at most eight finite string selectors), `source` (private verification
reference), `contract`, `bounds`, and `components`. No caller-supplied Lago code
is trusted; codes are generated as:

```
platform_svc_<slug>_<pk|byok>_mdl_<model_uuid_without_hyphens>_t<revision>_<component_key>
```

The 255-byte limit and component-key uniqueness are checked without truncation.
Each component has `key`, `metric`, tagged `selector`, exact decimal
`credits_per_unit`, `explicit_free`, and `max_quantity`. Zero requires
`explicit_free: true`; missing is never free. Components allocate benefits in
lexicographic component-key order, independently of request or provider order.
A replacement never mixes components with its predecessor. Every charge and
matching exact rate-cache entry must synchronize before the binding moves.
Old charges and rates remain for accepted work and billing-period obligations;
there is no destructive tariff garbage collector. Retirement forbids admission,
not settlement, and never reuses a code.

A contract fixes the adapter version, a 64-hex certified `fixture_sha256`, family,
`tokens`, `cache_read`, `cache_write_ttls`, `split_reasoning`, input/output modality
splits, explicit Gemini `bill_tool_input`, `images`, and a distinct `requests` fee.
Historical versions are `openai.responses.v1`, `anthropic.messages.v1`,
`gemini.generate.v1`, and `open_maas.certified.v1`. The family contracts below add
`openai.responses.v2`, `anthropic.messages.v2`, and `gemini.generate.v2`; open MaaS
remains on its exact v1 mapping. Open MaaS has no generic OpenAI-shaped wire parser:
its adapter must certify the mapping to integer evidence. Certification and
stream-event accumulation are enforced by the serving adapters below.

Selectors are `{"kind":"input"}`, `output`, `reasoning`, `cache_read`,
`image_input`, `image_output`, `audio_input`, `audio_output`, `images`, `requests`,
`{"kind":"cache_write","ttl":"five_minutes"}` (also `one_hour`,
`thirty_minutes`, `twelve_hours`), and
`{"kind":"cached_modality","modality":"image"}` (or `audio`). The contract
derives the complete disjoint component set; missing, duplicate, overlapping,
or unexpected selectors fail authoring. A tariff uses image-token accounting or
per-image accounting, not both. Phase 1 rejects combined write-TTL/modality and
reasoning/output-modality splits without a certified intersection contract.
Gemini tool input can be aggregate-priced or excluded; separate tool-input
modality prices also require a future certified intersection contract. Supplied
Gemini modality arrays must sum exactly to their corresponding total.

Bounds include `max_input_tokens`, `max_output_tokens`, `max_candidates`,
`max_tool_iterations`, `max_images`, `max_request_bytes`, `max_response_bytes`.
Every component's prepaid bound must cover the full candidate/tool-loop ceiling.
The stateless gateway reserves all components atomically at their single-invocation
ceiling: the smaller of component `max_quantity` and the declared native input
context for input/cache/modality selectors, per-invocation `max_output_tokens`
for output/reasoning/output-modality selectors, `max_images` for images, or one
for requests. Each meter's `ModelMeterBinding.max_quantity` stores that exact
ceiling; evidence above it is unavailable and retains the forwarded obligation.
Tariff authoring still covers the full candidate/tool-loop ceiling, and historical
rows retain their stored ceilings. PR 3 enforces request limits **before dispatch**;
there is no byte-to-token estimate and no one-token cache admission. Unknown
variants, absent/stale/retired/mismatched rates and unavailable paid billing
refuse. A deliberate all-zero tariff remains metered without consuming benefits.

Strict evidence keeps missing, known zero and inapplicable distinct. Fractions,
negative values, overflow, inconsistent totals and incomplete required splits
refuse. Native integer counters and the normalized per-code vector are retained
on the coordinator with a payload digest; changed evidence on replay conflicts.
Only the coordinator contributes request/token totals. All component rows retain
the public model, distinct code, actual unit and frozen reservation rate.
Examples covered by tests:

1. OpenAI input 12,000, read 4,000, write 7,000 (3,000 at 30m + 4,000 at 12h):
   ordinary input 1,000, separate write classes, no aggregate write charge.
2. Claude ordinary 100, read 800, write 200 (150 at 5m + 50 at 1h): ordinary
   stays 100; input-related total is 1,100.
3. Gemini prompt 1,000, cached 200, candidates 100, thoughts 50, tool input zero:
   input 800 + cache 200, and either output 150 or output 100 + reasoning 50.
4. Gemini image input 300 of 1,000 and cache 200 without cached-image counts:
   split image/cache pricing refuses; aggregate input 800 + cache 200 is valid.

The additive metrics are `reasoning_tokens`, `image_input_tokens`,
`image_output_tokens`, `audio_input_tokens`, and `audio_output_tokens`. TTLs are
selectors on existing cache units. Generic lane editors cannot author these new
units: they require strict model evidence. Metric-matched allowances, exact
credits, grant ordering, wallet tax, the ledger and Lago residues remain shared.
Multiple TTL components of one unit share allowance availability within the same
transaction. Paid model admissions forbid overdraft and metering-only fallback.

`resolve_service_billing` exposes `model_prices` with active/pending IDs, exact
components and blocking reasons using the admission selector. Its ordinary class
view reports `model_tariff_required`, never a free or legacy fallback. Existing
usage readers and hourly/daily covering indexes already group by metric, code
and model; new units use their existing quantity measures and flat cost mirrors.
No financial backfill, historical rekey or new quantitative rollup field is needed.
UI/CLI unit labels are additive; route/native model identities are not exposed.

Missing final evidence preserves forwarded holds. Existing durable settlement
intent recovery, claim fencing, ledger/account reconciliation and wallet-only
Lago emission handle finalized vectors. Disabling the feature does not discard
those obligations. PR 3 supplies bounded adapter recovery and diagnostics
for provider-accepted work without recoverable final evidence. Missing evidence
never implies zero consumption, and not every provider supplies usage lookup.

## Admin, customer and CLI surfaces (PR 4)

Admin → **Platform Models** lists disabled drafts, active models and retired IDs
in stable cursor pages. Administrators edit the public contract, private same-model
routes, person/org/group access, and immutable tariffs; operators inspect them.
The UI is read-only while `inference:platform-models` is off for the signed-in
person. Backend administrative disable/revoke controls remain available during
rollout. Feature access never bypasses entitlement or execution readiness.
No page sends a provider probe or creates credentials.

Public IDs and families cannot be edited. Contract/route/access writes include the
model's `expected_revision`; tariff create/retire includes its current `revision`.
A 409 preserves the form and requires explicit reload/discard; there is no blind
retry. The admin editor's `execution_ready` projection uses serving readiness,
including its family-contract capability when applicable. Model enable, routes,
tariffs, model-only credentials and model-evidence allowances can be published
under supported roster warnings after activation is recorded. Newly introduced
capabilities can be picked up after 90 seconds of consecutive heartbeat
assessments without hard blockers; see [security readiness](SECURITY_ROLLOUT_READINESS.md). Feature-flag
enables and clear-that-enables use the same durable observed-support gate.
Readiness is reported independently of lifecycle and rate sync. Admin responses
return `execution_ready: false` and `blocking_reason: execution_fleet_not_ready`
until the registry, billing and execution fleet gates pass; once ready, the
blocking reason is empty. `required_readiness` contains those three capabilities,
not the separate assistant gate. Public rows retain their `retail_prices` and
report `availability: request_dependent` when that fleet is ready: each request
still needs supported inputs, a usable tariff, live authority and funding. Older
replicas' `unavailable` and `execution_not_implemented` values remain readable.

Access starts with default deny. Rules select people, organizations or groups,
with a searchable target picker or UUID input. Every matching deny overrides
allows, including All people. **Explain access for a person** performs the existing
live entitlement evaluation and reports policy, feature and model readiness
separately; it neither impersonates that person nor calls a model.

Price revisions show exact decimal-string credits per base unit, explicit free
components, TTL-qualified cache units, sync errors and active/pending readiness.
Admin previews and customer quotes follow the shared
[price display rules](PLATFORM_KEYS_AND_INFERENCE.md#displaying-prices).
A new revision takes an administrator-supplied certified usage contract, fixture
digest and request bounds (advanced JSON fields), verification source, finite
public price variant, and editable components. No certification is invented by
the UI. **Publish / retry rate sync** calls the existing logical billing service
resync endpoint. Reconciliation also publishes pending revisions when all rates
are synced. Retirement is confirmed and revision-fenced. The history shows the
latest 100 revisions; the effective billing view reports the selected revision.

The customer **Platform Models** page is hidden with the flag off and makes no
model request. When on, it uses only `GET /api/v1/llm/models`, including its existing
`after`/`limit` pagination. The additive `retail_prices` field contains only public
variant, availability, and components (`metric`, `selector`, `credits_per_unit`,
`explicit_free`). Readers default absent prices to unavailable for old servers.
Selection uses the billing admission/explain selector over batched authorized
models and their platform-key tariffs. Missing/stale/disabled prices are unavailable,
never free or a legacy-rate fallback. Public DTOs omit tariff IDs, verification
sources, bounds, metric codes, private sync errors, billing-service bindings,
upstreams, routes, projects and regions. Price availability does not imply that
model execution is enabled. Price-variant labels are public metadata and must
never encode route identity.

Usage and execution records continue to use the public `nyxid/...` model string;
existing model breakdown/labels render it without substituting private native
model names. Administrative billing explanations link model tariff readiness to
its registry editor. The PR 4 surfaces add no separate inference path, assistant
model selection, new billing semantics or paid probe; execution uses the PR 3
gateway contract below.

### CLI

`nyxid models list [--limit 50] [--after nyxid/last-model]` lists entitled public
metadata and exact retail prices. `nyxid models show nyxid/model-name` follows
public pages to find that exact entitled model; unknown and inaccessible models
both report unavailable. Neither command accesses private administration routes,
and both JSON/table output use an explicit public-field projection.

Administrative commands require a human login and **model UUIDs**:

```sh
nyxid admin models list
nyxid admin models show MODEL_UUID
nyxid admin models create --file public-contract.json
nyxid admin models update MODEL_UUID --revision 4 --file mutable-contract.json
nyxid admin models retire MODEL_UUID --revision 5
nyxid admin models routes show MODEL_UUID
nyxid admin models routes set MODEL_UUID --revision 4 --file routes.json
nyxid admin models access show MODEL_UUID
nyxid admin models access set MODEL_UUID --revision 5 --file access.json
nyxid admin models access explain MODEL_UUID --user PERSON_UUID
nyxid admin models prices list MODEL_UUID
nyxid admin models prices create MODEL_UUID --revision 6 --file tariff.json
nyxid admin models prices verify MODEL_UUID
nyxid admin models prices publish MODEL_UUID
nyxid admin models prices resync MODEL_UUID
nyxid admin models prices retire MODEL_UUID TARIFF_UUID --revision 7
```

Manifests mirror the API bodies above, excluding revision (passed only by the
flag). Route files wrap `routes`; access files wrap `entitlements`; create/update
use their complete contract body. Price components use quoted decimal strings,
never floating-point numbers. `verify` is read-only and shows the same effective
billing/readiness selection; `publish`/`resync` use the existing billing resync
route. Writes never auto-retry a conflict or uncertain response. Future unknown
billing units retain their labels and exact prices in CLI output.

## PR 3 execution contract

`POST /api/v1/llm/gateway/v1/chat/completions` accepts a `nyxid/<model>` plus
`messages` and an explicit positive `max_tokens` or `max_completion_tokens`.
The gateway reserves the namespace before ordinary provider-name inference.
Stateless text and function tools, one candidate and at most one model
invocation per attempt are enabled. PR 3b adds the separately certified image
subset described below. `stream: true` returns Chat SSE. Native
caller protocols, uncertified images, audio, hosted tools, client cache-creation
directives, provider state,
continuations and arbitrary passthrough fields are refused, not silently removed.
The registry may describe future capabilities; that does not enable an adapter.
Direct OpenAI Responses requires an output bound of at least 16; smaller bounds
are refused before admission, following its documented native minimum.

The ordinary entrance accepts personal sessions, access tokens and general API
keys. Live token/session/key authority, original and current connection/operation
ceilings, model entitlements, the offering policy and route credential version
are checked again after waits and before send. Service-account, delegated, relay
and ordinary execution-permission-enrolled transports remain refused here; an
HTTP approval cannot replace an enrolled one-use permission fence. Assistant
credentials branch only into the separately gated PR 5 adapter described below,
which binds internal occurrences to the exact key and admitted turn. API-key checks use live enrollment resolution as well as
authentication hints, so a cold/stale process snapshot cannot bypass that fence.
Public discovery's `request_dependent` availability means
that execution checks the concrete request, configuration and funding; it is not
a provider health promise. Admin fleet readiness is also not such a promise.

The transport mappings are:

| Route | Native request | Certified evidence |
| --- | --- | --- |
| Vertex Google | `POST /v1/projects/{project}/locations/{location}/publishers/google/models/{model}:generateContent` (stream: `streamGenerateContent?alt=sse`) | `usageMetadata`; separate candidate/reasoning output |
| Vertex Claude | Same publisher path with `anthropic`, `rawPredict` / `streamRawPredict` | Messages usage, separate cache counters/TTLs; body `anthropic_version=vertex-2023-10-16` and no `model` field |
| Vertex Open MaaS | `/v1/projects/{project}/locations/{location}/endpoints/openapi/chat/completions` | Certified `openai/gpt-oss-120b-maas` mapping only; aggregate prompt/completion counts |
| Direct OpenAI | `https://api.openai.com/v1/responses`, `store=false` | Responses usage including cached input, cache-write TTLs and reasoning subset, as certified by the tariff contract |
| Direct Anthropic | `https://api.anthropic.com/v1/messages` | Same Messages usage contract as Vertex Claude |

Regional Vertex authorities are `{location}-aiplatform.googleapis.com`; global
uses `aiplatform.googleapis.com`. Typed validated admin fields construct every URL.
No user headers, query strings or destination selectors reach native endpoints.
The `gpt-oss-120b-maas` native ID is an exact reviewed equivalent of public
`nyxid/gpt-oss-120b`; no generic `-maas` alias rule exists. Its documented
`max_tokens` bound and final SSE usage are used without assuming OpenAI-only
options or cache/reasoning counters. Other MaaS models need reviewed fixture
certification before they can execute.
GPT-OSS requires a non-empty string `finish_reason` in the single JSON choice
or the streamed choice. Checkpoints and final settlement require [usage at or
after that finish reason](BILLING_EXACT_ACCOUNTING.md#stream-usage-checkpoints). Neither `[DONE]`
nor a finish reason alone makes earlier counters final. If a read exceeds the
response limit, delivery fails and the same usage rules apply to complete
events within the limit.
Each tariff's `fixture_sha256` must equal a certified digest of its checked-in fixture in
`backend/src/services/platform_model_execution/fixtures/`. Admins must certify the
real model's native context/output limits; admission reserves the entire declared
native context, never a byte-to-token guess. Output-family holds and stored row
ceilings use the tariff's per-invocation output bound, including Gemini's separate
reasoning counter. The caller's validated output cap is sent to the provider. Request and response bounds are enforced before send/during
read, capped at 1 MiB and 8 MiB. No variant-specific contract executes yet.

GCP auth signs RS256 service-account assertions for the cloud-platform scope and
posts only to `https://oauth2.googleapis.com/token`. JSON-supplied URLs are checked
as metadata and never fetched. Cache keys bind credential identity, ciphertext
and version; rotation cannot reuse an old token. The cache has 128 entries,
single-flight minting per key, at most eight concurrent token requests, a
10-second mint timeout, 60–89 seconds of early refresh and two-second suppression
after failure. Only idle entries can be evicted. Credential/token strings use
zeroizing storage and are never logged, audited or placed in errors.
Bearer syntax is checked before funding; selecting service-account JSON for a
direct route cannot forward its private key to that provider.

One private planner samples routes by priority then weight, at most four attempts.
Cooled routes do not spend this attempt budget or hide a later healthy route.
The dispatch/read deadline is 120 seconds (approval waiting precedes it). Existing
cluster leases bound each project/location/model target to eight concurrent calls
and two per person, plus any offering-specific limit; a process also caps each
target at four. Lease loss cancels work. Cooldowns are credential-version scoped,
bounded and jittered; no independent HTTP retry layer resends inference.

Fallback requires a proven connection failure before send or a bounded,
adapter-certified authentication/permission/rate-limit error envelope with its
matching 401/403/429 status, or the specific Vertex Claude 404 below.
A status alone, arbitrary proxy error page, 408, 5xx,
redirect, timeout or broken accepted body never permits fallback. Once successful
headers commit a route, neither output failure nor cancellation can switch it.

A certified zero-consumption refusal releases that attempt and cools its
route. The planner tries the next eligible route without resending to the
same route. On exhaustion, if the last attempted route returned a certified
Vertex Claude 404, the gateway returns HTTP 404 (`not_found`, 1003) with
“Not found: This model is not available yet.” Cooling routes are skipped.
The duplicate-free JSON envelope contains only `error`, with numeric `code: 404`,
`status: NOT_FOUND`, an optional string `message` and an optional `details` array.
Only Vertex Claude `streamRawPredict` also accepts an `application/json` array
containing exactly one such envelope. The numeric code must match the HTTP
status and the corresponding status name must be `UNAUTHENTICATED` (401),
`PERMISSION_DENIED` (403), `NOT_FOUND` (404) or `RESOURCE_EXHAUSTED` (429).
Extra fields, a direct Anthropic 404, and errors
after successful headers do not qualify. If the last attempted route returned a certified
403, the gateway returns HTTP 403 (`forbidden`, 1002) with “The model
provider refused access to this model.” A final 401 or 429, or a request
with only cooling routes, returns `service_pool_cooling_down` (11405).
An uncertified 403 retains the hold for review. For Gemini, the exact Vertex
billing eligibility denial also certifies zero consumption without a numeric
code when the duplicate-free body contains only `error` with exactly
`status: PERMISSION_DENIED` and the recognized `message`. Extra fields or
a conflicting code do not qualify for this exception.

All tariff components reserve atomically through the PR 2 funding transaction.
A snapshot/majority transaction marks the full meter vector forwarded and creates
one private attempt marker before provider I/O. Final normalized evidence is
persisted as one digest-fenced component intent before success or `[DONE]` reaches
the caller. Existing settlement/reconcile handles exact benefits, wallet tax,
ledger postings and wallet-only Lago quantities, including provider retry and
cumulative-floor residue. No native routing identity enters those records.

Streaming uses bounded SSE framing, cumulative snapshots (never sums snapshots),
sequence duplicate checks where the protocol provides them, and final-usage
validation. Function arguments are released only when complete. Each Claude
`tool_use` block requires its own `content_block_stop`. An unclosed call prevents
delivery of the calls while valid final usage still settles. Claude streams
ordinary text immediately. A later refusal ends the stream with `content_filter`.
The executor holds text until the terminal reason and settlement only for
[JSON schema output or strict tools](https://platform.claude.com/docs/en/build-with-claude/structured-outputs)
on the native request. The Chat gateway currently admits neither option for
Claude. A valid Claude `message_stop` ends the read immediately, even on an open
connection. The decoder ignores any following bytes in the same chunk.
An earlier break or an unknown stop reason ends delivery with a
stream error and no completion marker.
Gemini and Claude v2 commit private function-call state before sending the
tool-calls chunk. Public chunks omit native identifiers, headers, reasoning
state, signatures and error bodies. With serving readiness for
`billing:model-resolution-v1`, caller cancellation or disconnection after stream
acceptance stops delivery. The executor continues decoding and checkpointing
within the original dispatch deadline, byte and lease limits. It discards output
and settles final evidence normally. Authority loss, lease loss and shutdown
still stop transport. Without readiness, cancellation drops transport.
Authoritative final usage already received still settles. For Responses v1 and
GPT-OSS, invalid UTF-8 after the terminal event fails delivery but preserves
that settlement even when both arrive in the same read. Absent, malformed,
truncated or out-of-contract evidence leaves a hold with `model_usage_pending`.

`platform_model_attempts` retains the immutable routing revision, route reference
and credential-version digest privately. Dispatch also records the public model
ID, target kind, provider or publisher, and streaming flag. The provider HTTP
status is recorded when available. These optional fields support older attempts
and mixed-version workers. A successful transition to `pending_review` emits one
`platform_model_usage_pending` warning with the attempt UUID, reason and those
optional fields.

For a non-2xx response, the attempt also stores a private `provider_refusal`
document. Its codes and the route UUID appear in the same pending warning,
or in one `platform_model_provider_refusal` warning for a certified rejection
with zero consumption. Both warnings include the attempt UUID, public model
ID and HTTP status. Other warnings omit the route UUID. No warning includes
credential metadata, account, project, location, native model, message text,
request or response content, URLs or provider metadata values. The codes and
route UUID stay out of public responses and operator review summaries.

The executor reads at most 16 KiB of error JSON. For Vertex it keeps
`error.status` and up to four `reason` and `domain` pairs in `error_info`
from typed `google.rpc.ErrorInfo` details. Vertex Claude 404s and refusal arrays ignore all
details and retain only the certified status. A Gemini 403 with
`PERMISSION_DENIED` and Google's exact paid-account and supported-region
eligibility message sets `reason: billing_account_ineligible`. No message
text is stored or logged. Other messages add no reason.
For Anthropic and OpenAI it
keeps `error.type` and string `error.code`. Codes are at most 64 ASCII
characters, start with a letter and contain letters of the provider's
case (uppercase for Google, lowercase otherwise), digits and underscores.
Google domains use lowercase DNS labels under `googleapis.com` or
`googleapis.com` itself, up to 64 bytes. Invalid fields are omitted in full.
An unreadable, oversized or malformed body leaves an empty document.
Diagnostic extraction never establishes zero consumption or permits fallback.

The reconcile tick CAS-claims at most 100 expired attempts, recognizes persisted
component intents and otherwise flags `pending_review` with reason `executor_lost`.
Integrity shows counts by reason and the oldest and newest creation times across
pending attempts. Details list up to 20 oldest attempts by creation time and UUID
with reason, public model ID, HTTP status, age in seconds and outstanding holds.
Wallet and grant credits are summed exactly and allowance units stay separate by
metric. Unavailable fields and unrecognized reasons appear as `unknown`.
The hold sample retries only `SnapshotTooOld` (239) and `SnapshotUnavailable`
(246), starting from fresh totals each time. Up to eight attempts share one
two-second deadline. If the read fails, a warning records the failure category
and database code when available. Details show `held_credits=unknown`.
The billing reconciler requires the same serving readiness before automatic
resolution. It gives durable final evidence priority and never repeats inference
or invents a usage quantity. It checks the complete forwarded component set
and serializes resolution with the evidence writer. A write-off releases the
reservation, records the exact wallet and grant credits in a platform write-off
ledger movement, and appends one metadata-only chained audit. Allowance
units return separately. Integrity reports counts and credits by category.
Final usage persisted first follows ordinary funded settlement. If a validated
final report arrives after a committed write-off, the coordinator retains the
exact usage vector and digest at platform expense. The release stays final,
the executor withholds delivery and a conflicting report cannot replace it.

* A provider refusal outside 2xx or an executor lost during a verified process
  shutdown qualifies for uncapped release only with a durable no-output marker.
  Dispatch initializes the marker. Streaming delivery sets it before exposing
  output. A missing marker or an expired lease alone cannot establish this case.
* All other uncertainty, including missing final evidence after disconnect,
  uses the paying owner's shared cap of three releases and five held credits per
  UTC day. Either limit can be reached exactly. A hold records the database
  timestamp and UTC day. The indexed sweep rechecks up to 100 eligible attempts
  in last-review and UUID order. It retries daily holds on a later UTC day,
  including legacy holds without a recorded day. A single hold above five
  credits stays in review across days.
* After more than 50 uncapped releases in a rolling hour, both categories pause
  until the window contains at most 50. The `platform_model_usage_pending`
  Action diagnostic reports the pause and the uncapped count in that hour,
  even when the queue is empty. It separates holds awaiting another day's
  budget, holds above five credits and other waiting attempts, without
  identifying owners. No elapsed time by itself releases a reservation.

First-party human admins and operators can page pending attempts with
`GET /api/v1/admin/billing/model-attempts?limit=20&cursor=...` (1–20, oldest
first, UUID tie-breaker). The response contains `items` with the same public
fields as Integrity, exact held credits, separate allowance units and status
(`waiting`, `daily_cap` or `over_cap`), plus a nullable `next_cursor`.
Integrity offers **Write off** on held rows to admins only.

`POST /api/v1/admin/billing/model-attempts/{id}/write-off` requires a first-party
human admin and a JSON `reason` (nonblank, at most 256 characters, no control
characters). With [fleet support](SECURITY_ROLLOUT_READINESS.md#platform-model-foundation),
it resolves a pending attempt through the same evidence and reservation checks.
The reviewed release bypasses both automatic limits and consumes neither.
The chained `platform_model_usage_written_off` audit records the admin,
reviewed category, attempt ID, exact credits and decision reason. Supply only
administrative metadata. A repeat returns the recorded attempt ID and exact
held credits. Evidence or settlement winning first returns HTTP 409.
The CLI provides `nyxid admin billing model-attempts list [--cursor ...] [--limit N]`
and `nyxid admin billing model-attempts write-off <ID> --reason <text>`.
The latter prompts for confirmation unless given `--yes`.

Prompts, completions and raw provider errors are never retained in recovery rows.

The MaaS model ID, output parameter and aggregate usage shape were rechecked on
2026-11-07 against [the gpt-oss model card](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/maas/openai/gpt-oss-120b)
and [the request/SSE examples](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/maas/call-open-model-apis).
The committed fixtures are synthetic examples of those documented shapes; they
do not claim a live provider canary.

The direct Responses output bound, terminal SSE and usage fields were checked
against [OpenAI's Responses reference](https://developers.openai.com/api/reference/resources/responses/methods/create).

## PR 3b: certified raster image input

The ordinary stateless Chat entrance also accepts ordered **user** `text` and
`image_url` parts, where `image_url.url` is a raster **data URI** and optional
`detail` is `auto`. System/developer instructions, assistant messages and tool
results remain text/function-only. Remote URLs, paths, provider file IDs,
unknown content fields and other detail modes are refused locally. NyxID never
fetches an image URL, resizes an image, selects an animation frame, or drops a
part. Existing tool-call/result correspondence and public response projections
are unchanged. This image certification alone does not enable assistant calls:
those additionally require the PR 5 turn binding, attachment authority and paired
runtime gate below.

Historical v1 certification binds an exact native model, transport,
accounting version and immutable fixture digest. These original tariffs remain
valid with their unchanged digests. The initial cohort was:

| Native model | Transport | Image accounting |
| --- | --- | --- |
| `gemini-2.5-flash` | Vertex Google `inlineData` | Aggregate input/cache, or exact `ImageInput` and `CachedModality(Image)` partitions |
| `claude-sonnet-4-5` | Vertex and direct Anthropic base64 image blocks | Aggregate input/cache only |
| `gpt-5` | Direct OpenAI Responses `input_image` | Aggregate input/cache only |
| `gpt-oss-120b-maas` | Vertex MaaS | Text only; images refused |

No registry metadata alone certifies an adapter. Unknown models or transports
under historical v1 digests fail closed. New family contracts are described below. Existing text fixture files and hashes are unchanged; historical
text tariffs retain their economic identity. New image tariffs use the SHA-256
of the corresponding `*-images-v1.json` fixture. Claude uses the SHA-256 of the
**concatenated bytes of `claude-vertex-images-v1.json` followed by
`claude-direct-images-v1.json`**, binding both same-model transports to one tariff.
All files live under `backend/src/services/platform_model_execution/fixtures/`.
They contain sanitized synthetic request/response/SSE examples, including a
missing-evidence response and a certified zero-consumption refusal. They are
protocol regression fixtures, not evidence of a live canary or account access.
No credentials, prices or models are seeded.

Before reserving image decode capacity, decoding, image execution or image-tariff
authoring, the fleet must additionally pass `inference:platform-model-images-v1`.
The gateway checks after flag/entitlement authorization and before image parsing;
the planner and dispatcher recheck readiness. Existing platform flag, entitlement,
registry, billing and execution gates remain required. Old replicas cannot send
an image under a text digest; do not author/activate the new image contracts until
all serving replicas advertise readiness. Reads and disabling remain available.
No new persisted field or environment variable is required.

Validation covers the whole request/history: PNG, JPEG and static WebP only,
byte-sniffed against the declared MIME type, at most 10 images, 8 MiB/file,
16 MiB total file bytes, 32 million pixels/image and 64 million pixels total.
Claude further limits each file to 5 MiB and either dimension to 8,000 pixels.
`tariff.bounds.max_images` can lower the count. Each raster is fully decoded and
discarded in sequence, with a 128 MiB decoder allocation limit and checked output
size; malformed/truncated inputs, animation and multi-image JPEG containers are
refused. A 384 MiB process-wide budget covers transient decode work, weighted at
twice the serialized request size plus the 128 MiB decode and 8 MiB file bounds.
Each authenticated person gets at most one active decode and at most half that
budget. Two people with requests at the legal file/JSON ceilings can decode
concurrently. Exhaustion returns `ServiceConcurrencyLimited` (429), without a
queued wait or spending. CPU decoding runs on the blocking pool after acquiring
the permit; cancellation leaves it with the decoder until that work exits.
Both the byte reservation and person slot are released before parsing returns,
including on failure. `Request` and its clones hold no decode permit during
human approval, funding, provider I/O or streaming. Retained request bodies keep
the existing ingress/tariff size bounds; there is no separate dispatch permit.

Non-image content remains capped at 1 MiB. The existing configured LLM body limit
is enforced by bounded ingress before JSON allocation; the platform entrance
also enforces 32 MiB. The tariff, configured ingress limit and platform ceiling
bound the actual serialized request and translated native body. Public
`retail_prices[].image_input`, when present, reports the intersected limits and
`included_in_input_tokens` or `exact_image_and_cache_partition`. It contains no
route, project, credential, tariff ID or native model information. Absent means
no certified executable image contract has been established for that caller.

Image-token billing uses existing selectors and complete immutable tariffs.
`contract.images` / `Images` still mean generated-image charges and are not used
for image input. When Gemini reports prompt 1,000, image 300, cached 200 and
cached-image 100, the exact partition is ordinary input 600, image input 200,
ordinary cache 100 and image cache 100. A missing intersection cannot be guessed;
a split tariff retains the unsettled obligation. Aggregate tariffs include image
tokens in their aggregate input/cache quantities and advertise that fact.
No pixel-based billable estimate, base-price fallback or extra image fee is added.

All candidate routes must satisfy the entire image/tariff contract before
credential materialization or admission. Fallback remains limited to proven
unsent requests or certified zero consumption. Atomic allowance/grant/wallet
admission, wallet tax, immutable usage evidence, ledger, Lago residues and recovery
use the existing coordinator. Missing usage, interrupted streams and cancellation
after send retain their forwarded obligations; they cannot become zero usage.

Protocol references: [Gemini image understanding](https://cloud.google.com/vertex-ai/generative-ai/docs/multimodal/image-understanding),
[Anthropic vision](https://platform.claude.com/docs/en/build-with-claude/vision),
and [OpenAI image inputs](https://developers.openai.com/api/docs/guides/images-vision).

## Assistant Chat bridge (PR 5)

The NyxID adapter supports owner, authenticated org-member and shared-recipient
turns. It remains behind the default-off `inference:platform-models` flag and
requires full-fleet `assistant:platform-models-v1`, registry, tariff, execution
and certified-image readiness. Guest turns, external delegated/OAuth principals,
service accounts and device-key/live voice remain excluded. Guest saved defaults
are refused with `model_unavailable`; there is no silent owner-funded fallback.
Legacy `nyxagent/` selections retain their existing behavior and read budget.

**Release gate remains open:** NyxAgent must implement NxyAgent#16. Contract mocks
are not real runtime certification. Enable only after paired long-conversation,
function-loop, image delivery, stop/revocation and compaction tests pass on the
actual NyxAgent release, with support on every live replica and recorded activation.

The [NyxBot model policy](chat/14-model-policy.md) governs assistant model choices and Auto routes.

### Selection and public discovery

`GET /api/v1/assistant/nyxagent/platform-models` is a first-party human companion
to the unchanged legacy model array. It accepts `after`, `limit`, and either
`agent_id` or `conversation_id`. It returns entitled public metadata and retail
prices, with certified image bounds; it never returns route, credential, region,
project or upstream model identifiers. The picker pages this list alongside
legacy profiles. Inaccessible saved model selections project an empty `model`
and additive `model_unavailable: true`, displayed as “Model unavailable”.
Missing, stale or unknown serving readiness degrades discovery: entitled metadata and
prices remain readable, models are unavailable and image limits are omitted.
Recorded active capabilities retain discovery and execution under roster warnings
when every live generation supports them; model/route/tariff publication uses
the same serving readiness. Gated feature-flag enables use the same gate; no roster/drain assertion is needed.
The list does not probe NyxAgent when serving readiness is absent. Execution still
enforces every readiness gate; database failures remain errors.

Thread changes, specialist defaults and turn admissions use the same live
entitlement and offering-grant validator. Invocation admissions use that same
turn path. The service editor grants logical offerings by public `nyxid/…`
name. The model setting alone requires the grant to exist.
[NyxBot's personal specialist tools](chat/09-nyxbot-orchestrator.md#7-native-tools)
combine the offering grant and selection under one owner action. Their
roster uses the owner's NyxBot picker policy, entitlement, serving and
paired bridge readiness, capabilities and available base price. Unavailable
rows are omitted. Internal provider routes cannot be granted as tools. An org admin's
selection confers no entitlement or funding on a different executing person.

### Exact turn binding and paired protocol

The admitted turn transaction stores a versioned, expiring model binding in
`assistant_service_execution`, with an additive `ActiveTurn.platform_model_context`
handle. It pins the actor, agent, exact conversation credential, turn, public
model/revisions, offering and original operation scopes. The runtime activates
callbacks only after NyxAgent advertises this capability object:

```json
{"platform_models":{"protocol":"nyxagent-platform-models-v1","version":1,
 "text":true,"function_tools":true,"image_input":true,"streaming":true,"compaction":true}}
```

The outer Responses request carries only
`nyxid_model_context: {version: 1, handle: "opaque UUID"}`. This is protocol
metadata, never prompt prose or bearer authority. The bridge uses the exact
conversation key to read
`GET /api/v1/llm/gateway/v1/assistant-model-context`, passing
`X-NyxID-Model-Context`. The manifest contains the pinned public model and bounded
context/output/request/image capabilities, without an actor or private route.

Each inner Chat request goes to the fixed
`POST /api/v1/llm/gateway/v1/chat/completions`, with the same key and context,
plus a fresh UUID `X-NyxID-Model-Occurrence` per actual inference step (including
compaction). Occurrences are durably claimed once. A duplicate, lost-response or
uncertain occurrence never starts a second executor invocation: the bridge must
retain/recover its own output and must not regenerate a lost response. Reserved
adapter headers are consumed locally and never forwarded to providers.

Every callback and dispatch rechecks current key/turn/Stop, original and current
scopes, live shared/org/collaboration authority, public entitlement and revisions.
A context cannot survive settlement, key rotation, membership loss or revocation,
or migrate to another conversation, actor or turn. Metadata expires through the
existing execution-record TTL and is deleted with its conversation/owner.
Existing approval denials, cards and personal service approvals remain in force.
A parsed, certified stateless model request is read-class for Auto/Ask and the
Writes only policy. Explicit All-requests or service-specific approval
requirements still use the existing bounded wait/card path; explicit deny wins.
Connection-bound execution permissions are not aliased to a fabricated connection
for a logical model offering; their existing gap/approval fallback is preserved.

### Images, usage and billing

The bridge translates Responses `input_image` parts to Chat `image_url` data
parts, preserving order and bytes. Fetches use existing authenticated attachment
URLs. NyxID records only content digests and attachment references bound to the
turn; each model image must match an authorized read, and retention/source fences
are rechecked before dispatch. This includes current collaboration-request image
fences. Arbitrary inline images and another turn's provenance do not confer image
authority. Initial images and tool-image continuations intersect the bridge's
limits with PR 3b certification, MIME/size/count bounds and tariff accounting.
Existing omitted/expired notes and image-delivery receipts remain authoritative.
The assistant adapter introduces no separate image permit and does not access
PR 3b's internal permit fields. PR 3b's decode reservation is released before approvals and dispatch;
the parser uses the authenticated original acting person for its decode budget.

Each inner call uses the PR 3 planner/executor and one PR 2 tariff settlement,
charged to the original acting person's benefits/wallet, including org members
and shared recipients. No sharer or organization wallet is borrowed. A trusted
server-only billing marker suppresses copied inference token/image charges on
the outer `llm-nyx` hop while preserving an explicitly configured distinct
Requests or other non-token orchestration fee. User headers cannot set this
marker; legacy outer billing is unchanged.

Rollout is readers first, then the paired bridge and all API/worker replicas,
then readiness and per-person flag activation. Disable the flag to stop new
platform execution; retained legacy histories and legacy model selections remain
readable. Drain platform turns and replace saved platform selections before
returning old workers: old replicas cannot execute the new `nyxid/` contract.

### Personal model keys

The web picker and agent defaults use the assistant list's optional
`own_key_providers` on the first page. Each provider has a catalog slug, a
name and choices for eligible personal connections. An empty provider offers
**Connect your key** through hosted personal setup. On completion the picker
refreshes and labels each choice **Your key**. Management and removal use the
existing connection editor. Setup never changes the model automatically.
NyxBot can link to its own agent overview. It never asks for a secret in chat.
The same availability gate applies to [personal credit notices](chat/08-nyxagent-engine.md#personal-credit-notices).

In the web assistant, **Plugins → AI models → Add a model connection** filters
the [model catalog](API_DISCOVERY.md#catalog-endpoint-discovery) for personal
setup. It omits providers with `inference.accepts_own_keys: false` and keeps
the hosted connection flow for the others. **Custom OpenAI-compatible endpoint**
opens the same endpoint editor when the assistant offers the custom provider.
Saving returns to Plugins and lists the connection under **Connected**.

In an empty web chat with a non-personal model, **Use your own key** opens
the same picker. A visible credit notice takes precedence. Dismissal of
the hint is local to the person on that browser. Home uses the
[reserved recommendation](NYXBOT_FIRST_RUN.md#recommendations).

When personal keys are available, the web New agent form shows the model
for a personal specialist. It starts with NyxBot's preference, including
a personal key, and offers NyxID models and **Connect your key**.
The form includes the selected connection or offering in the specialist's
visible grants and saves an explicit choice through the agent model setting.

The assistant reserves `nyxid/own-<connection-uuid>.<digest>.<provider>` for explicit
picks. The digest binds destination, protocol, limits and native model.
The picker, declaration saves and live resolution require an active public
catalog service with `inference.wire_protocol` and
[`inference.accepts_own_keys`](PLATFORM_KEYS_AND_INFERENCE.md#inference-defaults-and-transports)
enabled. Private model routes and offerings remain excluded. An ordinary
platform key can coexist with personal keys. Disabling personal keys leaves
saved declarations in place. Their threads show **Check your model key**.
Server presets supply known model IDs. People can declare IDs for any qualifying
connection. Custom HTTP services use `POST /keys` with a base URL, bearer
or x-api-key credential or no authentication, then save the model declaration
through the first-party `PUT /assistant/nyxagent/own-models/{connection_id}`.
This writes optional `own_model` metadata on the caller's user service.
The three supported protocols are OpenAI Chat Completions,
OpenAI Responses and Anthropic Messages. The ordinary exact-connection proxy
owns DNS pinning, public HTTPS, node routing, credential injection, approval
and billing. No model request uses a provider listing to infer limits.

**ChatGPT subscription** uses hosted device authorization from the assistant's
AI models panel. Its personal presets are `gpt-6.1-sol` and `gpt-6-astra`.
Availability depends on the signed-in account. The same specialist grants and
personal metering apply. The [Codex transport](ARCHITECTURE.md#translation-layer)
requires streaming. The bridge validates the requested output budget locally
and omits unsupported token limits upstream. It converts the final Responses
event, including function calls and usage, to the requested Chat Completions
format. Service pools retain their separate token-limit checks.

Declarations allow 1 to 32 distinct IDs, a context window of 4,096 to
128,000 tokens and 16 to 8,192 output tokens below the context window.
Defaults are 16,384 and 2,048, text only. Requests requiring undeclared
tools or image input are refused. Image declarations retain the bridge's
decode and provenance bounds. NyxAgent uses the same v1 context protocol,
including compaction. The generic LLM registry does not offer personal models.

The actor, agent owner, conversation owner, connection owner, key owner and
personal payer must agree. Specialists require the exact connection grant.
Guest, guest setup, delegated, shared-recipient, organization and different-payer
work cannot use a personal model. The turn pins the connection state and
credential generation. Callbacks and dispatch recheck these, live scopes,
approvals, policy and the original turn. Only enabled personal connections
qualify. Missing, replaced during a turn, disabled or refused
credentials fail with `model_unavailable` (12103). The web client uses the
saved provider to offer repair, without displaying provider errors. There
is no alternate key, Auto route or platform retry.

Each occurrence uses ordinary catalog UserOwned metering and the provider's
BYOK pricing if configured. Otherwise usage is metering-only. No platform
model tariff applies. Outer orchestration follows the bridge rules above.
Existing conversation and agent exports include the saved ID. Admission
metadata shares the execution TTL and erasure path. Connection credentials,
usage retention and account deletion follow their existing owners. There is
no additional credential store or export of key material.

Deploy compatible API and worker readers and web first. Require the paired
bridge, platform-model flag and serving gates, v2 contracts and hosted intent,
then enable `assistant:own-model-keys` (default off) by cohort. Disabling
stops discovery and execution. Stored IDs remain readable and fail closed.
Old workers cannot resolve these IDs in the platform registry. Drain active
work and keep compatible admission readers while any personal picks remain,
since older policy workers can displace unknown models to Auto.

## Current models through versioned API contracts (#2274 follow-up)

Certification is an API/accounting contract, not a release calendar. New
contracts support admin-configured native names within Gemini generateContent on
Vertex, Anthropic Messages on direct and Vertex, and direct OpenAI Responses.
The same-model rule remains unchanged: every route must serve the public
`nyxid/<real-model-name>`, allowing only the existing dated spelling equivalence.
No provider discovery, credentials, tariffs or prices are seeded. The examples
below are documentation, not a compiled model allowlist. A future model using the
same certified contract needs admin configuration, not a NyxID code release.

### Explicit model verification and rollout

An admin must verify each model's native context/output bounds, protocol,
text/image/function subset, endpoint availability, and complete retail tariff.
Use the existing immutable `source` field with this exact prefix:

```text
contract-attested-v1:nyxid/gpt-6-astra <verification reference>
```

The reference must be nonempty. Saving this is an explicit admin attestation for
that public model; it is not an automated provider canary. All configured routes
must satisfy the contract. Reverify route/limit edits and create a new tariff
revision for changed prices, usage contracts or bounds. The existing CAS, audit,
readiness and first-party admin checks apply. No new persisted field is added,
including to `deny_unknown_fields` structures.

Use `openai.responses.v2`, `anthropic.messages.v2`, or `gemini.generate.v2` with
the SHA-256 of the corresponding `responses-contract-v2.json`,
`claude-contract-v2.json`, or `gemini-contract-v2.json` in
`backend/src/services/platform_model_execution/fixtures/`. Each bundle binds the
family, adapter version, supported transports, synthetic usage and image wire
fixtures. Claude's bundle binds direct and Vertex transports together, permitting
same-model fallback. Historical text/image files and hashes are unchanged and
retain their exact-name restrictions; attaching an old digest to a new name
cannot opt into the new contracts. Open MaaS still requires the exact reviewed
`openai/gpt-oss-120b-maas` mapping and remains text-only.

New-contract authoring and execution require
`inference:platform-model-contracts-v1` in addition to the existing default-off
flag, entitlements and serving readiness. Observed API/worker support and durable
activation permit authoring these contracts without roster/drain declarations. Old replicas reject the new
version/digest before executing, including when its native name was previously
supported. New workers check readiness before credential materialization or
funding, and on dispatch; the assistant uses that same planner/executor. Admin
readiness includes the new capability for models with new active/pending tariffs;
public discovery omits executable prices/image limits when that fleet gate is
unready. Reads and disabling remain available. No environment variable is added.

### Current native ID examples

Checked **2026-11-10**, with Claude IDs updated **2026-12-30** from official documentation. Availability and access
can vary by account and location. Native names are admin inputs, and names alone
do not certify every advertised feature of a model.

| Family | Native model IDs | Transport and source |
| --- | --- | --- |
| Gemini | `gemini-4-argon`, `gemini-3.8-flash`, `gemini-3.5-flash-lite` | Vertex `generateContent` / `streamGenerateContent`: [Argon](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/gemini/4-argon), [Flash](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/gemini/3-8-flash), [Flash-Lite](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/gemini/3-5-flash-lite) |
| Claude | `claude-fable-5-2`, `claude-opus-5-6`, `claude-sonnet-5-6`, `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5` | Direct Messages: [model ID table](https://platform.claude.com/docs/en/models/overview) |
| Claude | `claude-fable-5-2`, `claude-opus-5-6`, `claude-sonnet-5-6`, `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`; `claude-mythos-5-2` has limited availability | Vertex `rawPredict` / `streamRawPredict`: [Google-managed model IDs](https://platform.claude.com/docs/en/build-with-claude/claude-models-on-google-cloud/google-managed). Use the supported global endpoint for newer models; the current adapter does not implement Google's new `us`/`eu` multi-region authorities. |
| OpenAI | `gpt-6-astra`, `gpt-6.1-sol`, `gpt-6.1-terra`, `gpt-6-luna` | Direct Responses: [model catalog](https://developers.openai.com/api/docs/models), [Astra](https://developers.openai.com/api/docs/models/gpt-6-astra), [Sol](https://developers.openai.com/api/docs/models/gpt-6.1-sol), [Terra](https://developers.openai.com/api/docs/models/gpt-6.1-terra), [Luna](https://developers.openai.com/api/docs/models/gpt-6-luna) |

Google's documentation now calls the hosting product Gemini Enterprise Agent
Platform; the configured Vertex API endpoints remain `aiplatform.googleapis.com`.
Image/audio/video generation, Live/Realtime, embeddings and specialized hosted
agent/tool endpoints are outside this stateless contract, even if listed in a
provider's current model catalog.

For direct and Vertex Messages, the adapter omits `temperature` and `top_p`
on exactly the six Claude IDs in the direct row above. Opus and Sonnet 5.5
and 5.6 and Fable 5.2 reject required or named tool choices locally with
HTTP 400 before credentials or funding. Haiku 5.5 accepts them. Automatic
and disabled tool choice remain available. Other IDs retain their existing
translation. See [sampling parameters](https://platform.claude.com/docs/en/build-with-claude/thinking/reference/configuration#sampling-parameters)
and [forcing tool use](https://platform.claude.com/docs/en/agents-and-tools/tool-use/define-tools#forcing-tool-use).

### Evidence, pricing and known limitations

New contracts reject duplicate JSON keys (including escaped spellings) and
validate closed usage objects, nested counters, TTL maps and modality arrays,
including intermediate stream snapshots and zero-consumption refusal envelopes. An unknown field or
class is rejected even when zero. A warning identifies the unknown usage
field by name only. Keys outside the 64-byte ASCII identifier format are
reported as `invalid_identifier`. Missing final evidence, missing priced
counters, fractional/negative/overflowing values or inconsistent totals retain
the forwarded obligation as `model_usage_pending`; recovery never redispatches,
invents a free class or releases a hold outside the
[review policy](#pr-3-execution-contract). Existing component admission,
allowance/grant/wallet funding, tax, ledger, Lago residue and reconciliation stay
in use. There is no legacy/base rate fallback. A zero aggregate cache-write
counter can prove zero for its nonnegative TTL partitions; nonzero writes need
the exact configured TTL breakdown.

- **OpenAI Responses:** the current [Responses usage schema](https://developers.openai.com/api/reference/resources/responses/methods/create)
  retains inclusive input/output, cached input and reasoning subsets, and adds
  cache-write counts. [Prompt caching](https://developers.openai.com/api/docs/guides/prompt-caching)
  documents separately billed writes on GPT-5.6 and later: disjoint
  `ttl_30m_tokens` and `ttl_12h_tokens`. Configure both existing `CacheWrite`
  selectors when using these classes. Input 12,000, cached 4,000, writes 7,000
  (3,000 + 4,000) means ordinary input 1,000. Unknown cache lifetimes or missing
  nonzero partitions remain pending. Reasoning is a subset of output, priced
  once in aggregate or with the existing exact split. Native image-input tokens
  remain aggregate input/cache; this contract does not infer image counters.
- **Claude direct/Vertex:** [Messages](https://platform.claude.com/docs/en/api/messages/create)
  and [prompt caching](https://platform.claude.com/docs/en/build-with-claude/prompt-caching)
  retain separate ordinary input, cache reads and five-minute/one-hour writes.
  [Thinking usage](https://platform.claude.com/docs/en/build-with-claude/thinking-steering-and-cost)
  now exposes `output_tokens_details.thinking_tokens` as an inclusive observability
  subset, bounded by output; pricing remains aggregate output. Image input is
  aggregate. Standard speed/tier and known inference geography are metadata;
  fast/priority service and paid hosted web-search/fetch counts are not certified.
  Null `cache_creation`, `output_tokens_details`, `server_tool_use`, `service_tier`,
  `inference_geo` and `speed` mean absent and do not erase earlier stream data.
  In a complete JSON [Usage](https://github.com/anthropics/anthropic-sdk-python/blob/main/src/anthropic/types/usage.py)
  object, explicit null `cache_read_input_tokens` and `cache_creation_input_tokens`
  count as zero. The same rule applies to `message_start`. Missing keys remain
  unknown. Null input and cache counters in a stream delta leave prior numbers
  unchanged. The final
  [MessageDeltaUsage](https://github.com/anthropics/anthropic-sdk-python/blob/main/src/anthropic/types/message_delta_usage.py)
  supplies a numeric `output_tokens`. The merged evidence requires nonnegative
  integers for input, output and both cache totals. Each frame and the merged
  report must keep thinking tokens within the reported output count.
  A known five-minute or one-hour counter outside the tariff is allowed
  only at zero. Positive writes need a complete priced partition.
  [Stop reasons](https://platform.claude.com/docs/en/build-with-claude/handling-stop-reasons)
  map to Chat `stop` for end turn or stop sequence, `tool_calls` for tool use,
  `length` for token or context limits and paused turns, and `content_filter`
  for refusals and schema failures. On
  [schema enforcement failure](https://platform.claude.com/docs/en/build-with-claude/structured-outputs/troubleshooting#schema-enforcement-failed),
  the executor discards all held text and calls. Only
  a tool-use stop delivers calls. Each final report settles once on valid
  evidence. The gateway never resumes a paused loop or retries a billed refusal.
- **Gemini:** Final [UsageMetadata](https://docs.cloud.google.com/gemini-enterprise-agent-platform/reference/rest/v1/GenerateContentResponse)
  requires `promptTokenCount` and `totalTokenCount`. Under proto3 JSON, an omitted
  `cachedContentTokenCount`, `candidatesTokenCount`, `thoughtsTokenCount` or
  `toolUsePromptTokenCount` represents zero. An explicit null is invalid.
  Total must equal prompt + candidates + thoughts + tool-use prompt tokens
  exactly, and cached tokens must fit within the prompt.
  Thoughts remain separately reported output, priced once aggregate or split.
  Exact image pricing requires complete prompt/cache modality partitions and
  their intersection. Tool input is charged in ordinary input only when
  `bill_tool_input` is enabled; positive tool input under a contract without that
  selector remains pending. Audio/video/new modalities are not accepted.
  Settlement requires one terminal candidate. Historical v1 accepts any
  non-null finish reason except `FINISH_REASON_UNSPECIFIED`. V2 requires a
  recognized finish reason. Final stream usage must occur at or after that
  candidate. A usage-only final frame may have no candidates or an empty array; additional
  candidate output after a finish signal, contradictory terminal frames,
  regressing sequence numbers and incomplete SSE tails retain the hold.

Current Claude thinking blocks and Gemini text-part signatures are private and
may be omitted from public text output without changing aggregate billing.
For Gemini, including `gemini.generate.v2`, NyxID encrypts each function-call signature and
commits it before returning the public call in a response body or stream. It
binds the signature to the authenticated acting person, the public model ID
and the generated tool call ID. Records expire one hour after capture, allowing
a 35-minute tool turn to finish with scheduling margin. A continuation looks
up the request's call IDs together and restores each unexpired signature on
its original function-call part, including signed steps before the latest step.
A parallel call with no signature stays unsigned. A missing or expired record
leaves validation to Vertex. NyxID never fabricates a signature and refuses
client-supplied signature fields. V2 discards text-part signatures and historical
contracts retain their text-part refusal.
[Gemini thought signatures](https://docs.cloud.google.com/gemini-enterprise-agent-platform/models/thinking/thought-signatures)

During a rolling upgrade, an old replica neither stores nor reattaches
signatures. When a new replica issues a signed call and an old replica handles
its continuation, Vertex can return its existing missing-signature refusal.
For Claude v2, [tool results require the original thinking blocks](https://platform.claude.com/docs/en/build-with-claude/thinking/reference/blocks#send-thinking-blocks-back).
The same one-hour encrypted store holds one record per assistant message
with reasoning and tool calls, keyed by the first public call ID, acting person
and public model. It retains signed and redacted blocks, text boundaries, call
ID mappings and comparison digests. It excludes visible text, tool arguments,
results and prompts. After checking any saved turn and before computing the
next history prefix, the Claude adapter omits empty or whitespace-only text
blocks only when the message also contains other content. Both Messages contracts
omit blank text inside tool results and omit `content` from empty results.
Storage and replay omit empty text blocks, including empty boundaries in older
records. Comparison sorts object keys recursively and preserves array order.
The saved call also requires the original number spellings in its arguments.
Earlier unsigned calls contribute their translated Messages values to the prefix.
The adapter restores native call and result IDs and
the original block order only when the route, credential reference, system,
tools, preceding messages and visible answer match. If the same person copies
matching history and the original public call IDs into another conversation on
the same model, the adapter restores the private blocks for Claude and keeps
them out of public answers. Changed or expired history omits the reasoning.
See [preserved thinking](https://platform.claude.com/docs/en/build-with-claude/preserved-thinking).
Older replicas ignore Claude state. Upgrade all serving replicas before
enabling these models. Failure to retain private state withholds the call. Valid final usage settles and missing final
evidence leaves the hold pending.
Provider-hosted tools (including Responses `tool_usage`), new TTLs, fast/priority
pricing, audio/video/generated-image classes, variant-specific prices and other native
continuation state require further adapters/contracts. Unsupported client request
features refuse before dispatch; unexpected usage after send remains held.

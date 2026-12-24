# Product analytics

NyxID's optional product analytics uses authenticated account UUIDs. It is separate from security audit, billing, essential operational records and push delivery. Those records do not depend on product-analytics consent. Implemented controls and outstanding erasure work are described in [the implemented controls document](SECURITY_REMEDIATION_W1_W4.md); this document describes the current source contract.

Nyxbot failures use `nyxbot.error` through the same authenticated relay. See
[Nyxbot error telemetry](NYXBOT_ERROR_TELEMETRY.md) for codes and coverage.

## Permission and dispatch

An account's `profile_config.analytics` is default off. An authenticated first-party human can read or change it with `GET` or `PUT /api/v1/users/me/preferences/analytics`. A mutation includes its expected `account_id`; the server checks it against the authenticated subject before writing. Each explicit choice stores its acknowledged policy version (`"1"` when omitted by legacy clients; `"2"` only on explicit updated acknowledgement) marks the one-time prompt as seen, and records a database-generated change time, and receives a new random revision even when the boolean is unchanged. Older records without a policy version retain an unknown version; the server does not invent a historical acknowledgement. Responses are `no-store`.

Account permission is necessary on every surface. A device's account-bound local choice and DNT can only narrow it. A surface/version header classifies a request; it grants no permission. Authenticated requests eligible for analytics carry both `X-NyxID-Analytics: enabled` and `X-NyxID-Analytics-Account` matching the authenticated actor. Agent/API-key activity cannot acquire analytics permission merely from its surface header. Anonymous and partially authenticated login/MFA events are denied. A full-login event needs an explicitly authenticated context; pre-auth contexts remain denied after reconstruction.

`TelemetryClient::track` performs bounded admission: at most 1,024 concurrent reads, a 250ms overall timeout, and a 1,024-event in-memory queue. The gate reads the indexed person record from the primary with linearizable read concern and bounded `maxTimeMS`. Consent changes use majority writes. There is no positive consent cache. Unknown, disabled, missing, deleted, unavailable or mismatched accounts fail closed. Admission captures the authorized revision; the drain checks that same revision afresh immediately before vendor dispatch. Queued work cannot inherit a later opt-in after withdrawal or regrant. A request already sent to a vendor cannot be recalled; the final check precedes that network request.

Web pageviews share that admission, dispatch and erasure path. An eligible cookie-authenticated browser receives a server-issued analytics session offer from the account-preference read. Its proof is bound to the authenticated person, browser login, account usage revision and independent web pageview revision using the deployment's existing key material. Both revisions are checked at admission and dispatch. Dispatch serializes with either withdrawal on the same account row. The proof only supplies analytics context. The server checks local narrowing headers, the proof and the event-time UUIDv7 range, and still rechecks live account permission. Both proof verification and capture admission allow the signed UUIDv7 timestamp to be up to 30 seconds ahead of the receiving replica's clock. The timestamp must remain less than 24 hours old. The analytics UUID is random and separate from authentication identifiers.

The asynchronous `emit_event` and `track` APIs await admission, which may take up to 250ms. Product handlers do not wait for vendor delivery. Queue overflow and read failures drop optional events; they do not block the product operation or create a persistent analytics backlog.

Pageviews and custom events share the existing durable limit of 32 in-flight
or uncertain dispatch records per account across API replicas. Uncertain
records remain until reconciliation. An outage can fill that account's
limit and prevent both streams from dispatching further events.

Private API CORS permits `X-NyxID-Client`, `X-NyxID-Client-Version`, `X-NyxID-Analytics`, `X-NyxID-Analytics-Account` and `DNT` from configured origins. This support is implemented; these headers classify or narrow requests and never grant account permission. Earlier telemetry rollout observations belong to the [dated planning record](TELEMETRY_CONSENT_FIX.md), not current deployment instructions.

## Client controls and account isolation

Web and mobile product analytics events use `POST /api/v1/users/me/analytics/events` through NyxID. Every explicit client event obtains fresh account permission and submits the expected account and revision. Each client allows at most 16 concurrent admissions. Account, session and local-choice generations invalidate pending events after logout, account switch, withdrawal or shutdown. Product analytics clients do not send directly to PostHog, create anonymous analytics identities, replay sessions, autocapture DOM/screens or transmit raw exceptions.

Optional mobile performance measurements use a separate device-local setting and a direct PostHog ingest destination configured in the build profile. The build validates the profile's project token and HTTPS origin as a pair. An absent or invalid pair disables collection. Runtime events summarize cold and hot launch milestones, first content layout on supported cold entry routes, chat response time, frame cadence, process-lifetime peak resident memory at the end of sampled chat interactions, and sampled JS long tasks or event-loop delay. With the same device-local grant, a separate app-wide event counts delivered OS low-memory warnings and confirmed memory terminations. Counts are grouped by native source and foreground, background or unknown state. A delayed OS report is attributed only to a matching build and consent period. The client sends aggregate counts without raw exit records or page identifiers. The store reporting jobs can send aggregate daily Android user-perceived crash and ANR rates and iOS crashes per 100 sessions to the configured production project. Each job uses the store’s reporting population and omits days without sufficient data. Build scripts separately report final artifact size using build metadata and the same profile-specific destination. See the [mobile performance handbook](../mobile/docs/RN_PERFORMANCE_HANDBOOK.zh-CN.md) for consent, sampling, metrics, and coverage.

The mobile first-run welcome and Privacy settings use one device-local switch.
It defaults off. Explicit changes apply independently of the intro answers,
account analytics, and crash reporting. Skipping and proceeding never grant
permission. No extra dialog appears on a replay or upgrade.

The app matches stored consent to the exact project token and normalized HTTPS
origin. Hostname case, equivalent IPv6 spellings, an explicit default port,
and one trailing slash are equivalent. A non-default port is part of the
destination.

Web Settings has independent account and device controls, loading/error state and a permission retry action. Local OFF remains available during server failure. Browser DNT and Global Privacy Control narrow collection. Local choices use separate records per account. Cross-tab synchronization reads current storage without writing it and invalidates pending events even for delayed/out-of-order notifications. A delayed account opt-in response cannot overwrite a newer device choice. A failed local withdrawal remains denied in the current session; Settings reports a persistence failure so the user can retry. Legacy unbound positive preferences are not assigned to a logged-in account.

Web pageview sharing requires a separate affirmative account choice, plus existing account and browser usage permission. Earlier usage grants leave pageview sharing off. An eligible existing user sees a dismissible notice that leaves focus and other app controls available. Dismissing it for the current visit leaves permission undecided. The first usage prompt offers a separate unchecked choice in the same dialog. Settings → Privacy lets people change the pageview choice independently of feedback, mobile or CLI analytics and crash diagnostics. DNT and GPC continue to deny collection. During a pageview choice save the browser pauses pageviews. The request has a five-second deadline. If it fails, the renewal notice dismisses for the current visit and Settings offers a retry while the browser remains paused.

Automatic web analytics configuration and permission requests, event relays and the dedicated pageview choice write handle failures locally. These requests do not confirm or clear the browser session, open an unrelated consent or billing flow, or follow HTTP redirects. Ordinary product requests retain their error handling.

Choosing pageviews off records a per-account browser denial before the
request. A failed withdrawal stays off across reloads and other open tabs
with working local storage. If that write is blocked, the browser tries
tab storage and always keeps the current page denied. If both stores reject
the write, reload can lose the local denial. Retry the withdrawal in Settings
to confirm it at the server. Only a confirmed withdrawal clears the browser
denial. These restrictions do not change the device's usage analytics choice
or persist any positive pageview permission.

Once the current route is ready in the app or signed-in public site, the browser attempts one pageview for each eligible pathname visit. Completed Back/Forward navigation and reloads count as visits. Query and fragment changes, rerenders, redirect intermediates and failed or unknown routes do not create pageviews. Authentication, token handoff, approval links, previews and other unlisted paths are excluded. Opting in considers the current eligible view once. Pending auth or configuration does not create a backlog. Rapid completed views use separate bounded permission checks.

Both browser entries require `web_pageviews_offered: true` in the runtime
configuration before making a pageview permission request. Missing or disabled
offers leave existing custom events available under their own permission.
Settings shows a saved pageview choice as inactive when account usage, device
usage, browser privacy controls or deployment configuration prevent capture.

Public-route reporting uses the separately consented `$pageview` event. Earlier
browsers attempted `public_page_view` and `solution_detail_view`, which the dev
relay did not accept. Accepted custom events keep their existing behavior.
Use the standardized pathname for public-page and solution breakdowns after
rollout. The browser sends one eligible view and does not backfill older visits.

The browser keeps one analytics session for the current tab in session storage, with memory-only grouping when that storage is unavailable. The analytics session and last pageview time use server-issued timestamps. A different account, login or consent epoch, logout, withdrawal and regrant, 30 minutes without a pageview, 24 hours total, or a server clock reading more than 30 seconds behind the last observed pageview time starts a new session. Smaller backward differences preserve the session and its latest pageview time. Storage contains a bounded session record and no route history. Cross-tab device preference changes invalidate pending admissions. Device opt-in has a generation stored with the existing per-account choice.

Mobile Settings exposes the same two controls and retries. Local choices are bound to accounts. Successful device persistence acknowledges the existing choice without cancelling an account toggle awaiting the server; failed writes invalidate that pending choice. Failed device writes retain a session denial for the captured account and expose an unsaved-state retry; they never change a successor account. SecureStore auth writes are serialized, and refresh commits compare the captured session generation and credentials. An old refresh cannot overwrite a newer login or logout. Requests recheck authority after response/body work and before refresh, retry or session invalidation.

CLI controls retain `nyxid telemetry enable|disable|status`, with `--profile` supported before or after the telemetry subcommand. `account-enable|account-disable` separately change account permission. Device choices bind the normalized full deployment base URL (including a path prefix), saved human account and profile. Command events capture login generation and local-choice revision at command start and recheck after the command and around admission. Requests recompute device headers from disk, allowing another process's `telemetry disable` to stop future admissions. Analytics-control commands emit no command event. No CLI DSN is needed for this authenticated relay.

`DO_NOT_TRACK` and `NYXID_TELEMETRY=off` deny CLI collection. `NYXID_TELEMETRY=on` only permits consulting an explicit account-bound choice; it grants neither device nor account permission and cannot override a bound withdrawal. Historical config positives do not create a new account-bound positive. There is no automatic anonymous first-run prompt.

## Event data and limits

The server maintains the authoritative runtime taxonomy in `backend/src/telemetry/client_event.rs`; the web/mobile TypeScript schemas provide caller typing. Relay requests are limited to 8KiB before JSON allocation. Events are limited to 4KiB and 12 properties, with known event names, field-specific finite values and bounded numeric/boolean types. Unknown event names, vendor control keys and unknown top-level fields are rejected. Dynamic URLs, hostnames, slugs, entry-point labels, form fields and free text are omitted rather than accepted as arbitrary strings. Adding a category requires an explicit server taxonomy update.

The typed `web.page_view` request accepts a finite route ID, a supported locale for localized public routes, the current pageview choice revision, and the signed analytics session proof. The server exports it as `$pageview` with `$current_url`, `$host`, `$pathname` and `$session_id`. The URL uses the canonical `FRONTEND_URL` origin and a server-owned path. Dynamic app path segments become `:id`; documentation visits use `/docs`. Published public paths use fixed mappings for each supported locale. Request URLs, referrers, filters, query strings, fragments, raw path values, proof material and authentication session identifiers are excluded. Vendor control keys stay outside the generic client allowlist. The URL properties pass egress scrubbing, and only the verified server-issued UUIDv7 is inserted where the generic scrubber would redact a UUID.

Each pageview's export timestamp is the later of its admission time and the signed session start. Other event timestamps keep their existing behavior. The resulting session duration measures the span between exported pageviews. A visit with one exported pageview has zero observed duration and can appear as a bounce even when the person reads or interacts with that page. The browser sends no page-leave, unload, heartbeat or interaction events for Web Analytics, so time on the last page and attribution from referrers or campaigns are unavailable. Other product events retain their existing format. See [PostHog sessions](https://posthog.com/docs/data/sessions#custom-session-ids) and [Web Analytics](https://posthog.com/docs/web-analytics/start-here).

Backend typed event properties use `backend/src/telemetry/schema.rs`, then the egress scrubber. Surface, application version, environment and optional client version are added centrally. Raw credentials, authorization headers, MFA/recovery codes, request bodies, form contents, messages, search terms and raw exceptions must not be added to events. Scrubbing is defense in depth, not permission or an anonymity guarantee. Backend event callers remain subject to inventory and review as features change.

Mobile social MFA exemptions emit the typed `auth.mobile_mfa_exempted` event
with only `mfa: skipped_mobile_rollout`. It uses the existing account permission
and pre-authentication gates; this rollout does not grant analytics permission.
Redirect login records a metadata-only `social_login` audit independently.

Social token exchange emits `auth.token_exchanged` with the short canonical `subject_token_type` (`id_token` or `access_token`) and `exchange_provider` after successful provider verification, using the exchanged person as the subject. A rollout exemption also emits `auth.mobile_mfa_exempted`. Both use the existing device/account consent gates: pre-auth protocols and missing/disabled consent do not dispatch account-linked events. The native exchange writes one `social_token_exchange` audit with provider, client, session and MFA outcome; redirect login retains its `social_login` audit.

The backend's `telemetry::dispatch_inventory_tests` enumerates direct `track` calls, durable dispatch admission, queue-job construction and vendor capture endpoints across Rust source, including test callers. A new call site fails the inventory test until its consent boundary has been reviewed. Runtime regressions separately exercise the live database and vendor boundary, including withdrawal across independent app states sharing a database, database failure and device restrictions. Product-analytics denial does not suppress security audit writes.

## Anonymous public page hits

Set `NYXID_PUBLIC_PAGE_HITS=true` on the frontend to enable nginx public hit
logging. The default keeps the established operational access format for
every request. When enabled, nginx counts GET requests that serve published
HTML with status 200 or 304. Labels come from canonical public locations generated
from the publication and documentation inventories. Supported locales are
separate and documentation paths share a label. Legacy or locale redirects
count only when followed to their final canonical document. HEAD, errors,
probes, assets, API routes, previews, private routes and unknown routes are
excluded. A supplied Fetch Metadata destination must be `document`.

When enabled, qualifying requests produce one JSON line in
the existing access log containing only
`event: nyxid.public_page_hit` and a fixed `page`
label. The hit record contains no browser identifier, IP, referrer, user agent,
timestamp, request path or query. Other nginx records serve operational and
security purposes and keep the ordinary access format. The opted-in sink
therefore contains both formats. A qualifying hit does not also produce an
identifying operational record. Use the report to extract anonymous totals
from the mixed stream. Browsers make no additional request for this measurement.

Run the report on the access stream for the chosen window with the label
inventory from the serving frontend build:

```sh
docker logs --since 24h <frontend-container> |
  python3 frontend/scripts/report-public-page-hits.py --labels frontend/dist/public-page-hit-labels.json
```

The command reads the stream and outputs only totals by allowed label. Use the
log transport to choose the time window. A repeat or a bot can count as a hit.
Requests served by an upstream cache can miss this nginx, and client-side
route changes count only if they request a new HTML document. Hit totals
measure requests. Keep them separate from consented PostHog pageviews and
sessions. NyxID sends no anonymous hit records to PostHog and does not import
or link them after opt-in.

## Operational analytics monitoring

The independently bound private job-health metrics listener reports
process-local counters. The optional vendor relay and authorized product
requests do not depend on scraping, alerting or reporting. These families
add no user, organization, client, provider, tier, credential, IP, route or
payload labels. Counters reset on restart.

`nyxid_analytics_enabled` is one when this replica initialized its vendor
relay. `nyxid_analytics_pipeline_total` has two streams, `pageview` and
`custom`, and the following fixed stages.

| Stage | Observation |
| --- | --- |
| `offer` | A browser pageview permission read marked with `X-NyxID-Web-Pageview: 1` passed all existing offer gates. The marker grants no authority. |
| `eligible_preference` | An unmarked preference read met the same gates. This can come from ordinary custom event admission and is a denominator for continued eligible browser traffic, without counting people or visits. |
| `received`, `rejected` | The authenticated relay decoded a typed envelope, and handler validation or session-proof checks may refuse it. Malformed envelopes, HTTP authentication errors and rate limits can stop earlier and appear in the HTTP relay operation family. |
| `admission_denied`, `admission_dropped`, `queued` | Device, account and stale-revision denials are counted separately from queue, bounded read or event construction failures. Queue success is counted once. |
| `dispatch_dropped`, `dispatch` | The final consent and durable dispatch checks gate the network attempt. |
| `accepted`, `http_failed`, `transport_uncertain` | The endpoint answered 2xx, answered another status, or the network result is uncertain. 2xx is HTTP acceptance. |
| `settlement_uncertain` | The dispatch receipt could not be settled in NyxID. This can overlap a successful HTTP response. |

Both offer stages apply only to pageviews. Received/rejected represent relay
ingress. Custom admission and dispatch also include existing server events.
Stages are observations of one process and must not be added to each other.
Queue and consent drops can be expected. Isolate delivery failures from
permission behavior during diagnosis.

[The alert rules and operator queries](../monitoring/README.md) use held
windows and minimum volume. They distinguish silence before requests reach the
API, rejection, admission loss, queue-to-acceptance loss and HTTP/transport
failures. Total producer loss requires at least 100 eligible unmarked reads and 20 custom
HTTP acceptances in 15 minutes, with zero marked offers and typed receipts.
The live eligibility signal remains available throughout a sustained outage. A quiet or disabled relay and absent scrape
series produce no traffic-based warning. Verify scrape health separately.
An informational 24-hour alert covers lower volume. It requires positive
eligible unmarked reads and custom accepts, zero pageview HTTP acceptances,
and an enabled deployment both now and near the start of the
window. The condition must hold for 30 minutes. Missing or disabled series
and quiet deployments do not qualify. Failed dispatches leave the absence
signal active. One pageview HTTP 2xx clears it. The warning-stage rules cover
higher-volume delivery failures.
An eligible read expresses permission, so the alert can also reflect
long-lived tabs with no completed navigation. The prior-day check establishes
earlier deployment observability, not continuity of scrapes.
HTTP acceptance cannot establish project arrival. Reconcile aggregate project
events after ingestion delay using a closed UTC window.

`nyxid_product_http_operations_total` counts response headers by registered
operation family and HTTP outcome. Operation groups cover registration,
verification, login, MFA, keys, connected services, MCP, proxy, inference,
assistant, SSH, nodes, approvals, organizations, billing and the analytics
relay. Unclassified API routes use `api`. Preflight and unmatched requests do
not populate these groups. A stream may fail after sending 2xx headers.
MFA challenges, protocol-level failures and application outcomes inside a
successful HTTP response require their own signals.

`nyxid_product_milestones_total` counts selected authoritative server milestones directly through the API
process handle, independently of optional analytics consent or HTTP request
lifetime. It records fixed categories, including persisted signup
and verification, issued human or separate Agent Key login, MFA outcomes, key
changes, committed service connections, MCP session start, SSH opening, node
registration and connection, approval decisions and proxy upstream outcomes.
Service connection milestones cover successful human and service-account
connect handlers. Credential updates and duplicate connections are excluded. Use the
existing assistant phase metrics for worker observations and the restricted
billing cohort report for actual funding and purchases. None of these
counters measure distinct customers or store visit history.

## Server configuration

`NYXID_TELEMETRY_DSN` selects the operator's PostHog ingestion project; `NYXID_TELEMETRY_HOST` selects its ingest host. The built-in default is `https://us.i.posthog.com`. `NYXID_SHARE_ANALYTICS` is an alternative operator configuration. Without a configured backend destination no product event dispatches. A configured destination never grants account or device permission. Public configuration may describe availability to clients; it supplies no consent authority.

`GET /api/v1/public/config` also has an optional `crash_diagnostics_offered`
discovery field, emitted only as `true` for a Global or Cohort diagnostics rollout
and omitted when Off or Killed. Its value starts false and comes only from process
memory on the public request path. A tracked worker evaluates rollout at startup
and every 60 seconds; local admin flag writes refresh it through cache invalidation
before returning (a maximum 200 ms read), while other replicas converge at their
next successful periodic evaluation. Read failures retain the last value. The
independent manifest worker keeps its 15-minute cadence.

The web consent banner queries preferences only when the diagnostics discovery
field is true, retaining the session cache. With the hint absent, product telemetry
keeps its first-time disclosure without any preference GET. Only the
authenticated preference response determines the person's real diagnostics offer
and consent. A Cohort non-member makes at most one cached GET per session and sees
no diagnostics banner. The public hint never grants capture authority.

Operators must establish their own deployed-provider register, disclosures, processing locations, retention windows, contracts and transfer arrangements. Source defaults do not prove legal roles, contracts or regional processing. Security logs and database/backups have separate retention arrangements.

## Erasure status

The current erasure draft uses `NYXID_TELEMETRY_ERASURE_DESTINATIONS`, an explicit JSON array of current and historical PostHog project APIs with personal API keys. Each entry contains `id`, an HTTPS-origin `api_host`, numeric-string `project_id`, and `personal_api_key`. Keys remain in runtime configuration; checkpoints retain destination identifiers and vendor person UUIDs. Registry identifiers cannot be rebound to a different project. Removing runtime credentials preserves the historical destination and leaves its jobs awaiting operator action.

The account workflow retains a parent intent even with no configured destination. A bounded resumable scan discovers legacy jobs, including completed children without parents. Parents fan out idempotently to retained destinations, and reopen when a historical destination is registered later. Completion is relative to that registry inventory; incomplete historical configuration cannot establish that all vendor data has been erased. Admin and self deletion enqueue centrally. Vendor dispatch waits until the local account is absent and no durable capture remains in flight or uncertain.

The worker looks up the person UUID, requests person deletion with `delete_events=true` and `delete_recordings=true`, and verifies a new asynchronous deletion-status record. Empty HTTP 202 means accepted, not completed. Previous completed status rows are not fresh evidence. Before accepting completion it looks up the distinct ID again; a recreated person reopens deletion. Leases use database time and a random fence; a worker can reclaim an expired lease, and stale workers cannot update checkpoints. Polling runs every 30 seconds in batches of at most 16. Failed operations use capped backoff up to one hour; uncertainty is retained rather than silently exhausted.

Analytics dispatch records durable intent before HTTP submission and settles successful provider receipt. Confirmed acceptance removes the per-event row and retains one account checkpoint, avoiding an unlimited accepted-event history. That checkpoint is not processing-drain evidence. Crash, timeout or an unconfirmed database settlement leaves uncertainty; elapsed time alone does not prove a provider discarded a request. The local `nyxid-server telemetry-erasure status` command lists bounded job and uncertain-dispatch status. `bind-person` supplies a historical vendor UUID; `attest-no-data` requires operator identity, evidence and a reason covering events and recordings as well as person lookup. `attest-dispatch-drained` reconciles an uncertain transport with evidence; `attest-account-drained` records provider processing evidence bound to the account's latest admitted generation before erasure resumes. Any later admission invalidates earlier processing-drain evidence. These actions record durable operator evidence and distinguish operator attestation from vendor-verified completion. An empty lookup by itself never proves historical deletion.

**Validation boundary:** this replacement is an unvalidated implementation draft pending Rust/MongoDB/vendor-fixture regressions. Its protocol follows the [PostHog deletion API](https://posthog.com/docs/privacy/data-deletion); a provider may process accepted capture asynchronously beyond transport acknowledgement. Operators must verify processing/drain and historical project coverage under the configured provider's actual contract. No universal external erasure deadline or provider guarantee is inferred from local HTTP success. Enqueueing or accepting a job alone is not completion.

Audit/billing evidence is retained under its integrity contract. No account-erasure task may add an unsafe audit TTL, scrub or re-sign historical chains. Changes to retention require preserving that integrity contract.

Dispatch reconciliation retains at most 32 unresolved requests per account. At that limit new product capture fails closed until existing requests settle or an operator records evidence; uncertainty is never discarded on lease expiry. Confirmed transport acceptance removes the per-event row and retains one account generation checkpoint. This bounds event-row growth while preserving provider-processing uncertainty.

A provider deletion status outside its documented `pending`/`completed` states, including an explicit failure, marks the destination job `operator_action` with a stable error code. The worker never reports that as accepted or complete. After investigating the provider, `telemetry-erasure bind-person` with the verified UUID, operator identity and evidence reference records reconciliation and starts a fresh request with a fresh status baseline. `attest-no-data` is reserved for independently evidenced absence, not a workaround for failure.

`monitoring.invocation_diagnostic` counts bounded secondary evidence returned by
explicit short-lived invocation-diagnostic handle redemption after eligible
failed service invocations. Its only event properties are the finite
`outcome`, `observation` and `assessment` enums described in
[SERVICE_MONITORING.md](SERVICE_MONITORING.md#automatic-failure-diagnostics).
It uses the same account/device consent gates as other product events; the
separate operational log counter and security audit do not depend on consent.

## Policy 2 crash diagnostics

[CRASH_REPORTING.md](CRASH_REPORTING.md) defines the closed schema, admission,
native buffer, private artifacts and fenced server exporter. Existing categorical
analytics remains policy agnostic. Diagnostics additionally requires policy 2 on
the account and device, serving `diagnostics:crash-reports` readiness and flag,
first-party human authority, device headers, and fresh revision checks on
admission and before export. DNT/GPC deny. Web and iOS report automatically;
Android reports **JavaScript errors and JavaScript fatal errors only**. Android
native JVM/NDK crashes are **not captured**.

Reports live in `client_error_reports` for at most 30 days; every read filters
expiry, and personal erasure removes owner-linked rows. Anonymous hourly
`client_error_report_counters` expire after 30 days. Raw messages, URLs, function
names, register values, credentials and request metadata are excluded. iOS's
protected on-device raw file can contain registers until next-launch processing;
all raw-file branches purge it. The sanitized consent-bound mobile buffer has
three records / 256 KiB / 24-hour limits and is purged on authority loss.

Before enabling Sentry export the owner must accept the erasure approach:
**separate web/mobile projects**, **project retention ≤30 days**, **Prevent
Storing of IP Addresses enabled**, and **server-side data scrubbing enabled**.
Vendor events carry no account/user/IP/UA/cookie identifiers. NyxID's local rows
are the only event-to-person link and personal erasure deletes them. Exported
events expire under vendor retention; no supported per-event deletion guarantee
is assumed. These deployed operator settings require direct verification.

Withdrawing permission stops new reports and pending exports; reports NyxID has already received remain for up to 30 days unless the account is deleted, and exported vendor copies expire under vendor retention.

Crash permission responses distinguish definitive denial from unknown status.
Timeout, lookup failures and unserving readiness pause client capture without
purging pending mobile records; 13401 also pauses. A failed linearizable consent
read remains unknown: ingestion and policy-2 acknowledgement return transient
503 `security_readiness_unavailable`, and export stays pending with a short
`consent_unknown` backoff. Only a successful consent read can establish denial.
A restore timeout with no known account pauses; a later same-account restore
can resume. Invalid or expired mobile records are rejected individually by their
capture time, keeping the binding and other records. Envelope-less 4xx responses
pause and retain records; only a numeric NyxID error envelope can reject one. Definitive not-offered/13400,
withdrawal, logout and account switch purge. Export interval zero stores new
rows as disabled and never works existing pending rows. Release-version counts
include only identities verified by `client_release_registry`; unknown store
builds appear separately until an administrator registers them.

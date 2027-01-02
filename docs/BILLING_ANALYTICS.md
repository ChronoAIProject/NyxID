# Configurable billing analytics

The existing `/admin/usage` page contains Dashboard, List, and NyxBot tabs.
Dashboard uses Recharts 3.8, the visualization library already used by NyxID, with an Operations
grid and multiple private saved views. List reuses the existing service,
credential-class, and user ranking tables. Dashboard and List share service, acting-user,
billing-account and time-range filters directly below the Usage heading, above
the tabs and summary. **Users** selects request actors; **Users / organizations**
selects billing owners. Organization selection does not include all activity by
its members: platform-key requests bill the acting person. Choose the last
24 hours, 7 days, 30 days, or a custom UTC range. There is one Usage navigation entry;
`/admin/analytics` redirects to it.

NyxBot shows assistant activity, turn outcomes, and reply feedback using the same
chart styling. Its date range and feedback filters are independent of the billing
workspace. Admins, operators and Usage Viewers can read metadata; thread
previews require Admin or Operator. See the
[NyxBot activity contract](chat/08-nyxagent-engine.md#admin-nyxbot-activity) for
metric definitions, endpoint bounds, and feedback semantics.

## Grant credits: granted and used

Dashboard and List show **Grant credits** above their usage views. Granted is
credits actually issued; Used is grant-funded consumption during the same
selected UTC window. These are period flows, not a cohort utilization rate or a
remaining balance: consumption can come from older grants and exceed issuance.
The daily chart compares both flows and has an accessible exact-value table.
Collapsed copy identifies its scope: time and billing-account filters, all
services. The Account / Service breakdown starts collapsed.

`GET /api/v1/admin/usage/free-grants` retains `require_admin_usage_read`
authorization. It accepts only `period` (24h/7d/30d), `from`/`to`, `owners`
(billing-account UUIDs), and independent one-based `page` and `service_page`
(1–100000, default 1). Unknown parameters are rejected. The positive UTC window
is at most 31 days, with inclusive start and exclusive end. Acting-user and
service filters do not apply. Service selection in the disclosure changes the
breakdown, not the report's filter or overall granted amount.

One bounded snapshot aggregation reads the immutable billing ledger. Legacy
`grant_issued` and `grant_consumed` events use integer micros when present,
otherwise whole-credit amounts. Exact v2 issuance counts the credit to
`platform:promotions`. Consumption counts the credit to `grant:{reference_id}`
and subtracts returns debited to that account on their posting day. Net
usage can be negative in the total or any breakdown.
Wallet usage, allowance units, expiry, revocation, top-ups,
pending/unledgered grants and future schedules are excluded. Scheduled issuance
counts once through its existing journal deduplication identity. Financial
ownership comes from ledger `owner_id`; no membership expansion participates.
Personal, organization and historical deleted accounts remain separate.

The response retains exact decimal `issued`, `grants`, `total_accounts`,
`accounts`, `page`, `per_page`, `window` and `generated_at`, and adds:

- Exact decimal `used` globally and on each account row. Accounts include
  issuance-only and usage-only owners. They sort by issued descending, used
  descending, then owner ID ascending.
- `services: [{ service_slug, used }]`, `total_services` and `service_page`.
  Services report actual grant-funded usage only, sorted by used descending
  then slug ascending (null first on ties). Null identifies historical usage
  without a recorded service. Universal and multi-service grants are shared
  credits; no per-service issuance allocation is inferred or duplicated.
- `interval: "day"` and `trend: [{ start, end, issued, used }]`. UTC daily
  buckets are clipped to the effective window, include empty days as zero,
  and are bounded to at most 32 buckets for a 31-day window.

Both breakdowns return at most 50 rows. Totals, account/service counts and trend
cover the full filtered population on every page. All money uses exact
Credits/Decimal128; the chart converts values only to draw coordinates, while
tooltips and chart data retain exact strings. Identity labels are resolved only
for the loaded accounts. Existing ledger event/date/owner indexes bound the
match; database execution has a 20-second maxTime and an outer 22-second deadline
(timeout code 12200). The facets share one snapshot, so paging never changes
which population contributes to a response's totals.

Paging either breakdown pins the effective window and preserves independent
positions. Polling can refresh that fixed window; explicit Usage Refresh resets
both pages and resolves a new current relative window. The UI labels stale
refreshes and shows readable UTC boundaries. Authorization loss clears totals,
chart data and breakdown details. The report is absent from the NyxBot tab.

## Observed usage cohorts

`GET /api/v1/admin/usage/cohorts` is a restricted read using the existing
Admin, Operator, or Usage Viewer authorization and privileged-session checks.
It accepts no query filters and responds with `Cache-Control: no-store`. It
reads one bounded MongoDB snapshot, with a 20-second database maximum, a
22-second query deadline, at most 20,000 cohort owners and one concurrent
report per API process. Contention returns 429 with a retry delay, exceeding
the owner limit returns 409, and deadline expiry returns 503. There are no account drill-downs or
identifiers in the response.

The report requires no new index at API startup. On large deployments an
operator may evaluate an index on `users.created_at` using the query plan and
normal database change procedures. The same deadline and owner limit apply
with or without that index.

The report uses the most recent UTC Monday-to-Monday creation cohort with
14 complete follow-up days for every entrant. It includes currently active
personal and organization owners, using the model default for legacy documents
without an account type. It excludes
deleting accounts and legacy admin/operator flags, and keeps personal and
organization aggregates separate. The week starts at most 28 days before the
report, within the meter's normal 30-day minimum raw retention. Current
owner status, late financial corrections and missing or unmetered activity
can limit coverage. No live product audit rows or optional PostHog events
supply inputs.

- **Observed activation and retention.** The first positive, forwarded,
  finalized core platform meter row before day 7 is observed activation.
  Another qualifying row during days 7 through 13 is observed repeat usage.
  The report excludes guest, failed and explicitly incomplete pooled attempts,
  passive runtime allocation and resale rows. A historical finalized row
  without a transport completion flag describes metered activity, so it
  cannot certify an entire streamed product response. For a person, both
  actor and financial owner must match. For an organization, it counts
  activity billed to that organization and does not copy events or payments
  to members.
- **Funding.** Settled grant or allowance consumption is free-funded usage.
  Positive settled wallet funding is wallet-funded usage. Both types produce
  mixed funding. Missing or ambiguous rows yield unknown if no funding is
  established. A `_with_unknown` suffix preserves known funding when other
  qualifying rows are ambiguous. A wallet debit alone cannot establish where the owner's credits
  originally came from. Wallet existence, plan, default Lago subscription,
  and promotional issuance alone do not classify actual usage.
- **Purchase and conversion.** Count evidence once per financial owner using
  Stripe purchase settlement or a Lago paid-credit receipt dated inside the
  follow-up window. Stripe requires a matching live purchase, credit
  availability and net retained payment with confirmed reversal totals.
  Test-mode purchases are excluded. A verified full refund or full-amount
  adverse dispute is reversed. Partial losses or unresolved credit reversals
  without a confirmed net amount are pending. Refund and dispute amounts
  may overlap, so the report requires independent evidence of a full
  reversal and keeps ambiguous combinations pending. Closing an inquiry
  by itself does not reverse a payment. Legacy and
  v2 Lago `wallet_credited` receipts establish provider-reported credit
  evidence only. They can be delayed, duplicated or missing, and their
  balance snapshots have no revenue meaning. Checkout initiation, opening
  balances, grants and subscription IDs are excluded. The conversion
  classification compares early first usage with the earliest qualifying
  ledger payment observation, independently of the strongest purchase
  evidence label. No observed purchase means the report lacks qualifying
  evidence for that window. It does not establish a free customer.
- **Suppression.** Each output cell is a disjoint intersection of owner kind,
  activity, funding, purchase and conversion. Counts below ten distinct
  owners are omitted. Returned counts are rounded down to a multiple of ten.
  No marginal counts, population totals or overlapping filter slices are
  published, so the response cannot expose a suppressed cell by subtraction.
  Cells can be absent because of limited volume. Use the output as bounded
  aggregate evidence, with no attempt to compute exact population rates
  from partial cells.

The report is read-only for meter, ledger and payment data. It does not write
analytics records or send information to PostHog.

## Design and library decision

Fable 5.1 was consulted on 2026-09-23 using a tool-free consultation. It recommended
Recharts for its declarative pie, bar, line, and composed charts, and advised against
introducing visx for these conventional, bounded reports. visx is suitable when
custom geometry or interaction justifies owning scales, axes, tooltips, legends,
and accessibility. Recharts fits this report's small bucket counts and existing
React integration without a second visualization dependency.

Three layout approaches remain available in the automated design fixtures. The live
Dashboard uses Operations, preserving panels from previously saved layouts:

- **Overview**: GA-inspired summary metrics, prominent trend, service mix, and ranking.
- **Operations**: Grafana-inspired compact grid with six starting panels, a connected
  summary strip and standard NyxID dashboard cards. Each panel has
  independent metrics, chart types, breakdowns, and Top 5/10/20 controls. Add,
  duplicate, remove, resize, and reorder panels. The grid adapts from one column
  on phones to two columns, then a maximum of three columns. Drag a header handle
  to reorder; Space, arrow keys, and Space provide the keyboard equivalent.
  Move up/down buttons remain available. Drag the lower-right grip to resize
  width and chart height; arrow keys on the grip do the same. Both grips appear
  on panel hover or keyboard focus and remain visible on touch screens. The
  editor also offers one-, two-, or three-column widths and Compact, Standard,
  or Tall chart heights. Order and sizes autosave with the workspace and are
  included in named views. Legacy `wide` panels remain full width.
- **Explorer**: PostHog-inspired query controls beside a large visualization and
  accessible data table. Turn the current exploration into an Operations panel.

The templates use the existing NyxID typography, colors, density, and light/dark
themes from DESIGN.md. They are starting configurations, not separate applications.
Existing saved workspaces keep their panels and filters. The live page uses the
Operations grid; the layout selector is confined to the design fixtures.

All three layouts share the chart treatment in `visualization.css` and the Recharts
renderer. Following the Genex and LabsAI references, the two leading trend curves
use vertical color-to-transparent area gradients beneath crisp strokes; remaining
series use finer lines to avoid overlapping fills obscuring the trends. Twenty
theme-aware category colors cover Top 20 views, with a neutral Other series.
Ranking bars use a restrained horizontal gradient. Combined charts use muted tonal
stacked bars and a lavender request line. Donuts use slim tonal segments. Grid lines
are quiet and legends use small color dots. Hover markers and tooltips expose exact
values; unknown costs still leave gaps. Every gradient is scoped to its chart
instance so duplicated panels render independently.

Sandbox CPU, memory and disk corrections can land on a later UTC day.
A day with only a return has negative units and costs, including wallet and
grant shares. Counts of requests, events and tokens remain nonnegative.
The web client checks known count units in quantity maps, chart totals,
points, series and slices. It accepts signed values for Sandbox units,
costs and unfamiliar units so a new unit can appear before a client update.
Each period, service and account includes those signed amounts in its net
total. A pie with a negative category displays horizontal bars for that
response. Combined charts stack positive and negative bars separately.
A return counts as activity even when net usage is zero.

Panels retain NyxID's shared card background, text, border, radius, shadow, and
heading styles in both themes. Chart colors cannot recolor cards, headers, or
controls. The same rendering applies to existing views, new panels, and all three
layout fixtures. Chart styling does not change settlement or underlying values.

## Implementation plan and acceptance criteria

1. Extend the existing bounded rollup reporting engine to retain UTC time buckets
   for analytics queries, preserving raw-edge, pending-tail, and snapshot behavior.
   Distinguish actor filters from billing-owner filters. Rank complete populations
   on the server; never derive analytics from a page of the usage ranking.
2. Add an authenticated private workspace store with structural validation, bounded
   configurations, and revision-based conditional writes. Autosave the working
   draft; explicitly save named views so exploring does not overwrite a saved view.
3. Build one Recharts renderer and panel specification, then the three layouts.
   Each panel chooses its measure, breakdown, chart, and aggregate/Top 5/Top 10/Top 20 view.
   Label credit units and UTC buckets. Unknown costs remain gaps or unavailable
   values; combined charts label each axis. Every chart has a data table.
4. Use authenticated usage and workspace APIs for all normal previews. Keep
   deterministic fixtures restricted to the browser-test server. Wire analytics
   into admin navigation and billing.
5. Review the implementation directly, test real Mongo aggregation and concurrent
   persistence, run frontend tests/build/lint, and exercise all samples at desktop
   and mobile sizes. Fix findings and rerun affected verification.

Shared dashboards and arbitrary query languages are outside
this design. Private views contain settings only; all usage reads retain their
server-side authorization. Financial settlement and wallet mutation are unchanged.

## Run the unified Usage page

Start a backend built from this checkout with a reachable MongoDB 8 replica set
and the configuration described in [ENV.md](ENV.md). An older backend can serve
`/health` successfully while lacking the analytics endpoints or having lost its
database connection. Verify `/api/v1/public/config` responds and an unauthenticated
`/api/v1/users/me` returns 401 promptly before opening the frontend.

From `frontend/`, explicitly point Vite at that backend. For example, with the
backend on port 4630 and its `FRONTEND_URL` set to `http://127.0.0.1:4628`:

```sh
BACKEND_URL=http://127.0.0.1:4630 FRONTEND_URL=http://127.0.0.1:4628 \
  npm run dev -- --host 127.0.0.1 --port 4628 --strictPort
```

Open `http://127.0.0.1:4628/admin/usage` and sign in as an admin or operator
on that backend. Dashboard and List use the same real usage data and selected filters. Existing
saved settings are restored.
An empty local database shows empty usage states. Verify a layout or time-range
change survives reloading the page to confirm database-backed persistence.

The isolated local review instance at `http://127.0.0.1:4628/admin/usage` can also
be populated with explicitly requested seed records. Its ignored
`.context/local-analytics/seed-usage.cjs` script is restricted to the local preview
database, requires billing to be disabled, uses existing catalog services, and
inserts finalized reporting history. Reruns preserve existing and folded rows
and add missing hours through the current hour. The local launcher performs this
refresh on startup so short relative windows stay populated after a restart.
The launcher sets `VITE_USAGE_SEEDED=true` to show a development-only “Local seed
data” note. `seed-report.json` records the generated range and expected totals.
These records exercise the real reporting APIs and saved workspace, including
Dashboard/List filter parity; they are not a frontend response fallback.

Normal development and production never automatically substitute generated usage. API failures
show errors; empty windows show empty states. All values come from the current
usage contract: costs, requests, tokens, quantities, and active identities. The
references supply visual direction only; their health scores, portfolio values,
percentage changes, and other unrelated metrics are not copied into billing.

The existing Card, Button, Select, Input, Popover, and other shared UI primitives
supply the platform styling. The time-range label and selector sit on a single line
within the filter toolbar; controls wrap as groups on narrow screens. Filter pickers
hold draft selections until Apply; Cancel and dismiss leave applied filters intact.
Applied selections are displayed below the controls using the audit log's shared
`DataTableFilterChips`. Each chip can reopen its picker or clear its filter group.
Names resolve independently of the search results, including after reload. The
custom time range starts with the currently selected relative window.

Acting-user and billing-account filters include service accounts by their full
configured names. List identities, chart slices and series, and admin audit-log
subjects resolve people and organizations from `users` and service accounts from
`service_accounts` using batched, projected reads. Deactivated service accounts
still resolve for historical reports. Names are current display metadata; the
stored UUIDs, usage attribution, and audit-chain entries are preserved. Missing
identities retain the existing unknown-user or UUID fallback. Audit substring
search and User ID filters continue to match stored IDs.

Synthetic data is restricted to `import.meta.env.DEV && import.meta.env.MODE ===
"test"`. Playwright launches Vite with `--mode test` and exercises its fixtures at
`/admin/usage?mock=1&sample=overview|operations|explorer`. The test fixture banner
labels those values as synthetic. The normal preview server does not import the
fixture renderer. The production build assertion rejects the fixture-data markers.

## Workspace behavior

The Usage heading and Dashboard, List and NyxBot tabs remain available while the
workspace loads or fails. Initial loading and retryable errors occupy the workspace
panel. A background refresh retains the loaded workspace and unsaved edits,
including after a refresh error. NyxBot remains accessible independently of the
billing workspace request.

Filters and time ranges belong to the persisted workspace. The URL retains the
active tab and List sorting/pagination; obsolete time/user/service parameters are
removed so the address does not disagree with the saved filters.

The active draft autosaves after 600 ms of inactivity, including filters, layout,
panel order, widths, heights, intervals, titles, measures, metric units, chart types, breakdowns, and
Top N selections. Saving a named view makes a separate snapshot. Loading and
exploring that view changes the draft; **Update saved view** explicitly replaces
the snapshot. **Save as new view** creates another one.

The server stores one `usage_workspaces` document per authenticated admin,
using the admin UUID as `_id`, a BSON `updated_at`, and a revision. A write must
match the previous revision. Stale writes return HTTP 409; the workspace offers
retry, reload saved, and keep my changes after fetching the current revision.
Autosaves are serialized so a slow request cannot discard subsequent edits.

Unsaved edits have a per-tab session backup and a user-scoped browser recovery
copy. A completed save only clears recovery data it owns. When a recovered draft
has a stale revision or an incomplete time range, the dashboard renders the
server's saved view and preserves the draft without autosaving. **Use saved view**
dismisses that recovery copy; **Restore recovered draft** loads it using the
latest server revision. Editing stays disabled until either choice, and an
incomplete restored range must be completed before queries or autosaves resume.
Valid drafts with a matching revision recover automatically. Browser storage
failures are visible. Admins can save settings; operators can explore
usage but cannot write workspace settings, following the existing admin-write
policy. Other users can read the admin usage APIs (not save workspaces) only
through a role carrying `nyxid:admin:usage:read`, such as the seeded Usage
Viewer role; see `docs/BILLING_UI_GLOSSARY.md#admin-usage` for what they can
see.

## Insight controls and valid data

The September 25 refinement follows PostHog's separation of measure, breakdown,
time interval, visualization, and filters ([Trends documentation](https://posthog.com/docs/product-analytics/trends/overview)).
It uses the existing billing report contract rather than adding product-event,
session, funnel, or retention data. Fable 5.1 reviewed that contract in a tool-free
consultation; the implementation lead checked its recommendations against the
actual reducers and reviewed the implementation directly.

Each trend panel offers Auto, Hourly, Daily, Weekly, and Monthly intervals. Auto
retains the existing behavior: hourly through 48 hours, daily beyond that. Weeks
start Monday at 00:00 UTC and months start on the first. A custom window remains
bounded to 31 days, allowing at most 745 hourly buckets and 11 series; no interval
is silently changed. Calendar buckets intersect the selected, end-exclusive window.
Partial axis labels carry an asterisk; tooltips and data tables state the actual
included UTC range.
Totals, filters, and whole-window Top N membership are independent of the interval.

| Available measure | Meaning |
| --- | --- |
| Requests | One count from the primary platform metering record; component and resale rows do not count again. |
| Billing events | Metering records; one request can generate several. |
| Total, input, output, cache-read, cache-write tokens | Provider-reported token fields on the primary record. Total is input + output; caches may overlap and are not added again. |
| Image input/output tokens | Provider-reported image subsets of input/output. These remain included in Total tokens and are never charged as an additional token class. |
| Billed units | The selected metered quantity: requests, tokens, input/output/cache tokens, bytes, or images. Billed input can differ from provider-reported input. |
| Gross, wallet, grant, allowance cost | Exact decimal-credit strings; legacy micros are aggregate display projections. These are usage costs, not fiat revenue or wallet balances. |
| Exact-cost, legacy, uncosted events | Cost provenance counts. Legacy and uncosted can overlap; they are not three mutually exclusive shares. |
| Active users and services | Existing distinct whole-window totals in the summary. Do not sum distinct counts across groups or periods. |

Hover, keyboard-focus, or tap the summary token value to see exact input + output
arithmetic and recorded image/audio subsets. The summary keeps its existing metric
picker. Selecting Total alongside other token fields still shows Total, without
adding overlapping input/output/cache counts. Custom selections without Total
show their arithmetic and explain that caches can overlap input.

Image subset capture supports OpenAI-style image token detail fields and Gemini
IMAGE modality token counts. On OpenAI-compatible Images generation/edit/variation
responses and image completion stream events, reported output tokens describe image
output; input uses the provider's explicit image detail. Image counts are separate
units and are never converted into tokens. The additive `image_tokens` meter field
and `image_input_tokens`/`image_output_tokens` analytics measures follow the audio
observability path through crash recovery and hourly/daily rollups. Only the primary
platform row contributes those token measures. Covering indexes advance to v6,
created before the matching v5 definitions are retired.

Previously stored records and older backends lack image subsets. Their overall
input/output totals are preserved, and the UI does not infer a missing image
breakdown. New image details require the updated backend; a local frontend using
the production backend can show only the fields that backend already returns.

Panels can break down by service, model, acting user, billing account, or credential class.
Credential classes use the same names as the platform's List view. Service/user/
account legends support drilldown using the shared filters; models and credential classes
are reporting groups without an identity-filter action.

Each panel exposes a **Group by** selector. For example, filter to Chrono LLM
and choose **Model** to inspect its recorded model usage. New workspaces include
a **Tokens by model** panel; saved workspaces keep their existing panels.
Identical recorded model IDs combine across services (for example, Chrono LLM
and direct DeepSeek usage); distinct aliases remain separate. Service, actor,
billing-owner, and time filters apply before this grouping.
Model grouping reuses the pricing-model / provider-reported-model projection
described under [NyxBot model usage](#nyxbot-model-usage), without changing rates
or Lago events. Missing model identities appear as **Unattributed**; history is
not backfilled. Real models named Other or Unattributed receive a `(model)`
suffix so they remain distinct from the aggregate and missing-value buckets.

Safe future derived measures include cost per request and tokens per request,
calculated from matching populations with a null result for zero denominators.
Cost coverage must account for overlap between legacy and uncosted counts.
Cache-hit rates require provider-specific accounting. Recorded model identities
do not establish the resolved provider, fallback, or revision; those details
require an upstream reporting contract.
Agent/API-key and route breakdowns require a review of retained rollup dimensions.
Latency percentiles, HTTP error rates, funnels, retention, and fiat revenue need
additional reporting inputs and are not offered as fabricated metrics.

The drag implementation uses dnd-kit with pointer and keyboard sensors. It stores
ordered panels and spans, preserves DOM order, and never uses dense grid packing.
Cards stay in place while dragging, with an outline on the drop target, so mixed
widths do not distort the grid preview. Dropping commits the new order.
Widths collapse to fit smaller screens. Recharts continues to own visualization;
tooltip item colors are explicitly themed because its default black item color
does not inherit the tooltip container color. Axis text uses theme foreground,
and the pale light-theme series have been strengthened. Browser tests measure
tooltip and axis text contrast in both themes and require at least 4.5:1.

## Template contract

`newView` and `newPanel` in `frontend/src/lib/usage-analytics.ts` define the three
starting templates. `frontend/src/schemas/usage-analytics.ts` validates the
shared contract. Adding a template means supplying another configuration for the
existing workspace and renderer. For example, this is a valid new workspace
request for a combined Top 5 service-cost chart:

```json
{
  "revision": 0,
  "config": {
    "version": 1,
    "draft": {
      "id": "ec35002b-a14f-4356-a789-12063eab943d",
      "name": "Weekly service spend",
      "layout": "operations",
      "filters": {
        "period": "7d",
        "from": null,
        "to": null,
        "services": [],
        "actors": [],
        "owners": []
      },
      "panels": [
        {
          "id": "7b8e9c76-e564-4e50-b953-d4fc97fb3b84",
          "title": "Service spend and requests",
          "chart": "combo",
          "measure": "cost",
          "metric": "tokens",
          "breakdown": "service",
          "top": 5,
          "wide": true
        }
      ]
    },
    "saved_views": []
  }
}
```

Use the revision returned by GET or PUT for subsequent updates. `chart` accepts
`line`, `bar`, `pie` (rendered as a donut), or `combo`. Measures are `cost`,
`requests`, `total_tokens`, `quantity`, `wallet_cost`, `grant_cost`, and
`allowance_cost`. `quantity` selects an existing billing metric through `metric`.
Breakdowns are `service`, `model`, `user` (request actor), `owner` (billing account),
or `credential_class`.
`top` is 0 for aggregate, 5, or 10. Combined charts show the selected measure as
stacked bars and requests on a labeled right axis; requests alone use a single
axis. Standard-width panels follow their layout's grid; full-width panels span it.

## API and reporting semantics

| Endpoint | Behavior |
| --- | --- |
| `GET /api/v1/admin/usage` | Existing List report, including the same optional `services`, `actors`, and `owners` multi-selection filters. |
| `GET /api/v1/admin/usage/analytics` | Query a bounded usage snapshot; returns totals, UTC buckets, globally ranked slices and series, units, and freshness. |
| `GET /api/v1/admin/usage/analytics/batch` | Query up to 12 panels for one shared window and filter selection; runs one snapshot aggregation per distinct effective bucket interval and returns shared `window`, `freshness`, and `results` in request order. |
| `GET /api/v1/admin/usage/identities` | Actor/owner picker options (`kind=actors` or `kind=owners`, `search`) or labels for saved filters (`ids`, at most 100); returns id, label and detail only. Usage-only readers are limited to identities recorded in the usage rollups (new usage appears after the next rollup sweep). |
| `GET /api/v1/admin/usage/workspace` | Read the authenticated user's private workspace and revision. |
| `PUT /api/v1/admin/usage/workspace` | Validate and conditionally save the authenticated admin's workspace. |

Analytics accepts `period=24h|7d|30d` or RFC 3339 `from` and `to`, plus optional
comma-separated `services`, `actors`, and `owners`. `measure`, `metric`,
`breakdown`, and `top` match the panel contract. The batch endpoint accepts the
same window and filter parameters plus `panels`, a comma-separated list of 1 to
12 panel specifications encoded as `measure:metric:breakdown:top[:interval]`
(omitting `:interval` uses `auto`), and rejects unknown query parameters. Each
entry in `results` has the exact same shape as the single analytics response,
and panels sharing an effective bucket interval evaluate against one shared
snapshot aggregation. `actors` and `owners` are separate
UUID filters combined with AND. Owners can be personal or organization accounts.
Service filters accept catalog IDs or slugs. The service picker lists the visible
active catalog; chart legends also support filtering historical service identities.

Windows are positive, at most 31 days, and end-exclusive. Auto uses hourly buckets
for windows up to 48 hours and daily otherwise; panels can explicitly choose
hourly, daily, weekly, or monthly buckets. Relative windows follow the existing
usage report's hour-aligned start. Partial first/last buckets contain only usage
within the requested window. Hourly charts use hourly summaries even when daily
rollups are available. The engine combines folded summaries, raw boundary rows,
and pending rows under the existing snapshot and timeout rules.

Ranking uses the complete selected population. Top 5/10 plus Other keeps the same
groups throughout a time series. Empty buckets are zero; cost buckets or groups
containing unpriced usage are unavailable, and line charts leave gaps. The UI
reports unknown-cost coverage and historical cached-rate estimates. Credit values
use exact decimal strings for totals and labels; only chart coordinates convert to Number. Duplicate display names and real
entities named Other are disambiguated in both slices and series.

There is no fixed panel-count limit. The server limits each filter to 20 values,
each analytics batch request to 12 panels, each workspace to 20 saved views and
1 MiB of configuration, and titles to 100 UTF-8 bytes. The frontend shows
validation feedback if the overall configuration exceeds that size. Dashboard
views load all panels and the summary through batched requests (deduplicating
identical panel specs and splitting only above 12 distinct specs per request),
and analytics queries do not refetch on window focus; identical queries share
cached results and Refresh invalidates them. Charts mount as their panels
approach the viewport, and Operations uses CSS content visibility to avoid
rendering offscreen contents. Queries use the existing 20-second database
deadline and an outer timeout. Errors are shown per panel with a retry action.
Every chart includes a table with its plotted values and units.

## Verification

The implementation is exercised with real MongoDB 8 aggregation tests for Top N,
Other, actor/owner separation, selected services, unknown costs, grouped time
series, raw edges, and hourly/daily rollup parity. Workspace tests cover private
ownership, concurrent revision writes, BSON timestamps, validation, and
admin/operator/user authorization. Large-board tests accept 1,000-panel
configurations, persist 40 panels through MongoDB, and reject configurations
exceeding the overall size bound. The existing admin usage regression suite is
also included; its two large performance benchmarks remain opt-in.

Frontend tests cover canonical query keys, units and custom ranges, Unicode panel
duplication, actual sample filtering, autosave races, per-user/per-tab recovery,
conflicts, and operator behavior, plus existing billing and usage-page regressions.
The Playwright flow exercises all templates, named save/reload, filters, Top N,
chart changes, panel duplication, and the Explorer-to-Operations action. Three
additional browser cases check mobile rendering and horizontal overflow. Another
adds and restores 18 panels and checks that charts load as they enter view. A live-path
case verifies rendering from intercepted API responses, inline time-range controls,
and an API error without a synthetic-data fallback. Desktop
screenshots were reviewed in both themes. Production build, mock-footprint check,
targeted lint, Rust formatting, and whitespace checks are part of the final gate.

The September 25 verification passed 17 analytics/usage tests, 5 workspace tests,
33 targeted frontend tests, and all 12 Playwright cases. Calendar tests cover
leap years, a 31-day window touching three months, end-exclusive boundaries,
token classes, and matching raw/folded totals. Browser tests cover pointer and
keyboard reordering, mixed panel widths, cancellation, saved sizes and intervals,
and measured text contrast in both themes. Production builds, the sample-footprint
assertion, targeted frontend lint, Rust formatting, and `git diff --check` passed.
The two existing opt-in large aggregation benchmarks were not run.

The seeded local preview also passed real-browser sign-in, all six populated
panels, filtered Dashboard/List parity, light/dark and mobile rendering, and a
named-view/filter/panel save-and-reload check. Its generated requests span eight
catalog services, 12 demo people, and three demo organizations. The latest live
check used an isolated review account and verified database persistence of drag
order, width, height, and interval; all four intervals returned the same input-token
total. The browser reported no JavaScript errors or failed authenticated API calls.
An idempotence check inserted zero seed rows on rerun.

Relevant commands from `frontend/`:

```sh
npm test -- src/hooks/use-usage-workspace.test.tsx src/hooks/use-usage-analytics.test.tsx src/lib/usage-analytics.test.ts src/pages/billing.test.tsx src/pages/admin-usage.test.tsx src/pages/admin-usage.router.test.tsx
npx playwright test e2e/billing-analytics.spec.ts
npm run build
```

Backend tests require `NYXID_TEST_DATABASE_URL` pointing at a disposable MongoDB 8
replica set. From the repository root:

```sh
cargo test -p nyxid --bin nyxid-server services::admin_usage_service::tests --no-default-features
cargo test -p nyxid --bin nyxid-server usage_workspace --no-default-features
```

Exact accounting (0.34.0): cost analytics expose `exact_value` and `exact_total` as
additive strings. Hourly/daily buckets sum Decimal128 credits, converting legacy
integer micro measures before each increment. Totals truncate only when producing
legacy integer response fields. Sorting uses exact values; chart labels retain
decimals and tiny nonzero costs remain visible. See BILLING_EXACT_ACCOUNTING.md.

Exact monetary BSON keys have no `_micros` suffix and store Decimal128 credits.
For mixed historical data, normalize each amount before summing (the backend's
`credit_expr` helper generates the same expression). For example:

```js
{ $ifNull: ["$funding.total_charge", { $cond: [
  { $eq: [{ $type: "$funding.total_charge" }, "missing"] },
  { $divide: [{ $toDecimal: { $ifNull: ["$funding.total_charge_micros", 0] } }, 1000000] },
  null,
] }] }
```

Exact keys take precedence, including explicit null. Numeric legacy `*_micros`
values always use microcredits, including Decimal128 query mirrors.
Rollup `legacy_grant_cost` replaces legacy integer `legacy_grant`.

## NyxBot model usage

The NyxBot tab at `/admin/usage` adds cost and traffic reporting to the existing
activity, outcomes, and feedback views. The whole tab, including
`GET /api/v1/admin/assistant/model-usage`, `/analytics`, and `/feedback`, has the
same read access as the rest of Usage: admins, operators, and holders of
`nyxid:admin:usage:read` (such as the Usage Viewer role). It uses the tab's
positive UTC window of at most 31 days.
An exact `model` filter (trimmed, case sensitive, 1–256 characters) or
`unknown_model=true` applies to the entire billing/traffic snapshot and account
rankings. Missing, empty, and whitespace-only recorded models share the unknown
bucket. No string is reserved as an unknown sentinel. Model names are stored
billing identities, which may be request aliases; they do not assert a resolved
provider model. Conversation settings and transcript length are never usage
sources.

The pricing `model` on a usage row is the request model when the ingress already
knows it (the `/llm` gateway and Codex translation); it selects model-specific
cached rates and is sent to Lago. Proxy, node, service-pool and MCP inference
settlements also record `reported_model`: the model the provider reported in the
response that carried the usage (OpenAI/xAI `model`, Responses API
`response.model`, Anthropic `message.model`, Gemini `modelVersion`), written on
every row of the request. It is observability only: it never selects a rate, is
never sent to Lago and is not part of ledger entries. Reports group by the
pricing model, else the reported model; legacy-cost rows (estimated from a
model-keyed cached rate) keep their pricing model alone. Only plain identifiers
of at most 128 characters (ASCII letters, digits and `-._:/@+`) are recorded.
Rows settled before this capture stay in the unknown bucket; there is no
backfill because no model was stored. Upgrade every replica: rows settled or
folded by an older replica are reported without the reported model.

The response reuses the journal-validated reporting engine: raw boundary hours,
unfolded tail, hourly summaries, and daily summaries have the same pricing and
primary-row counting rules. Exact credit strings preserve twelve fractional
digits. Missing historical prices yield unavailable costs or a known subtotal
with `unknown_cost_events`; they never turn an unpriced event into free usage.
Known exact funding survives an unavailable legacy rate even inside the same
actor/owner/service/model/key group. The new `ModelStats` DTO contains only
computed requests, events, token measures, price-coverage counts, and exact
costs, avoiding unsupported quantities, distinct counts, and duplicate legacy
money projections.

Model requests and tokens count the primary platform row only. Component and
resale rows contribute their independent charges without copying request/token
counts. Total tokens equal provider-reported input plus output. Cache read and
write can overlap input; audio/image tokens are reported subsets. The cost scope
is the charges attached to model executions, including wallet, grant, allowance,
and independent resale charges. NyxAgent orchestration and ordinary tools have
separate excluded cost/request totals, so a parent aggregate token report cannot
be added to its provider children as another model execution.

One report snapshot returns full-period Top 20 models, their daily UTC series,
and summed Other; full-period membership stays fixed across days. Charts separate
credits, requests, and tokens, with exact daily tables and exact tooltip values.
The Top 10 billing accounts are ranked across the complete server population by
known gross cost, requests, then account identity. Each selected account has its
own Top 20 model breakdown and an exact summed Other row; remaining accounts
have a summed Other total. Null cost sorts below a known zero, and partial cost
can affect ranking. Exact model search reaches models outside the Top 20. These
NyxBot model filters are independent of the generic workspace's `model` breakdown.
`services` ranks the same model population by inference service (`service_id`
and `service_slug` rollup dimensions, names resolved from the catalog) with the
same ordering, a Top 20 and a summed Other row. It honours the model filter and
needs no new stored data, so it covers history recorded before model names were
captured.

### Attribution and historical coverage

Modern meters snapshot a server-authored `assistant_source`: `model`, `tool`,
`orchestration`, or `other`. Model/tool provenance requires a live trusted
assistant turn fence or trusted MCP assistant-chat context. The internal
NyxAgent admission marker identifies the human-authenticated orchestration hop;
the direct `assistant_nyxagent_egress` transport snapshots the same orchestration
source on its own outer-hop billing context.
Inference execution classification combines trusted gateway ingress, catalog
inference metadata, or a provider-linked `llm-*` service identity with a supported
execution endpoint. It includes realtime GET only with a WebSocket upgrade;
model listing, discovery, and session-token endpoints are excluded. Pricing
configuration and token-capture enablement do not decide whether a request is
model execution. No unrelated proxy path adds a credential lookup.

The user-editable API-key `platform=nyxid-assistant` label is never proof.
Historical billable partitions can recover an actor-bound key through current
encrypted-credential metadata, conversation credential metadata, server-authored
provision/replacement audit events, or a durable server-only API-key marker.
Rotation recovery walks predecessors and successors, including an old revoked
key whose only remaining proof is on its current successor, in bounded walks of up to 32 records in
each direction. The metadata-only lineage view excludes credential material.
Successor traversal explicitly requires a string predecessor, making the existing
partial unique predecessor index usable. Every proof lookup projects metadata
and returns at most one match; duplicate audit/conversation rows do not fan out
usage. Historical execution recovery additionally requires retained inference
service evidence and token-family/image metering or reported tokens. Confirmed
assistant activity lacking that evidence is returned as `unclassified`, with
excluded requests and costs, rather than presented as unknown-model inference.

Legacy free summaries lack API-key attribution. Their root-only measures remain
an explicit unattributed residual when new source partitions are added to the
same stable root. Raw records may still permit a separate bounded recovery; this
page does not scan all raw interior hours or claim all such identities were
irreversibly deleted. Other old billed records may also lack retained proof.
`unattributable_legacy` therefore describes **platform-wide historical candidates**
whose NyxBot share is unknown, not confirmed missing NyxBot usage. Their counts
are excluded and visibly disclosed. Neither user-wide activity nor a guessed
identity fills this gap.

Full provenance preservation requires every rollup writer to be upgraded. During
a mixed-version rollout, an old writer ignores the new source field and can fold
newly captured free usage into a summary without attribution. Those summaries
remain uncovered and excluded by the scoped report; a recent meter timestamp
alone does not establish coverage.

## Account usage by turn, day, conversation, specialist and schedule

An account holder can read their own usage at `GET /api/v1/billing/usage`. An
explicit organization `owner_id` uses the existing billing administrator check.
The billing route family excludes delegated credentials, including delegates
with `account:read`.

The page and NyxBot's `account_spending` use the same owner reader. For
high-volume windows the reader combines summaries with retained detail
[under the exact accounting rules](BILLING_EXACT_ACCOUNTING.md#owner-usage-windows-and-exact-group-totals).
`bucket=day` preserves UTC day totals in this mode. `group_by`, `machine_id`
and `job_id` never opt into volume summaries.

For a schedule's daily cost, request `group_by=day,trigger` and select its
`trigger_id` in `groups`. The CLI accepts the same dimensions and RFC3339 dates.

```sh
nyxid billing usage --from 2026-11-16T00:00:00Z --to 2026-11-23T00:00:00Z --group-by day,trigger
nyxid billing usage --period 7d --group-by turn
```

Explicit windows include the start and exclude the end, and span up to 31 days.
`group_by` accepts any combination of `day` (UTC), `conversation`, `agent`
(or `specialist`), `trigger` and `turn`. The response preserves billing rows
and totals and adds one summary per distinct combination. A null dimension
accounts for usage whose identity is unknown. The retained dimensions are the
billing owner's visible conversation, turn, agent, scheduled run relationship
and chosen label. Private execution threads and another person's conversation
are excluded from attribution. The meter stores the run ID and the report
resolves the trigger through the owner's retained run. Permanent rollups keep
their existing dimensions. No admin key, agent or route dimension is added.

Raw rows carry `conversation_id` and `model_label`. A NyxBot label comes from
the thread selection at admission, including **Default model**, **research**
and **channel**. Direct inference can show a caller-selected model. Raw rows
use this selection for `model` and never infer it from a pricing key or provider
response. Rows marked `summarized_for_volume` group by the stored rollup
`model` for cost reporting. This is the pricing model when present, otherwise
the reported model for exact or metering-only usage. It does not establish a
selection. Summaries and legacy meters without selection evidence have a null
`model_label`. Old writers can produce unattributed rows during rollout.
The request-time snapshot requires no transcript search or historical backfill.

## Weekly NyxBot real work

Usage → NyxBot adds a weekly merchant measure to
`GET /api/v1/admin/assistant/analytics?from=…&to=…&threshold=3`.
`threshold` is an integer from 1 to 1000, defaults to 3, and changes no stored
records. Existing response fields and date semantics remain unchanged. The
additive `real_work` object contains the threshold, `Asia/Singapore` timezone,
and zero-filled Monday–Sunday weeks. The existing exclusive-end, at-most-31-day
range still applies: boundary weeks are clipped and marked `partial`, never
silently expanded into a larger query.

A piece of real work is a completed turn (including specialists) or completed
scheduled/event run with at least one observed HTTP 2xx through the agent owner's
own business connection, credential, or node. Resource ownership must match the
agent owner, not merely the acting person or billing payer. Personal and org
owners are distinct. User OAuth tokens obtained through a NyxID OAuth application
still belong to the connected owner and qualify. Shared platform/master keys,
model/inference services (including BYOK and `llm-nyx`), provider/internal services,
and automatically provisioned credential-free connections do not qualify.
Ordinary chat and failed HTTP calls do not set the signal. This measures successful
business-system use, including reads; it does not claim that every 2xx changed
business state or that a later asynchronous business job succeeded.

The proxy and MCP HTTP/node paths use already-resolved authority and credential
metadata. Only the first qualifying success attempts a conditional, turn/key-fenced
point write to `active_turn.business_system_success`; subsequent authority loads
already carry that flag. There are no analytics reads on the proxy hot path. The
write has a two-second bound and is best effort: a failure can undercount, but
cannot fail or repeat the business operation. Settlement copies the signal,
owner, source and original settlement timestamp into `TurnMetadata.work`.
No prompt, reply, arguments, response body, credential or connection identifier is
added. Copies share the turn ID and settlement timestamp, even when a copy arrives in
a later week; a delayed cancellation overrides completion in the original week. Trigger runs OR the signal across continuation turns and
count once from the terminal run row; constituent turns are excluded.

Each week reports:

- `merchants` and `internal_owners`: distinct owners meeting the threshold.
- Completed work, attempted work with a successful business call, triggered work,
  helpful votes and total votes, separately for external and internal owners.
- Up to 100 owners, ordered by completed work then owner ID. `owners_truncated`
  indicates omitted detail; all aggregate totals remain complete.
- The activation funnel for owners created in the selected portion of that week,
  observed through `to`: retained NyxBot → retained business connection → admitted
  channel work → completed real work. Stages require all prior stages, but do not
  impose a chronological order among them. Organization-owned specialists satisfy
  “has NyxBot,” because organizations cannot own a personal NyxBot. Channel
  assignment comes from server-generated admission metadata, including running
  or subsequently failed turns. It does not inspect messages. Median time from
  account creation to first real work uses MongoDB's approximate median among
  owners reaching every stage; no activated owners yields null.

The success rate is completed work divided by all settled work **with the signal**,
including later failures and Stops. It does not measure requests that failed before
any successful business call. Helpful rate is helpful/all retained feedback on
completed real work, deduplicated by voter and turn (latest vote across voice
copies); triggered runs use their final turn's feedback. No votes yields no rate.

`GET /api/v1/admin/assistant/analytics/internal-owners` shares Usage's read roles
(admin, operator, Usage Viewer). `PUT` replaces `{ "owner_ids": […] }`, accepts at
most 5,000 existing person/org UUIDs, and requires a first-party human admin or
operator. The list is deduplicated and updated transactionally with the
metadata-only `assistant_internal_owners_updated` audit. No privilege is changed.
Current classification applies to historical weeks. The UI exposes read-only
classification to Usage Viewers and editing to admins/operators.

Startup creates additive signal/time, owner/time, feedback-turn, and cohort join
indexes. The five message/run work indexes are partial on the evidence owner ID
existing; weekly and funnel queries explicitly require that field, so rows
without work evidence add no entries. Aggregations have ten-second MongoDB
deadlines plus a twenty-second weekly-report deadline. If this optional report
fails (including `AdminUsageQueryTimeout`), the endpoint still returns the existing
activity/outcome fields with `real_work: null` and `real_work_unavailable: true`.
Only the weekly section shows unavailable, with a retry action; warnings contain
only the numeric error code.
Projection and response size are bounded, and funnel lookups use indexed owner
keys and creation/settlement time bounds. The report uses retained resources,
messages, runs and votes: deletion can change history. Old rows without evidence
count as no real work; no transcript backfill or migration runs. Old replicas
ignore the additive fields and may omit evidence, so rollout-period totals are
conservative. The UI tolerates responses from replicas without `real_work`.

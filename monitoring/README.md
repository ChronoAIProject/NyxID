# NyxID analytics monitoring

Load [analytics.rules.yml](analytics.rules.yml) into a Prometheus server that scrapes
each NyxID API replica on its existing private metrics listener. Assign a scrape
job per deployment and preserve the per-replica `instance` label. Configure scrape
health separately with `up`. An absent analytics family can mean older binaries,
a missing target, or a scrape failure. The analytics alerts do not infer delivery
failure from missing samples or from a disabled relay.

```sh
promtool check rules monitoring/analytics.rules.yml
promtool test rules monitoring/analytics.rules.test.yml
```

The recording rule applies `increase` to individual counters before aggregating
across instances, and includes replicas with initialized analytics. Pipeline
signals and default alert thresholds are in
[the telemetry contract](../docs/TELEMETRY.md#operational-analytics-monitoring).
The rules cover sustained failure. Inspect actual volume and rollout windows
before paging on them. `NyxIDPageviewsAbsent24h` is informational for low-volume deployments.
It requires positive eligible reads and custom delivery with no pageview HTTP
acceptance in the prior 24 hours and stays pending for 30 minutes. Failed
dispatches leave the alert active. A pageview HTTP 2xx clears it.
A previously enabled deployment and an enabled deployment now must both be
observable. This signal can also reflect eligible browsers staying on open
pages. A local synthetic consented account and loopback receiver can verify
delivery for a new or quiet deployment.

## Dashboard queries

Use these PromQL expressions with a dashboard job selector scoped to one
deployment. For a time series, replace a fixed range with the appropriate
dashboard rate interval.

```promql
# Compare pageview and custom pipeline stages. Stages overlap.
nyxid:analytics_pipeline:increase15m{job="$job"}

# Per-second HTTP operation outcomes. Upgrades, redirects and 429 are distinct.
sum by (operation, outcome) (rate(nyxid_product_http_operations_total{job="$job"}[5m]))

# Share of HTTP outcomes that are 5xx, for each operation, only with traffic.
sum by (operation) (rate(nyxid_product_http_operations_total{job="$job",outcome="http_5xx"}[5m]))
/ on (operation)
(sum by (operation) (rate(nyxid_product_http_operations_total{job="$job"}[5m])) > 0)

# Server-confirmed milestones, including asynchronous upgrade callbacks.
sum by (milestone) (increase(nyxid_product_milestones_total{job="$job"}[1h]))

# NyxAgent turn/model-stream phase latency from existing worker observations.
histogram_quantile(0.95, sum by (phase, le) (rate(nyxid_assistant_phase_seconds_bucket{job="$job"}[5m])))
```

Use the existing [public hit report](../docs/TELEMETRY.md#anonymous-public-page-hits)
for trends in successful public HTML request volume, with equal UTC windows.
The [restricted usage cohort report](../docs/BILLING_ANALYTICS.md#observed-usage-cohorts)
uses existing billing and meter records. Neither is joined to these counters.

## PostHog reconciliation

After an authorized release, use the deployment's own project and compare
closed UTC windows after allowing for queue drain, scraping and vendor ingestion
delay. This HogQL query counts actual project arrivals by event timestamp. Set
both UTC boundaries and the environment before use.

```sql
SELECT event, count() AS arrivals
FROM events
WHERE timestamp >= toDateTime('2026-12-01 00:00:00', 'UTC')
  AND timestamp < toDateTime('2026-12-01 01:00:00', 'UTC')
  AND properties.environment = 'production'
  AND event IN ('$pageview', 'nyxbot.error', 'ui.assistant_feedback_submitted')
GROUP BY event
ORDER BY event
```

Compare `$pageview` with `sum(increase(nyxid_analytics_pipeline_total{job="$job",stream="pageview",stage="accepted"}[1h]))`
at the close of the hour. API acceptance means HTTP 2xx only. Wrong project,
rejected records after HTTP acceptance, event time versus dispatch time, and
ingestion lag can change this comparison. The custom counter combines all
categories, so a few selected custom events are a liveness cross-check.
Investigate a sustained gap using both sides. A pageview count of zero while
custom events arrive does not by itself establish which stage lost pageviews.

For a consented funnel, use `key.created` then `proxy.success` in
activity order within seven days, grouped in aggregate. For repeat usage,
compare eligible `proxy.success` users on a start date with returning
`proxy.success` users in a fixed later window. These are observations among
people whose events were authorized and delivered. Startup registration,
unconsented actions, unmetered activity and other missing observations cannot
be imputed from them. Keep anonymous public hits and signed-in event counts
separate. The restricted billing report supplies a different, explicitly
bounded view of activation, retention and purchase evidence.

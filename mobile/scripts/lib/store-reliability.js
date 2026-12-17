const { randomUUID } = require("node:crypto");
const { appendFileSync } = require("node:fs");
const { performanceDestination } = require("./load-env");

const definitions = new Map([
  ["user_perceived_crash_rate", ["android", "google_play_vitals"]],
  ["user_perceived_anr_rate", ["android", "google_play_vitals"]],
  ["crashes_per_100_sessions", ["ios", "app_store_connect"]],
]);

// In Actions, check the explicit production inputs before contacting a store.
// Keep local CLI authentication (including Google application defaults) intact.
function storeImportReady(platform, env = process.env) {
  if (env.GITHUB_ACTIONS !== "true") return true;
  const required = [
    "PROD_PERFORMANCE_POSTHOG_HOST",
    "PROD_PERFORMANCE_POSTHOG_TOKEN",
    ...(platform === "ios"
      ? [
          "PROD_APPLE_ASC_APP_ID",
          "ASC_API_KEY_ID",
          "ASC_API_KEY_ISSUER_ID",
          "ASC_API_KEY_P8",
        ]
      : ["PLAY_SERVICE_ACCOUNT_JSON"]),
  ];
  const missing = required.filter((key) => !env[key]?.trim());
  if (missing.length) {
    const message = `Missing store reporting settings: ${missing.join(", ")}.`;
    if (env.STORE_IMPORT_OPTIONAL !== "true") throw new Error(message);
    const warning = `Skipped ${platform} reliability import. ${message}`;
    console.warn(`::warning::${warning}`);
    if (env.GITHUB_STEP_SUMMARY)
      appendFileSync(env.GITHUB_STEP_SUMMARY, warning + "\n");
    return false;
  }
  if (
    !performanceDestination(
      env.PROD_PERFORMANCE_POSTHOG_HOST,
      env.PROD_PERFORMANCE_POSTHOG_TOKEN,
    )
  )
    throw new Error("Invalid production PostHog host or project token");
  return true;
}

function eventFor(row, observedAt) {
  const { platform, source, metric, report_date, rate_pct, population_count } =
    row;
  const expected = definitions.get(metric);
  if (!expected || platform !== expected[0] || source !== expected[1])
    throw new Error("Unknown store reliability metric or source");
  const midnight = new Date(report_date + "T00:00:00Z");
  if (
    !/^\d{4}-\d{2}-\d{2}$/.test(report_date) ||
    !Number.isFinite(midnight.getTime()) ||
    midnight.toISOString().slice(0, 10) !== report_date ||
    midnight > observedAt
  )
    throw new Error("Invalid store reporting date");
  if (
    !Number.isFinite(rate_pct) ||
    rate_pct < 0 ||
    (platform === "android" && rate_pct > 100)
  )
    throw new Error("Invalid reported rate");
  if (
    (population_count !== undefined || platform === "ios") &&
    (!Number.isSafeInteger(population_count) || population_count < 1)
  )
    throw new Error("Invalid reported population");

  // A store can revise a previous day. Each pull is an observation; readers
  // select the latest observation per store, metric and reporting day.
  return {
    event: "mobile.store_reliability",
    uuid: randomUUID(),
    timestamp: observedAt.toISOString(),
    properties: {
      distinct_id: "nyxid-store-reliability",
      $process_person_profile: false,
      $geoip_disable: true,
      surface: "mobile",
      environment: "prod",
      platform,
      source,
      metric,
      report_date,
      rate_pct,
      ...(population_count === undefined ? {} : { population_count }),
    },
  };
}

async function publishRows(
  rows,
  { env = process.env, fetcher = fetch, now = new Date() } = {},
) {
  if (!rows.length) return 0;
  const destination = performanceDestination(
    env.PROD_PERFORMANCE_POSTHOG_HOST,
    env.PROD_PERFORMANCE_POSTHOG_TOKEN,
  );
  if (!destination)
    throw new Error(
      "Configure the store reporting PostHog host and project token",
    );
  const batch = rows.map((row) => eventFor(row, now));
  for (let i = 0; i < batch.length; i += 100) {
    const response = await fetcher(new URL("/batch/", destination.host), {
      method: "POST",
      redirect: "error",
      signal: AbortSignal.timeout(15000),
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        api_key: destination.token,
        batch: batch.slice(i, i + 100),
      }),
    });
    if (!response.ok)
      throw new Error(
        `PostHog rejected store reliability data (HTTP ${response.status})`,
      );
  }
  return batch.length;
}
module.exports = { publishRows, storeImportReady };

const fs = require("node:fs");
const path = require("node:path");
const { publishRows, storeImportReady } = require("./lib/store-reliability");

const metrics = [
  {
    resource: "crashrate",
    set: "crashRateMetricSet",
    rate: "userPerceivedCrashRate",
    metric: "user_perceived_crash_rate",
  },
  {
    resource: "anrrate",
    set: "anrRateMetricSet",
    rate: "userPerceivedAnrRate",
    metric: "user_perceived_anr_rate",
  },
];

function calendarDate({ year, month, day }) {
  const date = new Date(Date.UTC(year, month - 1, day));
  if (
    date.getUTCFullYear() !== year ||
    date.getUTCMonth() + 1 !== month ||
    date.getUTCDate() !== day
  )
    throw new Error("Invalid Google Play report date");
  return date;
}

function playMidnight(date) {
  return {
    year: date.getUTCFullYear(),
    month: date.getUTCMonth() + 1,
    day: date.getUTCDate(),
    timeZone: { id: "America/Los_Angeles" },
  };
}

function decimal(row, metric) {
  const value = row.metrics?.find((item) => item.metric === metric)
    ?.decimalValue?.value;
  if (value == null || value === "") return undefined;
  const number = Number(value);
  if (!Number.isFinite(number) || number < 0)
    throw new Error("Invalid Play metric " + metric);
  return number;
}

async function readPlayRows(vitals, packageName) {
  const rows = [];
  for (const { resource, set, rate, metric } of metrics) {
    const api = vitals[resource];
    const name = "apps/" + packageName + "/" + set;
    const { data: metadata } = await api.get({ name });
    const daily = metadata.freshnessInfo?.freshnesses?.find(
      (item) => item.aggregationPeriod === "DAILY",
    );
    if (!daily?.latestEndTime) continue;
    // Play's exclusive freshness boundary is specific to each metric set.
    // Move back seven calendar dates, including across daylight-saving changes.
    const end = calendarDate(daily.latestEndTime);
    const start = new Date(end);
    start.setUTCDate(start.getUTCDate() - 7);
    const timelineSpec = {
      aggregationPeriod: "DAILY",
      startTime: playMidnight(start),
      endTime: playMidnight(end),
    };
    let pageToken;
    do {
      const { data } = await api.query({
        name,
        requestBody: {
          timelineSpec,
          metrics: [rate, "distinctUsers"],
          userCohort: "OS_PUBLIC",
          pageToken,
        },
      });
      for (const row of data.rows ?? []) {
        const fraction = decimal(row, rate);
        if (fraction === undefined) continue; // Suppressed/missing and observed zero are distinct.
        if (fraction > 1)
          throw new Error("Invalid Google Play rate for " + metric);
        const users = decimal(row, "distinctUsers");
        rows.push({
          platform: "android",
          source: "google_play_vitals",
          metric,
          report_date: calendarDate(row.startTime).toISOString().slice(0, 10),
          rate_pct: fraction * 100,
          // Play rounds its user counts, even when a rate is published.
          ...(users > 0 ? { population_count: users } : {}),
        });
      }
      pageToken = data.nextPageToken;
    } while (pageToken);
  }
  return rows;
}

async function main() {
  const { google } = require("googleapis");
  const options = {
    scopes: ["https://www.googleapis.com/auth/playdeveloperreporting"],
  };
  if (process.env.PLAY_SERVICE_ACCOUNT_JSON) {
    try {
      options.credentials = JSON.parse(process.env.PLAY_SERVICE_ACCOUNT_JSON);
    } catch {
      throw new Error("PLAY_SERVICE_ACCOUNT_JSON is invalid JSON");
    }
  } else if (!process.env.GOOGLE_APPLICATION_CREDENTIALS) {
    const keyFile = path.join(
      __dirname,
      "../credentials/play-service-account.json",
    );
    if (fs.existsSync(keyFile)) options.keyFile = keyFile;
  }
  const api = google.playdeveloperreporting({
    version: "v1beta1",
    auth: new google.auth.GoogleAuth(options),
  });
  const rows = await readPlayRows(
    api.vitals,
    process.env.PROD_ANDROID_PACKAGE || "fun.chronoai.nyxid",
  );
  if (rows.length > 0) await publishRows(rows);
  console.log("Google Play daily reliability rows available:", rows.length);
}

if (require.main === module && storeImportReady("android")) {
  main().catch((error) => {
    console.error(
      "Google Play vitals import failed:",
      error.response?.status ?? "",
      error.message,
    );
    process.exitCode = 1;
  });
}

module.exports = { readPlayRows };

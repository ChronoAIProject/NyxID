const test = require("node:test");
const assert = require("node:assert/strict");
const { readPlayRows } = require("./play-vitals");

const daily = (day) => ({
  aggregationPeriod: "DAILY",
  latestEndTime: { year: 2026, month: 11, day },
});
const value = (metric, number) => ({ metric, decimalValue: { value: number } });
const row = (day, ...metrics) => ({
  startTime: { year: 2026, month: 11, day },
  metrics,
});
const noData = {
  get: async () => ({ data: { freshnessInfo: { freshnesses: [] } } }),
  query: async () => assert.fail("No daily data to request"),
};

test("uses each metric's latest daily LA interval and imports paginated rates in percent", async () => {
  const calls = [];
  const endpoints = (freshness, pages) => ({
    get: async () => ({
      data: {
        freshnessInfo: {
          freshnesses: [{ aggregationPeriod: "HOURLY" }, freshness],
        },
      },
    }),
    query: async (request) => {
      calls.push(request);
      return { data: pages[request.requestBody.pageToken ?? "first"] };
    },
  });
  const vitals = {
    crashrate: endpoints(daily(4), {
      first: {
        rows: [
          row(
            1,
            value("userPerceivedCrashRate", "0.0125"),
            value("distinctUsers", "100"),
          ),
        ],
        nextPageToken: "two",
      },
      two: {
        rows: [
          row(
            2,
            value("userPerceivedCrashRate", "0"),
            value("distinctUsers", "0"),
          ),
          row(3, value("distinctUsers", "10")),
        ],
      },
    }),
    anrrate: endpoints(daily(3), {
      first: { rows: [row(1, value("userPerceivedAnrRate", "0.005"))] },
    }),
  };
  const rows = await readPlayRows(vitals, "example.app");
  assert.deepEqual(rows, [
    {
      platform: "android",
      source: "google_play_vitals",
      metric: "user_perceived_crash_rate",
      report_date: "2026-11-01",
      rate_pct: 1.25,
      population_count: 100,
    },
    {
      platform: "android",
      source: "google_play_vitals",
      metric: "user_perceived_crash_rate",
      report_date: "2026-11-02",
      rate_pct: 0,
    },
    {
      platform: "android",
      source: "google_play_vitals",
      metric: "user_perceived_anr_rate",
      report_date: "2026-11-01",
      rate_pct: 0.5,
    },
  ]);
  const pacific = { id: "America/Los_Angeles" };
  assert.deepEqual(
    calls.map((request) => request.name),
    [
      "apps/example.app/crashRateMetricSet",
      "apps/example.app/crashRateMetricSet",
      "apps/example.app/anrRateMetricSet",
    ],
  );
  assert.deepEqual(calls[0].requestBody.timelineSpec, {
    aggregationPeriod: "DAILY",
    startTime: { year: 2026, month: 10, day: 28, timeZone: pacific },
    endTime: { year: 2026, month: 11, day: 4, timeZone: pacific },
  });
  assert.equal(calls[2].requestBody.timelineSpec.endTime.day, 3);
  assert.deepEqual(calls[2].requestBody.metrics, [
    "userPerceivedAnrRate",
    "distinctUsers",
  ]);
});

test("missing freshness or rows contributes no observation", async () => {
  assert.deepEqual(
    await readPlayRows(
      {
        crashrate: noData,
        anrrate: {
          get: async () => ({
            data: { freshnessInfo: { freshnesses: [daily(3)] } },
          }),
          query: async () => ({ data: {} }),
        },
      },
      "example.app",
    ),
    [],
  );
});

test("propagates denied access and invalid upstream rates", async () => {
  const get = async () => ({
    data: { freshnessInfo: { freshnesses: [daily(3)] } },
  });
  const denied = {
    get,
    query: async () => {
      throw new Error("Permission denied");
    },
  };
  await assert.rejects(
    readPlayRows({ crashrate: denied, anrrate: noData }, "example.app"),
    /Permission denied/,
  );
  const malformed = {
    get,
    query: async () => ({
      data: { rows: [row(1, value("userPerceivedCrashRate", "3.5"))] },
    }),
  };
  await assert.rejects(
    readPlayRows({ crashrate: malformed, anrrate: noData }, "example.app"),
    /Invalid Google Play rate/,
  );
});

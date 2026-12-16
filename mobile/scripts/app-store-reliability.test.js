const test = require("node:test");
const assert = require("node:assert/strict");
const { createHash, generateKeyPairSync } = require("node:crypto");
const { gzipSync } = require("node:zlib");
const { appStoreRows, readSegment } = require("./app-store-reliability");

const source = "https://api.appstoreconnect.apple.com";
const now = new Date("2026-12-03T00:00:00Z");
const fixtureEnv = {
  PROD_APPLE_ASC_APP_ID: "12345",
  ASC_API_KEY_ID: "test-key",
  ASC_API_KEY_ISSUER_ID: "test-issuer",
  ASC_API_KEY_P8: generateKeyPairSync("ec", { namedCurve: "P-256" }).privateKey,
};
function fixture({ corrupt = false, next = source + "/v1/reports-next" } = {}) {
  const pages = new Map();
  const segments = new Map();
  pages.set("/v1/apps/12345/analyticsReportRequests", [
    { id: "req", attributes: { accessType: "ONGOING" } },
  ]);
  pages.set("/v1/analyticsReportRequests/req/reports", [
    { id: "c", attributes: { name: "App Crashes" } },
  ]);
  pages.set("/v1/reports-next", [
    { id: "s", attributes: { name: "App Sessions Standard" } },
  ]);
  function addInstance(kind, id, date, inputs) {
    const path = "/v1/analyticsReports/" + kind + "/instances";
    const instances = pages.get(path) ?? [];
    instances.push({
      id,
      attributes: { granularity: "DAILY", processingDate: date },
    });
    pages.set(path, instances);
    pages.set(
      "/v1/analyticsReportInstances/" + id + "/segments",
      inputs.map((lines, index) => {
        const url = "https://assets.example/" + id + "/" + index;
        const bytes = gzipSync(
          "Date\tApp Apple Identifier\tDevice\t" +
            (kind === "c" ? "Crashes" : "Sessions") +
            "\n" +
            lines.join("\n") +
            "\n",
        );
        segments.set(url, bytes);
        return {
          attributes: {
            url,
            sizeInBytes: bytes.length,
            checksum: corrupt
              ? "invalid"
              : createHash("md5").update(bytes).digest("hex"),
          },
        };
      }),
    );
  }
  function count(date, device, value) {
    return [date, "12345", device, value].join("\t");
  }
  addInstance("c", "old", "2026-11-28", [[count("2026-11-26", "iPhone", 42)]]);
  addInstance("s", "sessions", "2026-12-02", [
    [
      count("2026-11-26", "iPad", 20),
      count("2026-11-27", "iPhone", 5),
      count("2026-11-28", "iPhone", 4),
    ],
  ]);
  addInstance("c", "correction", "2026-12-02", [
    [count("2026-11-26", "iPhone", 2), count("2026-11-27", "Mac", 7)],
    [count("2026-11-26", "iPad", 1), count("2026-11-28", "iPhone", 4)],
  ]);
  return async (loc, options) => {
    const url = new URL(loc);
    if (url.origin === "https://assets.example") {
      assert.equal(options.headers?.Authorization, undefined);
      return new Response(segments.get(url.href));
    }
    assert.equal(url.origin, source);
    assert.match(options.headers.Authorization, /^Bearer [^.]+\.[^.]+\.[^.]+$/);
    assert.ok(pages.has(url.pathname), url.pathname);
    return Response.json({
      data: pages.get(url.pathname),
      links: { next: url.pathname.endsWith("/req/reports") ? next : null },
    });
  };
}
test("reads paginated Apple reports, replaces corrected dates, sums segments and skips incomplete or suppressed dates", async () => {
  assert.deepEqual(await appStoreRows(fixtureEnv, now, fixture()), [
    {
      platform: "ios",
      source: "app_store_connect",
      metric: "crashes_per_100_sessions",
      report_date: "2026-11-26",
      rate_pct: 15,
      population_count: 20,
    },
  ]);
});
test("requires intact segments and keeps the bearer token on Apple's API origin", async () => {
  await assert.rejects(
    appStoreRows(fixtureEnv, now, fixture({ corrupt: true })),
    /checksum/,
  );
  await assert.rejects(
    appStoreRows(
      fixtureEnv,
      now,
      fixture({ next: "https://other.example/v1/page" }),
    ),
    /Unexpected App Store Connect API link/,
  );
});
test("preserves observed zero and refuses malformed account data", () => {
  const totals = new Map();
  const header = "Date\tDevice\tApp Apple Identifier\tCrashes\tOptional\r\n";
  readSegment(
    header + "2026-11-27\tiPhone\t12345\t0\t\r\n",
    "Crashes",
    "12345",
    totals,
  );
  assert.equal(totals.get("2026-11-27"), 0);
  assert.throws(
    () =>
      readSegment(
        header + "2026-11-27\tiPhone\tother\t4\t",
        "Crashes",
        "12345",
        totals,
      ),
    /unexpected app report row/,
  );
});

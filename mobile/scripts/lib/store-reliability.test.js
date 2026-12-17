const test = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const { publishRows, storeImportReady } = require("./store-reliability");

const ios = {
  platform: "ios",
  source: "app_store_connect",
  metric: "crashes_per_100_sessions",
  report_date: "2026-11-26",
  rate_pct: 120,
  population_count: 5,
};
const sample = {
  env: {
    PROD_PERFORMANCE_POSTHOG_HOST: "https://us.i.posthog.com",
    PROD_PERFORMANCE_POSTHOG_TOKEN: "phc_test",
  },
  now: new Date("2026-12-03T00:00:00Z"),
};

test("store imports only require their own credentials and a valid production destination", () => {
  const env = { ...sample.env, GITHUB_ACTIONS: "true" };
  const apple = {
    ...env,
    PROD_APPLE_ASC_APP_ID: "123",
    ASC_API_KEY_ID: "test",
    ASC_API_KEY_ISSUER_ID: "test",
    ASC_API_KEY_P8: "test",
  };
  const play = { ...env, PLAY_SERVICE_ACCOUNT_JSON: "{}" };
  assert.ok(storeImportReady("ios", apple));
  assert.ok(storeImportReady("android", play));
  assert.throws(
    () => storeImportReady("android", apple),
    /PLAY_SERVICE_ACCOUNT_JSON/,
  );
  assert.throws(() => storeImportReady("ios", play), /ASC_API_KEY_P8/);
  assert.throws(
    () =>
      storeImportReady("ios", {
        ...apple,
        PROD_PERFORMANCE_POSTHOG_HOST: "http://unsafe",
      }),
    /Invalid production PostHog/,
  );
});

test("the import commands only skip missing configuration for optional CI runs", () => {
  for (const script of ["app-store-reliability", "play-vitals"]) {
    const run = (optional) =>
      spawnSync(process.execPath, [require.resolve("../" + script)], {
        env: {
          GITHUB_ACTIONS: "true",
          STORE_IMPORT_OPTIONAL: optional,
          PROD_PERFORMANCE_POSTHOG_TOKEN: "phc_never_log_this",
        },
        encoding: "utf8",
      });
    const skipped = run("true");
    assert.equal(skipped.status, 0);
    assert.match(
      skipped.stderr,
      /::warning::Skipped .*PROD_PERFORMANCE_POSTHOG_HOST/,
    );
    const required = run("false");
    assert.equal(required.status, 1);
    assert.match(required.stderr, /Missing store reporting settings/);
    for (const result of [skipped, required])
      assert.doesNotMatch(result.stdout + result.stderr, /never_log_this/);
  }
});

test("only posts the bounded aggregate event to the configured performance project", async () => {
  let posted;
  const count = await publishRows(
    [{ ...ios, ignoredRawRow: "never include" }],
    {
      ...sample,
      fetcher: async (url, options) => {
        assert.equal(url.href, "https://us.i.posthog.com/batch/");
        posted = JSON.parse(options.body).batch[0];
        assert.equal(options.redirect, "error");
        return new Response(null, { status: 200 });
      },
    },
  );
  assert.equal(count, 1);
  assert.equal(posted.event, "mobile.store_reliability");
  assert.equal(posted.properties.rate_pct, 120);
  assert.equal(posted.properties.$process_person_profile, false);
  assert.equal(posted.properties.ignoredRawRow, undefined);
});
test("rejects impossible reports, never substitutes an absent rate, and propagates failed delivery", async () => {
  const never = {
    ...sample,
    fetcher: async () => assert.fail("Unexpected delivery"),
  };
  assert.equal(await publishRows([], never), 0);
  await assert.rejects(
    publishRows([{ ...ios, report_date: "2026-02-31" }], never),
    /date/,
  );
  await assert.rejects(
    publishRows([{ ...ios, rate_pct: undefined }], never),
    /rate/,
  );
  await assert.rejects(
    publishRows([{ ...ios, population_count: 0 }], never),
    /population/,
  );
  await assert.rejects(
    publishRows([{ ...ios, source: "google_play_vitals" }], never),
    /source/,
  );
  await assert.rejects(
    publishRows([ios], {
      ...sample,
      fetcher: async () => new Response(null, { status: 403 }),
    }),
    /HTTP 403/,
  );
});

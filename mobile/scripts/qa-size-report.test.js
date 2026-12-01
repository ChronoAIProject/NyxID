const test = require("node:test");
const assert = require("node:assert/strict");
const { spawnSync } = require("node:child_process");
const fs = require("node:fs/promises");
const os = require("node:os");
const path = require("node:path");

async function fixture(t) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), "qa-size-report-"));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  const file = path.join(root, "qa.apk");
  const history = path.join(root, "history");
  const output = path.join(root, "out", "qa.json");
  const summary = path.join(root, "summary.md");
  await fs.writeFile(file, Buffer.alloc(1024));
  function run(options = {}, env = {}) {
    const flags = {
      profile: "android-arm64-apk",
      file,
      build: "100",
      version: "1.2.3",
      "app-id": "ai.nyxid.qa",
      "api-url": "https://staging-api.example.com/api/v1",
      link: "https://example.com/packages/100",
      history,
      ...options,
    };
    const result = spawnSync(
      process.execPath,
      [
        path.join(__dirname, "qa-size-report.js"),
        ...Object.entries(flags).flatMap(([key, value]) => ["--" + key, value]),
      ],
      {
        encoding: "utf8",
        env: {
          GITHUB_ACTIONS: "true",
          GITHUB_SHA: "a".repeat(40),
          GITHUB_RUN_ID: "100",
          GITHUB_RUN_ATTEMPT: "1",
          QA_SIZE_RECORD: output,
          GITHUB_STEP_SUMMARY: summary,
          ...env,
        },
      },
    );
    return result;
  }
  return { file, history, output, summary, root, run };
}

test("first downloadable APK reports exact bytes, origin, version, commit, focus and budget", async (t) => {
  const qa = await fixture(t);
  const result = qa.run(
    {},
    { QA_TEST_FOCUS: "<img src=x>\n::warning:: [click](https://example.com)" },
  );
  assert.equal(result.status, 0, result.stderr);
  const markdown = await fs.readFile(qa.summary, "utf8");
  assert.equal(result.stdout, markdown);
  for (const value of [
    "1.2.3 (build 100)",
    "a".repeat(40),
    "1024 bytes",
    "No previous comparable QA package",
    "Download the ARM64 APK",
    "70 MiB · Within budget",
    "ai.nyxid.qa",
    "https://staging-api.example.com",
    "&lt;img src=x&gt;",
  ])
    assert.ok(markdown.includes(value), value);
  assert.doesNotMatch(markdown, /<img|::warning::|\/api\/v1/);
  assert.deepEqual(await fs.readdir(qa.history), []);
  const record = JSON.parse(await fs.readFile(qa.output, "utf8"));
  assert.equal(record.sizeBytes, 1024);
  assert.equal(record.apiOrigin, "https://staging-api.example.com");
});

test("reports a delivered package and ignores partial downloads when history failed", async (t) => {
  const qa = await fixture(t);
  await fs.mkdir(qa.history, { recursive: true });
  const older = qa.run(
    {},
    {
      QA_SIZE_RECORD: path.join(qa.history, "previous.json"),
      GITHUB_RUN_ID: "95",
    },
  );
  assert.equal(older.status, 0, older.stderr);
  await fs.truncate(qa.file, 1050);
  const result = qa.run(
    {},
    { QA_HISTORY_UNAVAILABLE: "true", QA_TEST_FOCUS: "Reopen the chat" },
  );
  assert.equal(result.status, 0, result.stderr);
  for (const text of [
    "1050 bytes",
    "Reopen the chat",
    "https://example.com/packages/100",
    "Change unavailable",
  ]) {
    assert.ok(result.stdout.includes(text), text);
  }
  assert.doesNotMatch(result.stdout, /No previous comparable|\+26 bytes/);
  assert.equal(
    JSON.parse(await fs.readFile(qa.output, "utf8")).sizeBytes,
    1050,
  );
});

test("uses the latest comparable earlier run and its latest published attempt, skips foreign history", async (t) => {
  const qa = await fixture(t);
  const nested = path.join(qa.history, "downloaded");
  await fs.mkdir(nested, { recursive: true });
  const older = qa.run(
    { build: "97", version: "1.2.2", link: "https://example.com/packages/97" },
    {
      QA_SIZE_RECORD: path.join(nested, "arbitrary.json"),
      GITHUB_RUN_ID: "97",
    },
  );
  assert.equal(older.status, 0, older.stderr);
  const seed = JSON.parse(
    await fs.readFile(path.join(nested, "arbitrary.json"), "utf8"),
  );
  const histories = [
    { runId: 98, runAttempt: 1, sizeBytes: 991 },
    {
      runId: 98,
      runAttempt: 2,
      sizeBytes: 1014,
      build: "98R",
      link: "https://example.com/packages/98",
    },
    { runId: 100 },
    { runId: 101 },
    { runId: 99, apiOrigin: "https://prod.example.com" },
    { runId: 99, appId: "ai.nyxid.prod" },
    { runId: 99, profile: "android-aab" },
    { runId: 99, link: "javascript:alert(1)" },
    { runId: 99, sizeBytes: -1 },
  ];
  await Promise.all(
    histories.map((extra, i) =>
      fs.writeFile(
        path.join(nested, i + ".json"),
        JSON.stringify({ ...seed, ...extra }),
      ),
    ),
  );
  await fs.writeFile(path.join(nested, "broken.json"), "{");
  const rerun = qa.run(
    {},
    {
      GITHUB_RUN_ATTEMPT: "2",
      GITHUB_REPOSITORY: "example/nyxid",
      GITHUB_SERVER_URL: "https://github.example.com",
    },
  );
  assert.equal(rerun.status, 0, rerun.stderr);
  assert.match(
    rerun.stdout,
    /\+10 bytes vs\. <a href="https:\/\/github\.example\.com\/example\/nyxid\/actions\/runs\/98\/attempts\/2">1\.2\.2 \(build 98R\)<\/a> · 1014 bytes/,
  );
});

test("local history ignores the same build on retry and compares with another version", async (t) => {
  const qa = await fixture(t);
  const env = { GITHUB_RUN_ID: "", QA_SIZE_RECORD: "" };
  for (let i = 0; i < 2; i++) {
    const first = qa.run({}, env);
    assert.equal(first.status, 0, first.stderr);
    assert.match(first.stdout, /No previous comparable/);
  }
  assert.equal((await fs.readdir(qa.history)).length, 1);
  await fs.truncate(qa.file, 1017);
  const next = qa.run({ build: "101" }, env);
  assert.equal(next.status, 0, next.stderr);
  assert.match(next.stdout, /-7 bytes vs\./);
});

test("different API origins never supply a baseline; IPA only announces upload and processing", async (t) => {
  const qa = await fixture(t);
  const ipa = path.join(qa.root, "qa.ipa");
  await fs.writeFile(ipa, "test");
  await fs.truncate(ipa, 25 * 1024 * 1024 + 1);
  const flags = { file: ipa, profile: "ios-ipa" };
  const older = qa.run(flags, {
    QA_SIZE_RECORD: path.join(qa.history, "first.json"),
    GITHUB_RUN_ID: "95",
  });
  assert.equal(older.status, 0, older.stderr);
  const result = qa.run({ ...flags, "api-url": "https://prod.example.com" });
  assert.equal(result.status, 0, result.stderr);
  assert.match(result.stdout, /TestFlight.*processing/);
  assert.doesNotMatch(result.stdout, /ready to install|download.*IPA/i);
  assert.match(result.stdout, /No previous comparable/);
  assert.match(result.stderr, /^::warning .*26214401 bytes/m);
});

test("rejects credential-bearing, insecure or placeholder API targets and unsafe distribution URLs", async (t) => {
  const qa = await fixture(t);
  for (const options of [
    { "api-url": "https://someone:fake-value@api.example.com" },
    { "api-url": "http://staging.example.com" },
    { "api-url": "https://staging.example.com/api?token=fake-value" },
    { "api-url": "https://api.example.invalid." },
    { link: "javascript:alert(1)" },
    { link: "https://someone:fake-value@example.com" },
  ]) {
    const result = qa.run(options);
    assert.notEqual(result.status, 0);
    assert.doesNotMatch(result.stderr, /fake-value/);
    assert.equal(result.stdout, "");
  }
  await assert.rejects(fs.stat(qa.output), { code: "ENOENT" });
});

test("renders untrusted data as text inside the table and escapes distribution attributes", async (t) => {
  const qa = await fixture(t);
  const result = qa.run({
    version: '</td></tr><Qa-Label title="A&B">preview</Qa-Label>',
    link: "https://example.com/download?a=x&b=y",
  });
  assert.equal(result.status, 0, result.stderr);
  const summary = await fs.readFile(qa.summary, "utf8");
  assert.equal(
    summary.split("\n").find((line) => line.startsWith("<tr><th>Version</th>")),
    "<tr><th>Version</th><td>&lt;/td&gt;&lt;/tr&gt;&lt;Qa-Label title=&quot;A&amp;B&quot;&gt;preview&lt;/Qa-Label&gt; (build 100)</td></tr>",
  );
  assert.ok(
    summary.includes('href="https://example.com/download?a=x&amp;b=y"'),
  );
});

test("combined summary shows the two delivered packages together and preserves partial outcomes", async (t) => {
  const qa = await fixture(t);

  async function measure(name, flags) {
    const receipt = path.join(qa.root, name + ".html");
    const measured = qa.run(flags, { QA_DELIVERY_ROW: receipt });
    assert.equal(measured.status, 0, measured.stderr);
    const row = (await fs.readFile(receipt, "utf8")).trimEnd();
    assert.match(row, /^<tr>/);
    return { receipt, row };
  }

  const apk = await measure("android", {});
  const file = path.join(qa.root, "signed.ipa");
  await fs.writeFile(file, Buffer.alloc(2017));
  const ipa = await measure("ios", {
    file,
    profile: "ios-ipa",
    link: "https://testflight.apple.com/join/example",
  });

  async function render(changes) {
    await fs.writeFile(qa.summary, "");
    const run = spawnSync(
      process.execPath,
      [path.join(__dirname, "qa-size-report.js"), "--delivery-summary"],
      {
        encoding: "utf8",
        env: {
          GITHUB_STEP_SUMMARY: qa.summary,
          GITHUB_SHA: "b".repeat(40),
          QA_PLATFORM: "both",
          QA_ANDROID_RECEIPT: apk.receipt,
          QA_ANDROID_RESULT: "success",
          QA_IOS_RECEIPT: ipa.receipt,
          QA_IOS_RESULT: "success",
          QA_TEST_FOCUS: "Verify login <and approval>",
          ...changes,
        },
      },
    );
    return {
      status: run.status,
      markdown: await fs.readFile(qa.summary, "utf8"),
    };
  }

  const both = await render({});
  assert.equal(both.status, 0);
  assert.equal(both.markdown.match(/<table>/g).length, 1);
  for (const text of [
    apk.row,
    ipa.row,
    "1024 bytes",
    "2017 bytes",
    "No previous comparable QA package",
    "Verify login &lt;and approval&gt;",
    "b".repeat(40),
  ]) {
    assert.ok(both.markdown.includes(text), text);
  }

  const failed = await render({ QA_IOS_RECEIPT: "", QA_IOS_RESULT: "failure" });
  assert.notEqual(failed.status, 0);
  assert.ok(failed.markdown.includes(apk.row));
  assert.match(
    failed.markdown,
    /iOS<\/th>.*failure · No verified delivery record/,
  );
  assert.deepEqual(
    failed.markdown.match(/href="[^"]*"/g),
    apk.row.match(/href="[^"]*"/g),
  );
  assert.ok(!failed.markdown.includes("2017 bytes"));

  const one = await render({
    QA_PLATFORM: "ios",
    QA_ANDROID_RESULT: "skipped",
    QA_ANDROID_RECEIPT: "",
  });
  assert.equal(one.status, 0);
  assert.match(one.markdown, /Android<\/th>.*Not selected/);
  assert.ok(one.markdown.includes(ipa.row));
  assert.doesNotMatch(one.markdown, /1024 bytes/);

  const absent = await render({
    QA_ANDROID_RECEIPT: path.join(qa.root, "missing.html"),
  });
  assert.notEqual(absent.status, 0);
  assert.match(
    absent.markdown,
    /Android<\/th>.*success · No verified delivery record/,
  );

  const retained = await render({ QA_IOS_RESULT: "failure" });
  assert.ok(retained.markdown.includes(ipa.row));
  assert.match(
    retained.markdown,
    /iOS produced a verified delivery record. Job result: failure/,
  );
});

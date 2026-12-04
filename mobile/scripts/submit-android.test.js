const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

test("Play receipt uses the committed upload even if the selected AAB changes on disk", (t) => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "nyxid-play-submit-"));
  t.after(() => fs.rmSync(dir, { force: true, recursive: true }));
  for (const name of [
    "submit-android.js",
    "ci-package-size.js",
    "lib/artifact-size.js",
    "lib/load-env.js",
    "lib/login-api-origins.js",
  ]) {
    const dest = path.join(dir, "scripts", name);
    fs.mkdirSync(path.dirname(dest), { recursive: true });
    fs.copyFileSync(path.join(__dirname, name), dest);
  }
  fs.mkdirSync(path.join(dir, "credentials"));
  fs.writeFileSync(
    path.join(dir, "credentials/play-service-account.json"),
    "{}",
  );
  const sdk = path.join(dir, "node_modules", "googleapis");
  fs.mkdirSync(sdk, { recursive: true });
  fs.writeFileSync(
    path.join(sdk, "index.js"),
    `
    const assert = require("node:assert/strict");
    const fs = require("node:fs");
    exports.google = { auth: { GoogleAuth: class {} }, androidpublisher: () => ({ edits: {
      insert: async () => ({ data: { id: "edit" } }),
      bundles: { upload: async ({ media }) => {
        const content = await require("node:stream/consumers").buffer(media.body);
        assert.equal(content.toString(), "actual submitted bytes");
        fs.writeFileSync(media.body.path, "different file");
        return {data: {versionCode: 512, sha256: require("node:crypto").createHash("sha256").update(content).digest("hex")}};
      }},
      tracks: { update: async ({track, requestBody}) => {
        assert.equal(track, "internal");
        assert.deepEqual(requestBody.releases, [{status:"completed", versionCodes:["512"]}]);
      }},
      commit: async () => { if (process.env.REJECT_COMMIT) throw Error("rejected by Play"); },
    }})};
  `,
  );
  const file = path.join(dir, "release.aab");
  const summary = path.join(dir, "summary.md");
  const env = {
    PATH: process.env.PATH,
    APP_ENV: "dev",
    DEV_ANDROID_VERSION_CODE: "999",
    DEV_IOS_BUNDLE_ID: "com.example.qa",
    DEV_ANDROID_PACKAGE: "com.example.qa",
    DEV_API_BASE_URL: "https://qa.example/api/v1",
    DEV_PLAY_INTERNAL_TEST_URL: "https://play.google.com/apps/internaltest/123",
    GITHUB_STEP_SUMMARY: summary,
  };
  const submit = (otherEnv) => {
    fs.writeFileSync(file, "actual submitted bytes");
    return spawnSync(
      process.execPath,
      [path.join(dir, "scripts", "submit-android.js"), file],
      {
        encoding: "utf8",
        env: { ...env, ...otherEnv },
      },
    );
  };
  const failed = submit({ REJECT_COMMIT: "1" });
  assert.notEqual(failed.status, 0);
  assert.match(failed.stderr, /rejected by Play/);
  assert.equal(fs.existsSync(summary), false);
  const ok = submit({});
  assert.equal(ok.status, 0, ok.stderr);
  const receipt = fs.readFileSync(summary, "utf8");
  assert.match(receipt, /versionCode `512`/);
  assert.match(receipt, /22 bytes/);
  assert.match(receipt, /Play SHA-256/);
  assert.match(receipt, /https:\/\/play\.google\.com\/apps\/internaltest\/123/);
  assert.doesNotMatch(receipt, /999|Download the AAB/);
});

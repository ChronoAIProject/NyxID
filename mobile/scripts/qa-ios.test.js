const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { validateQa, submitQa } = require("./qa-ios");

const config = {
  PROD_IOS_BUILD_NUMBER: "104",
  PROD_IOS_BUNDLE_ID: "com.example.qa",
  PROD_API_BASE_URL: "https://stage.example.org/api/v1",
  PROD_FRONTEND_URL: "https://stage.example.org",
  QA_TESTFLIGHT_URL: "https://testflight.apple.com/join/Ab12cd34",
  ASC_API_KEY_ID: "ABCDEFGHIJ",
  APPLE_TEAM_ID: "0123456789",
  ASC_API_KEY_ISSUER_ID: "12345678-abcd-1234-abcd-123456789000",
  APP_VERSION: "1.2.3",
};

test("requires a tester invitation and a build number, including on retry", () => {
  validateQa(config);
  validateQa({ ...config, GITHUB_RUN_ATTEMPT: "2" });
  for (const [key, value] of [
    [
      "QA_TESTFLIGHT_URL",
      "https://testflight.apple.com.evil.example/join/Ab12cd34",
    ],
    [
      "QA_TESTFLIGHT_URL",
      "https://testflight.apple.com/join/Ab12cd34?access_token=secret",
    ],
    ["PROD_IOS_BUILD_NUMBER", "0"],
  ]) {
    assert.throws(() => validateQa({ ...config, [key]: value }));
  }
});

function handoff(t, { wrongWatchBuild, uploadFailure, extraIpa } = {}) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "qa-ios-handoff-"));
  t.after(() => fs.rmSync(root, { force: true, recursive: true }));
  const build = path.join(root, "mobile", "ios", "build");
  fs.mkdirSync(build, { recursive: true });
  const ipa = path.join(build, "QA release.ipa");
  fs.writeFileSync(ipa, "fixture");
  if (extraIpa) fs.writeFileSync(path.join(build, "stale.ipa"), "old");
  const env = {
    ...config,
    GITHUB_WORKSPACE: root,
    GITHUB_OUTPUT: path.join(root, "output"),
    GITHUB_STEP_SUMMARY: path.join(root, "summary"),
  };
  const uploads = [];
  const app = "Payload/NyxID.app";
  const run = (tool, args, options) => {
    if (tool === "unzip" && args[0] === "-Z1") {
      return [
        `${app}/Info.plist`,
        `${app}/main.jsbundle`,
        `${app}/_CodeSignature/CodeResources`,
        `${app}/Watch/NyxIDWatch.app/Info.plist`,
        `${app}/Watch/NyxIDWatch.app/_CodeSignature/CodeResources`,
      ].join("\n");
    }
    if (tool === "unzip" && args[0] === "-p") {
      assert.equal(args[1], ipa);
      return Buffer.from(args[2]);
    }
    if (tool === "plutil") {
      const watch = String(options.input).includes("/Watch/");
      return {
        CFBundleIdentifier: "com.example.qa" + (watch ? ".watchkitapp" : ""),
        CFBundleVersion: watch && wrongWatchBuild ? "99" : "104",
        CFBundleShortVersionString: "1.2.3",
      }[args[1]];
    }
    assert.equal(tool, process.execPath);
    assert.equal(path.basename(args[0]), "submit-ios.js");
    uploads.push(args[1]);
    if (uploadFailure) throw new Error("Apple refused the upload");
  };
  return { submit: () => submitQa(env, build, run), env, ipa, uploads };
}

test("hands the verified IPA to the existing uploader and records only upload acceptance", (t) => {
  const qa = handoff(t);
  qa.submit();
  assert.deepEqual(qa.uploads, [qa.ipa]);
  assert.equal(
    fs.readFileSync(qa.env.GITHUB_OUTPUT, "utf8"),
    "file=mobile/ios/build/QA release.ipa\nversion=1.2.3\n",
  );
  assert.match(
    fs.readFileSync(qa.env.GITHUB_STEP_SUMMARY, "utf8"),
    /After processing, the release owner adds this build to the linked external group/,
  );
});

for (const [name, failure, attempts] of [
  ["stale export", { extraIpa: true }, 0],
  ["mismatched Watch build", { wrongWatchBuild: true }, 0],
  ["upload rejection", { uploadFailure: true }, 1],
]) {
  test(`no QA measurement on ${name}`, (t) => {
    const qa = handoff(t, failure);
    assert.throws(qa.submit);
    assert.equal(qa.uploads.length, attempts);
    assert.equal(fs.existsSync(qa.env.GITHUB_OUTPUT), false);
    assert.equal(fs.existsSync(qa.env.GITHUB_STEP_SUMMARY), false);
  });
}

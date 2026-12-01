const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const path = require("node:path");
const { appIdentity, MOBILE_ROOT } = require("./lib/load-env");

function validateQa(env) {
  for (const [name, pattern] of [
    ["PROD_IOS_BUILD_NUMBER", /^[1-9][0-9]*$/],
    ["PROD_IOS_BUNDLE_ID", /^[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+$/],
    ["ASC_API_KEY_ID", /^[A-Z0-9]{10}$/],
    ["APPLE_TEAM_ID", /^[A-Z0-9]{10}$/],
    ["ASC_API_KEY_ISSUER_ID", /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i],
  ]) {
    if (!pattern.test(env[name] || ""))
      throw new Error(`Invalid or missing ${name}`);
  }
  const url =
    URL.canParse(env.QA_TESTFLIGHT_URL) && new URL(env.QA_TESTFLIGHT_URL);
  if (
    !url ||
    url.origin !== "https://testflight.apple.com" ||
    url.username ||
    url.password ||
    url.search ||
    url.hash ||
    !/^\/join\/[A-Za-z0-9]+\/?$/.test(url.pathname)
  ) {
    throw new Error(
      "QA_TESTFLIGHT_URL must be the tester group’s TestFlight invitation link",
    );
  }
}

function verifyIpa(ipa, expected, read = execFileSync) {
  const entries = read("unzip", ["-Z1", ipa], { encoding: "utf8" }).split("\n");
  const plists = entries.filter((name) =>
    /^Payload\/[^/]+\.app\/Info\.plist$/.test(name),
  );
  if (plists.length !== 1)
    throw new Error("Expected one iPhone app in the exported IPA");
  const app = path.posix.dirname(plists[0]);
  const watch = `${app}/Watch/NyxIDWatch.app`;
  for (const required of [
    `${app}/main.jsbundle`,
    `${app}/_CodeSignature/CodeResources`,
    `${watch}/Info.plist`,
    `${watch}/_CodeSignature/CodeResources`,
  ]) {
    if (!entries.includes(required))
      throw new Error(`Missing signed application content: ${required}`);
  }
  for (const [plist, bundleId] of [
    [plists[0], expected.bundleId],
    [`${watch}/Info.plist`, `${expected.bundleId}.watchkitapp`],
  ]) {
    const raw = read("unzip", ["-p", ipa, plist]);
    for (const [key, value] of Object.entries({
      CFBundleIdentifier: bundleId,
      CFBundleVersion: expected.build,
      CFBundleShortVersionString: expected.version,
    })) {
      const actual = read("plutil", ["-extract", key, "raw", "-o", "-", "-"], {
        input: raw,
        encoding: "utf8",
      }).trim();
      if (actual !== value)
        throw new Error(
          `${plist} ${key} does not match the expected QA configuration`,
        );
    }
  }
}

function submitQa(
  env,
  buildDir = path.join(MOBILE_ROOT, "ios", "build"),
  run = execFileSync,
) {
  validateQa(env);
  const files = fs
    .readdirSync(buildDir)
    .filter((name) => name.endsWith(".ipa"));
  if (files.length !== 1)
    throw new Error("Expected exactly one freshly exported QA IPA");
  const ipa = path.join(buildDir, files[0]);
  const version = appIdentity(env).version;
  verifyIpa(
    ipa,
    {
      bundleId: env.PROD_IOS_BUNDLE_ID,
      build: env.PROD_IOS_BUILD_NUMBER,
      version,
    },
    run,
  );
  run(process.execPath, [path.join(__dirname, "submit-ios.js"), ipa], {
    env,
    stdio: "inherit",
  });
  const relativeFile = path.relative(env.GITHUB_WORKSPACE, ipa);
  fs.appendFileSync(
    env.GITHUB_OUTPUT,
    `file=${relativeFile}\nversion=${version}\n`,
  );
  fs.appendFileSync(
    env.GITHUB_STEP_SUMMARY,
    "Apple accepted the IPA upload. After processing, the release owner adds this build to the linked external group in App Store Connect and submits it for TestFlight App Review if required. Testers can install it when its status is Testing.\n\n",
  );
}

if (require.main === module) {
  if (process.argv[2] === "validate") validateQa(process.env);
  else if (process.argv[2] === "submit") submitQa(process.env);
  else throw new Error("Expected validate or submit");
}
module.exports = { validateQa, verifyIpa, submitQa };

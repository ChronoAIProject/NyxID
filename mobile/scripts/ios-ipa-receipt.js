// Measure on the Mac that signed the IPA. The Actions renderer only receives the public receipt.
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { createHash } = require("node:crypto");
const { execFileSync } = require("node:child_process");
const { parseArgs } = require("node:util");
const { describePackageSize } = require("./ci-package-size");

const versionFormat = /^\d+(?:\.\d+){0,2}$/;
const sha256Format = /^[a-f\d]{64}$/;
const positive = (n) => Number.isSafeInteger(n) && n > 0;

function requireValue(ok, message) {
  if (!ok) throw new Error(message);
}

function validateReceipt(r) {
  const allowed = (obj, fields) =>
    obj &&
    typeof obj === "object" &&
    Object.keys(obj).every((key) => fields.includes(key));
  const matches = (value, pattern) =>
    typeof value === "string" && pattern.test(value);
  const packageFields = ["version", "build", "bytes"];
  const validPackage = (pkg) =>
    matches(pkg?.version, versionFormat) &&
    matches(pkg.build, versionFormat) &&
    positive(pkg.bytes);
  requireValue(
    allowed(r, [
      ...packageFields,
      "runId",
      "commit",
      "appId",
      "watch",
      "sha256",
      "archiveSha256",
      "previous",
    ]) &&
      validPackage(r) &&
      positive(r.runId) &&
      matches(r.commit, /^[a-f\d]{40}$/) &&
      matches(r.appId, /^[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)+$/) &&
      typeof r.watch === "boolean" &&
      matches(r.sha256, sha256Format) &&
      matches(r.archiveSha256, sha256Format) &&
      (r.previous === undefined ||
        (allowed(r.previous, packageFields) && validPackage(r.previous))),
    "Invalid signed IPA receipt",
  );
}

async function fileHash(file) {
  const hash = createHash("sha256");
  for await (const block of fs.createReadStream(file)) hash.update(block);
  return hash.digest("hex");
}

function zipEntry(zip, entry, destination) {
  const output = fs.openSync(destination, "w");
  try {
    execFileSync("unzip", ["-p", zip, entry], {
      stdio: ["ignore", output, "pipe"],
    });
  } finally {
    fs.closeSync(output);
  }
}

function readPlist(args, input) {
  return JSON.parse(
    execFileSync("plutil", ["-convert", "json", "-o", "-", ...args], {
      input,
      encoding: "utf8",
    }),
  );
}

function uuid(binary) {
  const value = execFileSync("xcrun", ["dwarfdump", "--uuid", binary], {
    encoding: "utf8",
  });
  const uuids = value
    .split("\n")
    .map((line) => /^UUID: ([A-F0-9-]+ \([^()]+\)) /i.exec(line)?.[1])
    .filter(Boolean);
  requireValue(uuids.length > 0, "Device executable has no Mach-O UUID");
  return uuids.sort().join(",");
}

async function readIpa(ipa, dir) {
  fs.mkdirSync(dir);
  execFileSync("ditto", ["-x", "-k", ipa, dir]);
  const payload = path.join(dir, "Payload");
  const apps = fs.readdirSync(payload).filter((name) => name.endsWith(".app"));
  requireValue(apps.length === 1, "Expected one signed iPhone app");
  const app = path.join(payload, apps[0]);
  execFileSync("codesign", ["--verify", "--deep", "--strict", app], {
    stdio: "pipe",
  });
  const info = readPlist([path.join(app, "Info.plist")]);
  const entitlements = readPlist(
    ["--", "-"],
    execFileSync("codesign", ["-d", "--xml", "--entitlements", "-", app], {
      stdio: "pipe",
    }),
  );
  requireValue(
    info.DTPlatformName === "iphoneos" &&
      fs.existsSync(path.join(app, "embedded.mobileprovision")) &&
      entitlements["com.apple.developer.team-identifier"],
    "Expected a provisioned iPhone device export",
  );
  const watch = path.join(app, "Watch");
  return {
    app,
    info,
    watch:
      fs.existsSync(watch) &&
      fs.readdirSync(watch).some((name) => name.endsWith(".app")),
    team: entitlements["com.apple.developer.team-identifier"],
    development: entitlements["get-task-allow"] === true,
    pkg: {
      version: info.CFBundleShortVersionString,
      build: info.CFBundleVersion,
      bytes: fs.statSync(ipa).size,
    },
  };
}

async function measure({ ipa, previous, archive, "run-id": runId }) {
  requireValue(
    ipa && archive && positive(Number(runId)),
    "Expected --ipa, --archive and --run-id",
  );
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "nyxid-ipa-receipt-"));
  try {
    const current = await readIpa(path.resolve(ipa), path.join(dir, "current"));
    const archiveZip = path.resolve(archive);
    const app = "NyxIDMobile.xcarchive/Products/Applications/NyxIDMobile.app/";
    const archiveInfo = readPlist(
      ["--", "-"],
      execFileSync("unzip", ["-p", archiveZip, app + "Info.plist"]),
    );
    for (const key of [
      "CFBundleIdentifier",
      "CFBundleShortVersionString",
      "CFBundleVersion",
      "CFBundleExecutable",
    ]) {
      requireValue(
        archiveInfo[key] === current.info[key],
        "IPA metadata differs from its source archive",
      );
    }
    const binary = current.info.CFBundleExecutable;
    requireValue(
      typeof binary === "string" && /^[a-zA-Z0-9 _-]+$/.test(binary),
      "Unexpected executable name",
    );
    zipEntry(archiveZip, app + binary, path.join(dir, "archive-binary"));
    zipEntry(archiveZip, app + "main.jsbundle", path.join(dir, "archive-js"));
    requireValue(
      uuid(path.join(dir, "archive-binary")) ===
        uuid(path.join(current.app, binary)) &&
        (await fileHash(path.join(dir, "archive-js"))) ===
          (await fileHash(path.join(current.app, "main.jsbundle"))),
      "IPA executable or JavaScript bundle differs from its source archive",
    );
    const receipt = {
      runId: Number(runId),
      commit: execFileSync(
        "unzip",
        ["-p", archiveZip, "NyxIDMobile.xcarchive/QA-commit.txt"],
        { encoding: "utf8" },
      ).trim(),
      appId: current.info.CFBundleIdentifier,
      watch: current.watch,
      ...current.pkg,
      sha256: await fileHash(ipa),
      archiveSha256: await fileHash(archiveZip),
    };
    if (previous) {
      const prior = await readIpa(
        path.resolve(previous),
        path.join(dir, "prior"),
      );
      requireValue(
        prior.info.CFBundleIdentifier === receipt.appId &&
          prior.watch === current.watch &&
          prior.team === current.team &&
          prior.development === current.development,
        "Baseline must have the same app ID, Watch content and device signing configuration",
      );
      receipt.previous = prior.pkg;
    }
    validateReceipt(receipt);
    return receipt;
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

function render(r, server, repository) {
  validateReceipt(r);
  const url = new URL(server);
  requireValue(
    url.protocol === "https:" && /^[\w.-]+\/[\w.-]+$/.test(repository),
    "Expected a GitHub repository",
  );
  const size = describePackageSize("ios-ipa", r.bytes);
  let difference = "No previous comparable signed IPA supplied";
  if (r.previous) {
    const delta = r.bytes - r.previous.bytes;
    const sign = delta > 0 ? "+" : "";
    difference = `${sign}${(delta / 1048576).toFixed(2)} MiB (${sign}${delta} bytes, ${sign}${((delta * 100) / r.previous.bytes).toFixed(2)}%) vs. ${r.previous.version} (build ${r.previous.build}, ${r.previous.bytes} bytes)`;
  }
  return [
    "### iOS signed IPA · local device export",
    "",
    "| Field | Value |",
    "| --- | --- |",
    `| Version | ${r.version} (build ${r.build}) |`,
    `| Application ID | ${r.appId} |`,
    `| Devices | ${r.watch ? "iPhone and Apple Watch" : "iPhone"} |`,
    `| Package size | ${size.display} (${r.bytes} bytes) |`,
    `| Change from previous package | ${difference} |`,
    `| Size budget | ${size.limitMiB} MiB · ${size.status} |`,
    `| IPA SHA-256 | \`${r.sha256}\` |`,
    `| Source | [GitHub archive run ${r.runId}](${url.origin}/${repository}/actions/runs/${r.runId}) · \`${r.commit}\` |`,
    "| Distribution | The signer keeps the IPA locally and shares it with registered testers. |",
    "",
  ].join("\n");
}

if (require.main === module) {
  (async () => {
    const [action, ...args] = process.argv.slice(2);
    if (action === "measure") {
      const options = Object.fromEntries(
        ["ipa", "previous", "archive", "run-id"].map((key) => [
          key,
          { type: "string" },
        ]),
      );
      const receipt = await measure(parseArgs({ args, options }).values);
      console.log("NyxID-iOS-Size: " + JSON.stringify(receipt));
    } else if (action === "render") {
      const markdown = render(
        JSON.parse(process.env.IOS_SIZE_RECEIPT),
        process.env.GITHUB_SERVER_URL,
        process.env.GITHUB_REPOSITORY,
      );
      fs.appendFileSync(process.env.GITHUB_STEP_SUMMARY, markdown + "\n");
      console.log(markdown);
    } else throw new Error("Expected measure or render");
  })().catch((error) => {
    console.error(
      error.status === undefined
        ? error.message
        : "Could not verify the local IPA or its archive.",
    );
    process.exitCode = 1;
  });
}

module.exports = { render };

const fs = require("node:fs/promises");
const path = require("node:path");
const { execFileSync } = require("node:child_process");
const { createHash, randomUUID } = require("node:crypto");
const { parseArgs } = require("node:util");
const { packageSize } = require("./ci-package-size");
const { qaApiOrigin } = require("./check-qa-endpoints");

const distribution = new Map([
  ["android-arm64-apk", "Download the ARM64 APK"],
  ["android-aab", "Open the Android release bundle distribution"],
  [
    "ios-ipa",
    "Uploaded to TestFlight · check Apple’s processing status and tester availability",
  ],
]);
const positiveInteger = (n) => Number.isSafeInteger(n) && n > 0;

function httpsUrl(value) {
  const url = URL.canParse(value) ? new URL(value) : null;
  if (
    !url ||
    url.protocol !== "https:" ||
    url.username ||
    url.password ||
    /(^|\.)invalid\.?$/i.test(url.hostname)
  ) {
    throw new Error(
      "Expected an HTTPS URL without credentials or a placeholder host",
    );
  }
  return url;
}

async function readHistory(dir) {
  const records = [];
  for (const entry of await fs.readdir(dir, { withFileTypes: true })) {
    const name = path.join(dir, entry.name);
    if (entry.isDirectory()) records.push(...(await readHistory(name)));
    if (!entry.isFile() || !entry.name.endsWith(".json")) continue;
    const source = await fs.readFile(name, "utf8");
    try {
      records.push(JSON.parse(source));
    } catch (error) {
      if (!(error instanceof SyntaxError)) throw error;
    }
  }
  return records;
}

function comparable(previous, current) {
  if (
    previous?.schemaVersion !== 1 ||
    previous.profile !== current.profile ||
    previous.appId !== current.appId ||
    previous.apiOrigin !== current.apiOrigin ||
    !positiveInteger(previous.sizeBytes) ||
    typeof previous.version !== "string" ||
    !previous.version ||
    typeof previous.build !== "string" ||
    !previous.build ||
    !Number.isFinite(Date.parse(previous.recordedAt))
  )
    return false;
  try {
    httpsUrl(previous.link);
  } catch {
    return false;
  }
  if (current.runId !== null) {
    // A retry of our own run, or a newer run that finished first, is never the baseline.
    return (
      positiveInteger(previous.runId) &&
      previous.runId < current.runId &&
      positiveInteger(previous.runAttempt)
    );
  }
  return (
    (previous.version !== current.version ||
      previous.build !== current.build) &&
    Date.parse(previous.recordedAt) <= Date.parse(current.recordedAt)
  );
}

function html(value) {
  return String(value)
    .replaceAll("&", "&amp;")
    .replaceAll("::", "&#58;&#58;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;")
    .replace(/[\u0000-\u001f\u007f]+/g, " ");
}

function summary(record, size, previous, focus, historyUnavailable) {
  const link = (url, label) => `<a href="${html(url)}">${html(label)}</a>`;
  let change = historyUnavailable
    ? "Change unavailable because QA size history could not be retrieved"
    : "No previous comparable QA package";
  if (previous) {
    const delta = record.sizeBytes - previous.sizeBytes;
    // A prior TestFlight invitation is shared across builds and an APK download can expire.
    const baselineUrl =
      positiveInteger(previous.runId) && process.env.GITHUB_REPOSITORY
        ? new URL(
            `${process.env.GITHUB_REPOSITORY}/actions/runs/${previous.runId}/attempts/${previous.runAttempt}`,
            httpsUrl(process.env.GITHUB_SERVER_URL || "https://github.com")
              .origin + "/",
          ).href
        : previous.link;
    const baseline = link(
      baselineUrl,
      `${previous.version} (build ${previous.build})`,
    );
    change = `${delta > 0 ? "+" : ""}${delta} bytes vs. ${baseline} · ${previous.sizeBytes} bytes`;
  }
  const fields = {
    Version: `${html(record.version)} (build ${html(record.build)})`,
    "Application ID": html(record.appId),
    "API environment": html(record.apiOrigin),
    Commit: html(record.commit),
    "Package size": `${size.display} (${record.sizeBytes} bytes)`,
    "Change from previous package": change,
    "Size budget": `${size.limitMiB} MiB · ${size.status}`,
    Distribution: link(record.link, distribution.get(record.profile)),
    "QA test focus": html(focus || "No test focus provided"),
  };
  const markdown = [
    `### QA package · ${size.label}`,
    "",
    "<table>",
    ...Object.entries(fields).map(
      ([label, value]) => `<tr><th>${label}</th><td>${value}</td></tr>`,
    ),
    "</table>",
    "",
    "",
  ].join("\n");
  const cells = deliveryColumns.map((key) => `<td>${fields[key]}</td>`);
  const row = `<tr><th>${html(size.label)}<br><code>${html(record.appId)}</code></th>${cells.join("")}</tr>`;
  return { markdown, row };
}

const deliveryColumns = [
  "Version",
  "API environment",
  "Package size",
  "Change from previous package",
  "Size budget",
  "Distribution",
];

async function deliverySummary() {
  const env = process.env;
  const rows = [];
  const notes = [];
  let missing = false;
  for (const platform of ["android", "ios"]) {
    const name = platform === "ios" ? "iOS" : "Android";
    const selected = env.QA_PLATFORM === "both" || env.QA_PLATFORM === platform;
    const result = env[`QA_${platform.toUpperCase()}_RESULT`];
    const receipt = env[`QA_${platform.toUpperCase()}_RECEIPT`];
    let row;
    if (selected && receipt) {
      try {
        row = (await fs.readFile(receipt, "utf8")).trim();
      } catch (error) {
        if (error.code !== "ENOENT") throw error;
      }
    }
    if (selected && row) {
      rows.push(row);
      if (result !== "success") {
        notes.push(
          `<p>${name} produced a verified delivery record. Job result: ${html(result)}.</p>`,
        );
      }
    } else {
      const status = selected
        ? `Job ${html(result)} · No verified delivery record available here. See the platform job’s report step.`
        : "Not selected";
      rows.push(
        `<tr><th>${name}</th><td colspan="${deliveryColumns.length}">${status}</td></tr>`,
      );
      if (selected) missing = true;
    }
  }
  const markdown = [
    "## Mobile QA delivery",
    "",
    `<p><strong>Commit</strong> <code>${html(env.GITHUB_SHA)}</code></p>`,
    `<p><strong>QA test focus</strong> ${html(env.QA_TEST_FOCUS)}</p>`,
    "",
    "<table>",
    `<tr><th>Package</th>${deliveryColumns.map((label) => `<th>${label}</th>`).join("")}</tr>`,
    ...rows,
    "</table>",
    ...notes,
    "",
    "",
  ].join("\n");
  await fs.appendFile(env.GITHUB_STEP_SUMMARY, markdown);
  if (missing)
    throw new Error("A selected platform has no verified delivery record");
}

async function report() {
  const flags = [
    "profile",
    "file",
    "version",
    "build",
    "app-id",
    "api-url",
    "link",
    "history",
  ];
  const { values } = parseArgs({
    options: Object.fromEntries(
      flags.map((name) => [name, { type: "string" }]),
    ),
  });
  for (const name of flags) {
    if (!values[name]?.trim()) throw new Error(`Missing --${name}`);
  }
  if (!distribution.has(values.profile))
    throw new Error("Unsupported QA profile");
  const size = await packageSize(values.profile, values.file);
  const runId = process.env.GITHUB_RUN_ID
    ? Number(process.env.GITHUB_RUN_ID)
    : null;
  const runAttempt = Number(process.env.GITHUB_RUN_ATTEMPT || 1);
  if (
    (runId !== null && !positiveInteger(runId)) ||
    !positiveInteger(runAttempt)
  )
    throw new Error("Invalid Actions run identity");
  const record = {
    schemaVersion: 1,
    profile: values.profile,
    appId: values["app-id"],
    apiOrigin: qaApiOrigin(values["api-url"]),
    version: values.version,
    build: values.build,
    sizeBytes: size.size,
    link: httpsUrl(values.link).href,
    commit:
      process.env.QA_BUILD_SHA ||
      process.env.GITHUB_SHA ||
      execFileSync("git", ["rev-parse", "HEAD"], {
        cwd: __dirname,
        encoding: "utf8",
      }).trim(),
    runId,
    runAttempt,
    recordedAt: new Date().toISOString(),
  };
  await fs.mkdir(values.history, { recursive: true });
  const historyUnavailable = process.env.QA_HISTORY_UNAVAILABLE === "true";
  const history = historyUnavailable ? [] : await readHistory(values.history);
  const previous = history
    .filter((candidate) => comparable(candidate, record))
    .sort(
      (a, b) =>
        (runId !== null &&
          (b.runId - a.runId || b.runAttempt - a.runAttempt)) ||
        Date.parse(b.recordedAt) - Date.parse(a.recordedAt),
    )[0];
  const { markdown, row } = summary(
    record,
    size,
    previous,
    process.env.QA_TEST_FOCUS,
    historyUnavailable,
  );
  if (process.env.GITHUB_STEP_SUMMARY)
    await fs.appendFile(process.env.GITHUB_STEP_SUMMARY, markdown);
  process.stdout.write(markdown);
  if (size.over && process.env.GITHUB_ACTIONS === "true")
    console.warn(
      `::warning title=Mobile package size::${size.label} is over the ${size.limitMiB} MiB budget (${size.size} bytes)`,
    );

  const identity = [
    record.profile,
    record.appId,
    record.apiOrigin,
    runId,
    record.version,
    record.build,
  ];
  const key = createHash("sha256")
    .update(JSON.stringify(identity))
    .digest("hex");
  const output =
    process.env.QA_SIZE_RECORD || path.join(values.history, key + ".json");
  await fs.mkdir(path.dirname(output), { recursive: true });
  const temporary = output + "." + randomUUID() + ".tmp";
  try {
    await fs.writeFile(temporary, JSON.stringify(record, null, 2) + "\n");
    await fs.rename(temporary, output);
    if (process.env.QA_DELIVERY_ROW)
      await fs.writeFile(process.env.QA_DELIVERY_ROW, row + "\n");
  } finally {
    await fs.rm(temporary, { force: true });
  }
}

(process.argv[2] === "--delivery-summary" ? deliverySummary() : report()).catch(
  (error) => {
    console.error(
      `QA package size report failed. ${error.code || error.message}`,
    );
    process.exitCode = 1;
  },
);

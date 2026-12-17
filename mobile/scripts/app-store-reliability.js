const { createHash, sign } = require("node:crypto");
const { gunzipSync } = require("node:zlib");
const { publishRows, storeImportReady } = require("./lib/store-reliability");

const origin = "https://api.appstoreconnect.apple.com";
const day = 86_400_000;
const isoDay = (time) => new Date(time).toISOString().slice(0, 10);

function token(env) {
  const {
    ASC_API_KEY_ID: kid,
    ASC_API_KEY_ISSUER_ID: iss,
    ASC_API_KEY_P8: key,
  } = env;
  if (!kid || !iss || !key)
    throw new Error(
      "Configure the App Store Connect reporting key, issuer and key ID",
    );
  const encode = (o) => Buffer.from(JSON.stringify(o)).toString("base64url");
  const iat = Math.floor(Date.now() / 1000);
  const input =
    encode({ alg: "ES256", typ: "JWT", kid }) +
    "." +
    encode({ iss, iat, exp: iat + 600, aud: "appstoreconnect-v1" });
  return (
    input +
    "." +
    sign("sha256", Buffer.from(input), {
      key,
      dsaEncoding: "ieee-p1363",
    }).toString("base64url")
  );
}

async function resources(path, auth, fetcher) {
  const result = [];
  let next = new URL(path, origin);
  while (next) {
    if (next.origin !== origin || !next.pathname.startsWith("/v1/"))
      throw new Error("Unexpected App Store Connect API link");
    const response = await fetcher(next, {
      headers: { Authorization: "Bearer " + auth },
      redirect: "error",
      signal: AbortSignal.timeout(30_000),
    });
    if (!response.ok)
      throw new Error("App Store Connect API HTTP " + response.status);
    const page = await response.json();
    result.push(...page.data);
    next = page.links?.next ? new URL(page.links.next, origin) : null;
  }
  return result;
}

async function segmentText(segment, fetcher) {
  const { url, checksum, sizeInBytes } = segment.attributes;
  if (new URL(url).protocol !== "https:")
    throw new Error("Unexpected report segment URL");
  // Segment URLs are signed by Apple; never send the API bearer token to storage.
  const r = await fetcher(url, {
    redirect: "error",
    signal: AbortSignal.timeout(30_000),
  });
  if (!r.ok) throw new Error("App Store Connect segment HTTP " + r.status);
  const bytes = Buffer.from(await r.arrayBuffer());
  if (sizeInBytes != null && bytes.length !== sizeInBytes)
    throw new Error("Incomplete report segment");
  const digest = createHash("md5").update(bytes).digest();
  if (
    checksum &&
    checksum.toLowerCase() !== digest.toString("hex") &&
    checksum !== digest.toString("base64")
  ) {
    throw new Error("Invalid report segment checksum");
  }
  return gunzipSync(bytes).toString("utf8");
}

function readSegment(text, column, appId, totals) {
  const [header, ...lines] = text
    .replace(/^\uFEFF/, "")
    .replace(/(?:\r?\n)+$/, "")
    .split(/\r?\n/);
  const columns = header.split("\t");
  const [date, app, device, value] = [
    "Date",
    "App Apple Identifier",
    "Device",
    column,
  ].map((name) => columns.indexOf(name));
  if ([date, app, device, value].includes(-1))
    throw new Error("Unexpected Apple " + column + " report header");
  for (const line of lines) {
    const fields = line.split("\t");
    if (
      fields.length !== columns.length ||
      fields[app] !== appId ||
      !/^\d{4}-\d\d-\d\d$/.test(fields[date])
    ) {
      throw new Error("Invalid or unexpected app report row");
    }
    const dateKey = fields[date];
    if (!totals.has(dateKey)) totals.set(dateKey, null);
    if (!["iPhone", "iPad", "iPod touch"].includes(fields[device])) continue;
    if (!/^\d+$/.test(fields[value]))
      throw new Error("Missing or invalid " + column + " count");
    const count = (totals.get(dateKey) ?? 0) + Number(fields[value]);
    if (!Number.isSafeInteger(count))
      throw new Error("Invalid " + column + " sum");
    totals.set(dateKey, count);
  }
}

async function latestDaily(report, column, appId, start, auth, fetcher) {
  const daily = await resources(
    "/v1/analyticsReports/" +
      encodeURIComponent(report.id) +
      "/instances?filter[granularity]=DAILY&limit=200",
    auth,
    fetcher,
  );
  const instances = daily.filter(
    (i) =>
      i.attributes.granularity === "DAILY" &&
      i.attributes.processingDate >= start,
  );
  const latest = new Map();
  const seenDates = new Set();
  // A later processing date replaces the entire earlier batch for each event date it contains.
  for (const inst of instances.sort((a, b) =>
    a.attributes.processingDate.localeCompare(b.attributes.processingDate),
  )) {
    const processing = inst.attributes.processingDate;
    if (seenDates.has(processing))
      throw new Error("Ambiguous daily report instance");
    seenDates.add(processing);
    const segments = await resources(
      "/v1/analyticsReportInstances/" +
        encodeURIComponent(inst.id) +
        "/segments?limit=200",
      auth,
      fetcher,
    );
    if (!segments.length)
      throw new Error("Apple has not published all report segments");
    const totals = new Map();
    for (const part of segments)
      readSegment(await segmentText(part, fetcher), column, appId, totals);
    for (const [date, count] of totals) latest.set(date, count);
  }
  return { latest, watermark: instances.at(-1)?.attributes.processingDate };
}

async function appStoreRows(
  env = process.env,
  now = new Date(),
  fetcher = fetch,
) {
  const appId = env.PROD_APPLE_ASC_APP_ID;
  if (!/^\d+$/.test(appId || ""))
    throw new Error("Configure the numeric App Store app ID");
  const auth = token(env);
  const requests = await resources(
    "/v1/apps/" +
      appId +
      "/analyticsReportRequests?filter[accessType]=ONGOING&limit=200",
    auth,
    fetcher,
  );
  const active = requests.filter(
    (r) =>
      r.attributes.accessType === "ONGOING" &&
      !r.attributes.stoppedDueToInactivity,
  );
  if (active.length !== 1)
    throw new Error(
      "An active ongoing Analytics Report request is required for this app",
    );
  const reports = await resources(
    "/v1/analyticsReportRequests/" +
      encodeURIComponent(active[0].id) +
      "/reports?limit=200",
    auth,
    fetcher,
  );
  const start = isoDay(now.getTime() - 14 * day);
  const pair = await Promise.all(
    [
      ["App Crashes", "Crashes"],
      ["App Sessions Standard", "Sessions"],
    ].map(([name, field]) => {
      const matches = reports.filter((r) => r.attributes.name === name);
      if (matches.length !== 1)
        throw new Error("Expected exactly one " + name + " report");
      return latestDaily(matches[0], field, appId, start, auth, fetcher);
    }),
  );
  const [crashes, sessions] = pair;
  const cutoff = [isoDay(now), crashes.watermark, sessions.watermark];
  if (cutoff.some((d) => !d)) return [];
  const complete = isoDay(Date.parse(cutoff.sort()[0]) - 5 * day);
  const rows = [];
  for (const [date, count] of crashes.latest) {
    const population = sessions.latest.get(date);
    if (date < start || date > complete || count == null || !population)
      continue;
    rows.push({
      platform: "ios",
      source: "app_store_connect",
      metric: "crashes_per_100_sessions",
      report_date: date,
      rate_pct: (count * 100) / population,
      population_count: population,
    });
  }
  return rows;
}

module.exports = { appStoreRows, readSegment };
if (require.main === module && storeImportReady("ios"))
  appStoreRows()
    .then((rows) => publishRows(rows))
    .then((n) => {
      console.log("Published " + n + " complete iOS reliability observations.");
    })
    .catch((e) => {
      console.error(e.message);
      process.exitCode = 1;
    });

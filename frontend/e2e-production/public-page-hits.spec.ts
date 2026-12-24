import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { expect } from "@playwright/test";
import { test } from "../e2e/production-policy-fixture";

test("public page hits preserve default logging and count only opted-in canonical documents", async ({ request }) => {
  const log = process.env.NYXID_NGINX_ACCESS_LOG;
  if (!log) throw new Error("The frontend nginx access log is required");
  const contents = () => readFileSync(log, "utf8");
  const start = contents().length;
  const enabled = process.env.NYXID_PUBLIC_PAGE_HITS === "true";

  const canary = "PUBLIC_PAGE_HIT_PRIVATE_FIXTURE";
  const documentHeaders = {
    "sec-fetch-dest": "document",
    "user-agent": canary,
    cookie: `nyx_session=${canary}`,
    referer: `https://private.example.test/${canary}`,
  };
  const canonical = await request.get(`/pricing?search=${canary}`, { headers: documentHeaders });
  expect(canonical.status()).toBe(200);
  expect(canonical.headers()["content-type"]).toContain("text/html");
  const etag = canonical.headers().etag;
  expect(etag).toBeTruthy();
  if (enabled) {
    await expect.poll(() => contents().slice(start)).toBe('{"event":"nyxid.public_page_hit","page":"en:pricing"}\n');
  } else {
    await expect.poll(() => contents().slice(start)).toMatch(/"GET \/pricing HTTP\/1\.1" 200 \d+ "-" "PUBLIC_PAGE_HIT_PRIVATE_FIXTURE" upstream_status=/);
  }

  const cached = await request.get("/pricing", {
    headers: { ...documentHeaders, "if-none-match": etag! },
  });
  expect(cached.status()).toBe(304);
  expect((await request.head("/pricing")).status()).toBe(200);
  expect((await request.get("/pricing", { headers: { "sec-fetch-dest": "document:en:" } })).status()).toBe(200);

  const redirect = await request.get("/nyxbot/?lang=zh", { maxRedirects: 0 });
  expect(redirect.status()).toBe(301);
  expect(redirect.headers().location).toBe("/zh/nyxbot");
  expect((await request.get(redirect.headers().location!)).status()).toBe(200);
  expect((await request.get("/docs")).status()).toBe(200);

  const malformedHeaders = { "sec-fetch-dest": "document:en:" };
  expect((await request.get("/frontend/health", { headers: malformedHeaders })).status()).toBe(200);
  expect((await request.get("/dashboard", { headers: documentHeaders })).status()).toBe(200);
  expect((await request.get(`/preview/${canary}`)).status()).toBe(404);
  expect((await request.get("/not-published-for-hit-test")).status()).toBe(404);
  expect((await request.get("/api/v1/public/config")).status()).toBe(200);
  expect((await request.get("/public-page-hit-labels.json")).status()).toBe(404);
  expect((await request.get("/build-version.json")).status()).toBe(200);
  await expect.poll(() => contents().slice(start)).toContain('"GET /build-version.json HTTP/1.1" 200');

  const logSlice = contents().slice(start);
  expect(logSlice).toContain('"GET /frontend/health HTTP/1.1" 200');
  expect(logSlice).toContain('"GET /dashboard HTTP/1.1" 200');
  expect(logSlice).toContain('"HEAD /pricing HTTP/1.1" 200');
  expect(logSlice).toContain('"GET /pricing HTTP/1.1" 200');
  const hits = logSlice.split("\n").filter((line) => line.startsWith('{"event":"nyxid.public_page_hit"'));
  expect(hits.join("\n")).not.toContain(canary);
  expect(hits.map((line) => JSON.parse(line))).toEqual(enabled ? [
    { event: "nyxid.public_page_hit", page: "en:pricing" },
    { event: "nyxid.public_page_hit", page: "en:pricing" },
    { event: "nyxid.public_page_hit", page: "zh:nyxbot" },
    { event: "nyxid.public_page_hit", page: "en:docs" },
  ] : []);
  if (enabled) {
    expect(logSlice).not.toMatch(/"GET \/(?:zh\/nyxbot|docs) HTTP\/1\.1" 200/);
    expect(logSlice).not.toMatch(/"GET \/pricing HTTP\/1\.1" (?:200|304) \d+ "-" "PUBLIC_PAGE_HIT_PRIVATE_FIXTURE"/);
  } else {
    expect(logSlice).toContain('"GET /pricing HTTP/1.1" 304');
    expect(logSlice).toContain('"GET /zh/nyxbot HTTP/1.1" 200');
  }
  const report = spawnSync("python3", ["scripts/report-public-page-hits.py"], { input: logSlice, encoding: "utf8" });
  expect(report.status).toBe(0);
  expect(JSON.parse(report.stdout)).toEqual(enabled
    ? { total: 4, pages: { "en:pricing": 2, "zh:nyxbot": 1, "en:docs": 1 } }
    : { total: 0, pages: {} });
});

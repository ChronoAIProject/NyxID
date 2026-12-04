import test from "node:test";
import assert from "node:assert/strict";
import { createServer } from "node:http";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, readdir, rm, realpath } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { canonicalDigest, syncBlog, validateSnapshot } from "./cms-blog-sync.mjs";
import { buildCmsBlogImage } from "./cms-blog-image.mjs";
import { cmsBlogMedia } from "./cms-blog-vite.ts";

function snapshot(origin, overrides = {}) {
  const value = {
    schemaVersion: 1, websiteId: "test-site", articles: [{
      id: "test-article", slug: "real-content", locale: "en", translationGroupId: null,
      title: "Approved article", description: "Contract fixture used only in tests.",
      bodyMarkdown: "# Approved content", publishedAt: "2026-12-04T00:00:00.000Z",
      updatedAt: "2026-12-04T00:00:00.000Z", author: { name: "Test author" },
      source: { releaseId: "release-one", revisionId: "revision-one", contentDigest: "a".repeat(64), approvalId: "approval-one" },
      ...overrides,
    }],
  };
  return { ...value, revision: canonicalDigest(value) };
}

async function fixture(t, handler) {
  const root = await mkdtemp(path.join(tmpdir(), "cms-blog-sync-"));
  const server = createServer(handler);
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  const baseUrl = `http://127.0.0.1:${server.address().port}`;
  t.after(async () => {
    await new Promise((resolve) => server.close(resolve));
    await rm(root, { recursive: true, force: true });
  });
  return { root, baseUrl, websiteId: "test-site", allowLocalHttp: true };
}

test("imports an approved snapshot and withdraws articles without stale media", async (t) => {
  const bytes = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=", "base64");
  const hash = createHash("sha256").update(bytes).digest("hex"), filename = `${hash}.png`;
  const mediaPath = `/api/public/websites/test-site/media/${filename}`;
  let value, mediaRequests = 0;
  const config = await fixture(t, (req, res) => {
    if (req.url === mediaPath) {
      mediaRequests++;
      res.setHeader("Content-Type", "image/png"); res.end(bytes); return;
    }
    res.setHeader("Content-Type", "application/json"); res.end(JSON.stringify(value));
  });
  // Exercise the real Vite asset hook without starting a build or touching dist.
  async function emittedMedia(snapshotFile) {
    const previous = process.env.CMS_BLOG_SNAPSHOT_FILE;
    process.env.CMS_BLOG_SNAPSHOT_FILE = snapshotFile;
    try {
      const plugin = cmsBlogMedia(config.root), emitted = [];
      await plugin.buildStart.call({});
      await plugin.generateBundle.call({ emitFile: (asset) => emitted.push(asset) });
      return emitted;
    } finally {
      if (previous === undefined) delete process.env.CMS_BLOG_SNAPSHOT_FILE;
      else process.env.CMS_BLOG_SNAPSHOT_FILE = previous;
    }
  }
  value = snapshot(config.baseUrl, {
    bodyMarkdown: `![Approved image](${config.baseUrl}${mediaPath})`,
    heroImage: { url: `${config.baseUrl}${mediaPath}`, alt: "Approved image" },
  });
  const first = await syncBlog(config);
  assert.equal(first.mediaCount, 1, "body and hero references share one verified asset");
  assert.equal(JSON.parse(await readFile(first.snapshotFile, "utf8")).articles[0].title, "Approved article");
  const oldBundle = await realpath(path.join(config.root, "current"));
  assert.deepEqual(await readFile(path.join(oldBundle, "media", filename)), bytes);
  assert.deepEqual(await emittedMedia(first.snapshotFile), [{ type: "asset", fileName: `cms-media/${filename}`, source: bytes }]);
  const empty = { schemaVersion: 1, websiteId: "test-site", articles: [] };
  value = { ...empty, revision: canonicalDigest(empty) };
  const second = await syncBlog(config);
  assert.equal(second.articleCount, 0);
  assert.equal(second.mediaCount, 0);
  const currentBundle = await realpath(path.join(config.root, "current"));
  assert.notEqual(currentBundle, oldBundle);
  assert.deepEqual(JSON.parse(await readFile(path.join(currentBundle, "cms-blog.json"), "utf8")).articles, []);
  assert.deepEqual(await readdir(path.join(currentBundle, "media")), []);
  await assert.rejects(readFile(path.join(currentBundle, "media", filename)), { code: "ENOENT" });
  assert.deepEqual(await readFile(path.join(oldBundle, "media", filename)), bytes, "prior immutable bundle remains available locally");
  assert.deepEqual(await emittedMedia(second.snapshotFile), [], "retained prior media must not enter the new build");
  assert.equal(mediaRequests, 1, "withdrawal does not fetch stale media");
});

test("failed or redirected sync preserves the last complete snapshot", async (t) => {
  let status = 200; let value;
  const config = await fixture(t, (_req, res) => {
    res.statusCode = status;
    res.setHeader("Content-Type", "application/json");
    if (status === 302) res.setHeader("Location", "https://example.org/private");
    res.end(JSON.stringify(value));
  });
  value = snapshot(config.baseUrl);
  await syncBlog(config);
  const before = await realpath(path.join(config.root, "current"));
  for (const failed of [503, 302]) {
    status = failed;
    await assert.rejects(syncBlog(config), /CMS_HTTP/);
    assert.equal(await realpath(path.join(config.root, "current")), before);
  }
});

test("rejects wrong website, tampering, unexpected fields and private or foreign media", () => {
  const baseUrl = "https://cms.example.org";
  const config = { websiteId: "test-site", origin: baseUrl };
  const valid = snapshot(baseUrl);
  assert.throws(() => validateSnapshot(valid, { ...config, websiteId: "another-site" }), /WEBSITE/);
  assert.throws(() => validateSnapshot({ ...valid, revision: "f".repeat(64) }, config), /DIGEST/);
  assert.throws(() => validateSnapshot({ ...valid, draft: "private" }, config), /SCHEMA/);
  for (const url of ["https://cms.example.org/api/cms/assets/private", "https://foreign.example.org/image.png", "data:image/png;base64,aGVsbG8="]) {
    assert.throws(() => validateSnapshot(snapshot(baseUrl, { bodyMarkdown: `![image](${url})` }), config), /MEDIA/);
  }
});

test("copies and verifies exact approved image bytes and detects changes during sync", async (t) => {
  const bytes = Buffer.from("89504e470d0a1a0a00000000", "hex");
  const { createHash } = await import("node:crypto");
  const hash = createHash("sha256").update(bytes).digest("hex");
  let value; let corrupt = false; let exportReads = 0; let change = false;
  const config = await fixture(t, (req, res) => {
    if (req.url.includes("/media/")) {
      res.setHeader("Content-Type", "image/png"); res.end(corrupt ? Buffer.from("bad") : bytes); return;
    }
    exportReads++;
    const current = change && exportReads % 2 === 0 ? snapshot(config.baseUrl) : value;
    res.setHeader("Content-Type", "application/json"); res.end(JSON.stringify(current));
  });
  value = snapshot(config.baseUrl, { bodyMarkdown: `![approved][image]\n\n[image]: ${config.baseUrl}/api/public/websites/test-site/media/${hash}.png` });
  const result = await syncBlog(config);
  assert.deepEqual(await readFile(path.join(path.dirname(await realpath(result.snapshotFile)), "media", `${hash}.png`)), bytes);
  corrupt = true;
  await assert.rejects(syncBlog(config), /MEDIA/);
  corrupt = false; change = true; exportReads = 0;
  await assert.rejects(syncBlog(config), /CHANGED/);
});

test("rejects unencrypted remote CMS configuration", async () => {
  await assert.rejects(syncBlog({ root: "/unused", baseUrl: "http://cms.example.org", websiteId: "test-site", allowLocalHttp: true }), /HTTPS/);
});

test("a cached Docker build cannot bypass a fresh CMS withdrawal check", async (t) => {
  let value;
  const config = await fixture(t, (_req, res) => { res.setHeader("Content-Type", "application/json"); res.end(JSON.stringify(value)); });
  value = snapshot(config.baseUrl);
  let called = false;
  await assert.rejects(buildCmsBlogImage({ config, root: config.root, build: async (command, args) => {
    called = true;
    assert.equal(command, "docker"); assert.ok(args.includes(`CMS_BLOG_EXPECTED_REVISION=${value.revision}`));
    // An already cached image still exists, while publication authority is revoked.
    const empty = { schemaVersion: 1, websiteId: "test-site", articles: [] };
    value = { ...empty, revision: canonicalDigest(empty) };
  } }), /CMS_CHANGED_DURING_BUILD/);
  assert.equal(called, true);
});

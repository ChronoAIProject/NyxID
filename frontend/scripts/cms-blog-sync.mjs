import { createHash, randomUUID } from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { unified } from "unified";
import remarkParse from "remark-parse";

const MAX_EXPORT = 8_000_000;
const MAX_IMAGE = 5_000_000;
const MAX_MEDIA = 50_000_000;
const HEX = /^[a-f0-9]{64}$/;
const SITE = /^[a-z0-9][a-z0-9_-]{0,79}$/;
const MIME = { png: "image/png", jpg: "image/jpeg", gif: "image/gif", webp: "image/webp" };
const parser = unified().use(remarkParse);
const frontendRoot = fileURLToPath(new URL("../", import.meta.url));

function requireValue(ok, code) {
  if (!ok) throw new Error(code);
}

function canonical(value) {
  if (Array.isArray(value)) return value.map(canonical);
  if (value && typeof value === "object") return Object.fromEntries(Object.keys(value).sort().map((key) => [key, canonical(value[key])]));
  return value;
}

export function canonicalDigest(value) {
  return createHash("sha256").update(JSON.stringify(canonical(value))).digest("hex");
}

function fields(value, required, optional = []) {
  requireValue(value && typeof value === "object" && !Array.isArray(value), "CMS_SCHEMA");
  requireValue(required.every((key) => Object.hasOwn(value, key)) && Object.keys(value).every((key) => [...required, ...optional].includes(key)), "CMS_SCHEMA");
}

function text(value, maximum = 200) {
  requireValue(typeof value === "string" && value.trim().length > 0 && value.length <= maximum && !value.includes("\u0000"), "CMS_SCHEMA");
}

function imageUrls(markdown) {
  const tree = parser.parse(markdown), nodes = [], definitions = new Map();
  const stack = [tree];
  while (stack.length) {
    const node = stack.pop();
    nodes.push(node);
    if (node.type === "definition") definitions.set(node.identifier.toUpperCase(), node.url);
    if (node.children) stack.push(...node.children);
  }
  return nodes.filter((node) => node.type === "image" || node.type === "imageReference").map((node) => {
    const url = node.type === "image" ? node.url : definitions.get(node.identifier.toUpperCase());
    requireValue(typeof url === "string", "CMS_MEDIA_REFERENCE");
    return url;
  });
}

function mediaReference(value, websiteId, origin) {
  let url;
  try { url = new URL(value); } catch { throw new Error("CMS_MEDIA_URL"); }
  const prefix = `/api/public/websites/${websiteId}/media/`;
  const filename = url.pathname.startsWith(prefix) ? url.pathname.slice(prefix.length) : "";
  const match = /^([a-f0-9]{64})\.(png|jpg|gif|webp)$/.exec(filename);
  requireValue(match && !url.search && !url.hash && !url.username && !url.password && (!origin || url.origin === origin), "CMS_MEDIA_URL");
  requireValue(url.protocol === "https:" || (url.protocol === "http:" && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname)), "CMS_MEDIA_URL");
  return { url: url.href, filename, sha256: match[1], mime: MIME[match[2]], extension: match[2] };
}

/** Validate the public boundary before any data can enter a browser bundle. */
export function validateSnapshot(value, { websiteId, origin, allowDisabled = false } = {}) {
  fields(value, ["schemaVersion", "websiteId", "revision", "articles"]);
  requireValue(value.schemaVersion === 1 && Array.isArray(value.articles) && value.articles.length <= 100, "CMS_SCHEMA");
  requireValue(value.websiteId === websiteId, "CMS_WEBSITE_MISMATCH");
  requireValue(SITE.test(value.websiteId) || (allowDisabled && value.websiteId === "" && value.articles.length === 0), "CMS_WEBSITE_INVALID");
  const routes = new Set(), translations = new Set(), ids = new Set(), media = new Map();
  for (const article of value.articles) {
    fields(article, ["id", "slug", "locale", "translationGroupId", "title", "description", "bodyMarkdown", "publishedAt", "updatedAt", "author", "source"], ["heroImage"]);
    text(article.id); text(article.title, 300); text(article.description, 1000); text(article.bodyMarkdown, 2_000_000);
    requireValue(Buffer.byteLength(article.bodyMarkdown, "utf8") <= 2_000_000, "CMS_ARTICLE_LIMIT");
    requireValue(/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(article.slug) && article.slug.length <= 120 && ["en", "zh"].includes(article.locale), "CMS_SCHEMA");
    for (const date of [article.publishedAt, article.updatedAt]) requireValue(typeof date === "string" && /^\d{4}-\d{2}-\d{2}T/.test(date) && date.length <= 35 && Number.isFinite(Date.parse(date)), "CMS_SCHEMA");
    requireValue(Date.parse(article.updatedAt) >= Date.parse(article.publishedAt), "CMS_SCHEMA");
    fields(article.author, ["name"]); text(article.author.name);
    fields(article.source, ["releaseId", "revisionId", "contentDigest", "approvalId"]);
    for (const key of ["releaseId", "revisionId", "approvalId"]) text(article.source[key]);
    requireValue(HEX.test(article.source.contentDigest), "CMS_SCHEMA");
    const route = `${article.locale}/${article.slug}`, id = `${article.locale}/${article.id}`;
    requireValue(!routes.has(route) && !ids.has(id), "CMS_DUPLICATE_ARTICLE"); routes.add(route); ids.add(id);
    if (article.translationGroupId !== null) {
      text(article.translationGroupId);
      const translation = `${article.translationGroupId}/${article.locale}`;
      requireValue(!translations.has(translation), "CMS_DUPLICATE_TRANSLATION"); translations.add(translation);
    }
    const urls = imageUrls(article.bodyMarkdown);
    if (article.heroImage !== undefined) {
      fields(article.heroImage, ["url", "alt"]); text(article.heroImage.alt, 500); urls.push(article.heroImage.url);
    }
    for (const url of urls) {
      const reference = mediaReference(url, value.websiteId, origin);
      requireValue(!media.has(reference.filename) || media.get(reference.filename).url === reference.url, "CMS_MEDIA_COLLISION");
      media.set(reference.filename, reference);
    }
  }
  requireValue(media.size <= 100, "CMS_MEDIA_LIMIT");
  const { revision, ...payload } = value;
  requireValue(HEX.test(revision) && canonicalDigest(payload) === revision, "CMS_DIGEST_MISMATCH");
  return [...media.values()];
}

function cmsOrigin(baseUrl, allowLocalHttp) {
  let url;
  try { url = new URL(baseUrl); } catch { throw new Error("CMS_BASE_URL_REQUIRED"); }
  requireValue(!url.username && !url.password && !url.search && !url.hash && url.pathname === "/", "CMS_BASE_URL_ORIGIN_ONLY");
  requireValue(url.protocol === "https:" || (allowLocalHttp === true && url.protocol === "http:" && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname)), "CMS_HTTPS_REQUIRED");
  return url.origin;
}

async function request(url, maximum, expectedType) {
  const response = await fetch(url, { redirect: "manual", signal: AbortSignal.timeout(20000), headers: { Accept: expectedType } });
  requireValue(response.status === 200, `CMS_HTTP_${response.status}`);
  requireValue(response.headers.get("content-type")?.split(";")[0].trim().toLowerCase() === expectedType, "CMS_CONTENT_TYPE");
  const declared = response.headers.get("content-length");
  requireValue(declared === null || (Number.isSafeInteger(Number(declared)) && Number(declared) >= 0 && Number(declared) <= maximum), "CMS_RESPONSE_LIMIT");
  const chunks = []; let length = 0;
  for await (const chunk of response.body) {
    length += chunk.byteLength;
    requireValue(length <= maximum, "CMS_RESPONSE_LIMIT"); chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

function verifyMedia(bytes, reference) {
  requireValue(createHash("sha256").update(bytes).digest("hex") === reference.sha256, "CMS_MEDIA_DIGEST");
  const valid = reference.extension === "png" ? bytes.subarray(0, 8).equals(Buffer.from("89504e470d0a1a0a", "hex"))
    : reference.extension === "jpg" ? bytes[0] === 0xff && bytes[1] === 0xd8 && bytes[2] === 0xff
    : reference.extension === "gif" ? /^GIF8[79]a$/.test(bytes.subarray(0, 6).toString("ascii"))
    : bytes.subarray(0, 4).toString("ascii") === "RIFF" && bytes.subarray(8, 12).toString("ascii") === "WEBP";
  requireValue(valid, "CMS_MEDIA_SIGNATURE");
}

export async function loadBlogBundle(snapshotFile) {
  const raw = await fs.readFile(snapshotFile);
  requireValue(raw.length <= MAX_EXPORT, "CMS_RESPONSE_LIMIT");
  const snapshot = JSON.parse(raw.toString("utf8"));
  const references = validateSnapshot(snapshot, { websiteId: snapshot.websiteId, allowDisabled: true });
  const media = []; let length = 0;
  for (const reference of references) {
    const bytes = await fs.readFile(path.join(path.dirname(snapshotFile), "media", reference.filename));
    length += bytes.length;
    requireValue(bytes.length <= MAX_IMAGE && length <= MAX_MEDIA, "CMS_MEDIA_LIMIT");
    verifyMedia(bytes, reference); media.push({ ...reference, bytes });
  }
  return { snapshot, media };
}

/** Failed synchronization never replaces the previous complete bundle. */
export async function syncBlog({ root = path.join(frontendRoot, ".cms-blog"), baseUrl, websiteId, allowLocalHttp = false, expectedRevision } = {}) {
  const origin = cmsOrigin(baseUrl, allowLocalHttp);
  requireValue(typeof websiteId === "string" && SITE.test(websiteId), "CMS_WEBSITE_REQUIRED");
  const url = `${origin}/api/public/websites/${websiteId}/export`;
  async function fetchSnapshot() {
    const value = JSON.parse((await request(url, MAX_EXPORT, "application/json")).toString("utf8"));
    const media = validateSnapshot(value, { websiteId, origin });
    requireValue(!expectedRevision || value.revision === expectedRevision, "CMS_REVISION_MISMATCH");
    return { value, media };
  }
  const { value, media } = await fetchSnapshot();
  const temporary = path.join(root, `.pending-${randomUUID()}`);
  await fs.mkdir(path.join(temporary, "media"), { recursive: true });
  try {
    let length = 0;
    for (const reference of media) {
      const bytes = await request(reference.url, MAX_IMAGE, reference.mime);
      length += bytes.length; requireValue(length <= MAX_MEDIA, "CMS_MEDIA_LIMIT"); verifyMedia(bytes, reference);
      await fs.writeFile(path.join(temporary, "media", reference.filename), bytes, { flag: "wx" });
    }
    requireValue((await fetchSnapshot()).value.revision === value.revision, "CMS_CHANGED_DURING_SYNC");
    await fs.writeFile(path.join(temporary, "cms-blog.json"), JSON.stringify(value, null, 2) + "\n", { flag: "wx" });
    const exports = path.join(root, "exports"); await fs.mkdir(exports, { recursive: true });
    // Unique local bundle names avoid replacing an in-use build while retaining its source revision.
    const bundle = path.join(exports, `${value.revision}-${randomUUID()}`);
    await fs.rename(temporary, bundle);
    const next = path.join(root, `.current-${randomUUID()}`);
    await fs.symlink(path.relative(root, bundle), next, "dir");
    await fs.rename(next, path.join(root, "current"));
    return { snapshotFile: path.join(bundle, "cms-blog.json"), revision: value.revision, articleCount: value.articles.length, mediaCount: media.length };
  } finally {
    await fs.rm(temporary, { recursive: true, force: true });
  }
}

export function configFromEnvironment(env = process.env) {
  return { baseUrl: env.CMS_BLOG_BASE_URL, websiteId: env.CMS_BLOG_WEBSITE_ID, allowLocalHttp: env.CMS_BLOG_ALLOW_LOCAL_HTTP === "1", expectedRevision: env.CMS_BLOG_EXPECTED_REVISION };
}

export async function assertCurrentExport(config, revision) {
  requireValue(HEX.test(revision), "CMS_REVISION_REQUIRED");
  const origin = cmsOrigin(config.baseUrl, config.allowLocalHttp);
  requireValue(SITE.test(config.websiteId), "CMS_WEBSITE_REQUIRED");
  const value = JSON.parse((await request(`${origin}/api/public/websites/${config.websiteId}/export`, MAX_EXPORT, "application/json")).toString("utf8"));
  validateSnapshot(value, { websiteId: config.websiteId, origin });
  requireValue(value.revision === revision, "CMS_CHANGED_DURING_BUILD");
}

export async function loadEnvironment() {
  const local = path.join(frontendRoot, ".env.cms-blog.local");
  try { await fs.access(local); } catch (error) { if (error.code === "ENOENT") return; throw error; }
  process.loadEnvFile(local);
}

export function safeFailure(error) {
  return /^CMS_[A-Z0-9_]+$/.test(error?.message || "") ? error.message : "CMS_SYNC_FAILED";
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    await loadEnvironment();
    const config = configFromEnvironment();
    if (process.argv.includes("--check-current")) {
      await assertCurrentExport(config, config.expectedRevision);
      console.info("CMS export revision is current");
    } else {
      const result = await syncBlog(config);
      console.info(JSON.stringify(result));
    }
  } catch (error) {
    console.error(`CMS sync failed [trace=${randomUUID()}]: ${safeFailure(error)}`); process.exitCode = 1;
  }
}

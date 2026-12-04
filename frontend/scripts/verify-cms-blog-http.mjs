import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import path from "node:path";
import { loadBlogBundle } from "./cms-blog-sync.mjs";

const base = process.env.PUBLIC_TEST_ORIGIN || "http://127.0.0.1:4198";
const canonicalOrigin = process.env.NYXID_PUBLIC_ORIGIN || base;
const snapshotFile = path.resolve(process.env.CMS_BLOG_SNAPSHOT_FILE || ".cms-blog/current/cms-blog.json");
const { snapshot, media } = await loadBlogBundle(snapshotFile);
const escape = (value) => value.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;").replaceAll('"', "&quot;").replaceAll("'", "&#x27;");
async function get(route, status = 200) {
  const response = await fetch(new URL(route, base), { redirect: "manual", signal: AbortSignal.timeout(10000) });
  assert.equal(response.status, status, route);
  assert.equal(response.headers.get("x-content-type-options"), "nosniff", route);
  return response;
}
for (const locale of ["en", "zh"]) {
  const index = await (await get(locale === "zh" ? "/zh/blog" : "/blog")).text();
  for (const article of snapshot.articles.filter((item) => item.locale === locale)) assert.ok(index.includes(escape(article.title)), "Article is present in static listing");
}
for (const article of snapshot.articles) {
  const route = `${article.locale === "zh" ? "/zh" : ""}/blog/${article.slug}`;
  const response = await get(route), html = await response.text();
  assert.match(response.headers.get("content-type"), /text\/html/);
  assert.ok(html.includes(escape(article.title)), "Article title is present before JavaScript");
  assert.match(html, /BlogPosting/);
  assert.match(html, /rel="canonical"/);
  assert.ok(html.includes(`href="${escape(canonicalOrigin + route)}"`), "Canonical uses configured public origin");
  const mirror = await get(`/read/${article.locale}/blog/${article.slug}.md`);
  assert.match(mirror.headers.get("content-type"), /text\/markdown/);
  assert.ok((await mirror.text()).includes(article.title));
  const other = article.locale === "en" ? "zh" : "en";
  if (!snapshot.articles.some((candidate) => candidate.slug === article.slug && candidate.locale === other)) await get(`${other === "zh" ? "/zh" : ""}/blog/${article.slug}`, 404);
}
for (const image of media) {
  const response = await get(`/cms-media/${image.filename}`);
  assert.equal(response.headers.get("content-type"), image.mime);
  assert.equal(createHash("sha256").update(Buffer.from(await response.arrayBuffer())).digest("hex"), image.sha256);
}
await get("/blog/cms-unpublished-probe", 404);
await get("/cms-media/" + "0".repeat(64) + ".png", 404);
console.info(JSON.stringify({ revision: snapshot.revision, articles: snapshot.articles.length, images: media.length, status: "passed" }));

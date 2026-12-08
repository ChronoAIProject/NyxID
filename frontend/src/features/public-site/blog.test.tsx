// @vitest-environment node
import { describe, expect, it } from "vitest";
import { renderToString } from "react-dom/server";
import { blogMediaPath, createBlogCatalog, parseBlogSnapshot } from "./blog-catalog";
import { PublicBlogArticle } from "./blog-pages";
import { loadPublicPage } from "./router";
import { metadataHead } from "./metadata";
import type { BlogArticle, BlogSnapshot } from "./blog-types";
import { renderPage } from "../../../scripts/public-render";
import { Window } from "happy-dom";
import { unified } from "unified";
import remarkParse from "remark-parse";
// @ts-expect-error Build-only JavaScript module.
import { semanticMarkdown } from "../../../scripts/public-content.mjs";
// @ts-expect-error Build-only JavaScript module.
import { blogImagePaths } from "../../../scripts/public-blog-contract.mjs";

function article(overrides: Partial<BlogArticle> = {}): BlogArticle {
  return {
    id: "article-en", slug: "approved-story", locale: "en", translationGroupId: "story",
    title: "An approved story", description: "A real editorial summary for this published article.",
    bodyMarkdown: "## A useful heading\n\nApproved **content**.\n\n<script>secret()</script>\n\n[unsafe](javascript:alert(1))",
    publishedAt: "2026-12-04T01:00:00.000Z", updatedAt: "2026-12-04T02:00:00.000Z",
    author: { name: "Editorial team" },
    source: { releaseId: "release", revisionId: "revision", contentDigest: "a".repeat(64), approvalId: "approval" },
    ...overrides,
  };
}
function snapshot(articles: BlogArticle[]): BlogSnapshot {
  return { schemaVersion: 1, websiteId: "website", revision: "b".repeat(64), articles };
}
const noDocs = async () => { throw new Error("Unexpected docs read"); };

describe("CMS public blog catalog", () => {
  it("rejects invalid paths, missing provenance and ambiguous translations", () => {
    expect(() => parseBlogSnapshot(snapshot([article({ slug: "../private" })]))).toThrow();
    expect(() => parseBlogSnapshot(snapshot([article({ source: undefined as never })]))).toThrow();
    expect(() => createBlogCatalog(snapshot([article(), article({ id: "other", slug: "other" })]))).toThrow();
    expect(() => parseBlogSnapshot({ ...snapshot([article()]), websiteId: "" })).toThrow();
  });
  it("lists only the requested locale and links real translations with different slugs", () => {
    const en = article(), zh = article({ id: "article-zh", slug: "approved-story-zh", locale: "zh" });
    const catalog = createBlogCatalog(snapshot([en, zh]));
    expect(catalog.list("en")).toEqual([en]);
    expect(catalog.find("/blog/approved-story", "zh")).toBeUndefined();
    expect(catalog.alternates(en)).toEqual([
      { locale: "en", path: "/blog/approved-story" },
      { locale: "zh", path: "/zh/blog/approved-story-zh" },
    ]);
  });
  it("does not infer translation links from a shared slug without an explicit group", () => {
    const en = article({ translationGroupId: null });
    const catalog = createBlogCatalog(snapshot([en, article({ id: "zh", locale: "zh", translationGroupId: null })]));
    expect(catalog.alternates(en)).toEqual([{ locale: "en", path: "/blog/approved-story" }]);
  });
  it("renders approved Markdown without executable HTML or unsafe URLs", () => {
    const html = renderToString(<PublicBlogArticle article={article()} />);
    expect(html).toContain("<strong>content</strong>");
    expect(html).not.toContain("<script");
    expect(html).not.toContain("javascript:");
    expect(html.match(/<h1[ >]/g)).toHaveLength(1);
  });
  it("maps only exact website media references to bundled bytes", () => {
    const mediaPath = `/api/public/websites/website/media/${"c".repeat(64)}.png`;
    expect(blogMediaPath(`https://cms.example${mediaPath}`, "website")).toBe(`/cms-media/${"c".repeat(64)}.png`);
    expect(blogMediaPath(mediaPath, "website")).toBe(`/cms-media/${"c".repeat(64)}.png`);
    expect(blogMediaPath(`http://127.0.0.1:3100${mediaPath}`, "website")).toBe(`/cms-media/${"c".repeat(64)}.png`);
    for (const value of [`//cms.example${mediaPath}`, `http://cms.example${mediaPath}`, `${mediaPath}?private=1`, mediaPath.replace("website/media", "other/media"), "https://cms.example/api/media/private"]) {
      expect(blogMediaPath(value, "website"), value).toBeUndefined();
    }
    const html = renderToString(<PublicBlogArticle websiteId="website" article={article({ bodyMarkdown: `![Approved](${mediaPath})\n\n![Remote](https://external.example/image.png)` })} />);
    expect(html).toContain(`/cms-media/${"c".repeat(64)}.png`);
    expect(html).not.toContain("external.example");
    expect(html).not.toContain("/api/public/");
  });
  it("allows inert CMS API examples while rejecting actual unbundled image resources", () => {
    const doc = new Window().document;
    doc.write(renderToString(<PublicBlogArticle article={article({ bodyMarkdown: "The publication endpoint is `/api/public/websites/product-blog/export`.\n\n```http\nGET /api/public/websites/product-blog/export\n```" })} />));
    expect(doc.querySelector("code")?.textContent).toBe("/api/public/websites/product-blog/export");
    expect(blogImagePaths(doc)).toEqual([]);
    const image = doc.createElement("img");
    image.src = `https://cms.example/api/public/websites/product-blog/media/${"a".repeat(64)}.png`;
    doc.querySelector(".public-blog")!.append(image);
    expect(() => blogImagePaths(doc)).toThrow(/bundled media/);
    image.src = `/cms-media/${"a".repeat(64)}.png`;
    expect(blogImagePaths(doc)).toEqual([`cms-media/${"a".repeat(64)}.png`]);
  });
  it("SSR exposes only actual translations and preserves rich Markdown mirrors", async () => {
    const en = article({ bodyMarkdown: "## Instructions\n\n[Read the instructions](#instructions)\n\n~~~~markdown\n```js\nconst greeting = 'hello';\n```\n~~~~\n\n| Tool | Status |\n| --- | --- |\n| CLI | Ready |" });
    const zh = article({ id: "article-zh", slug: "approved-story-zh", locale: "zh", title: "经过审核的文章" });
    const { html, meta } = await renderPage("/blog/approved-story", noDocs, createBlogCatalog(snapshot([en, zh])));
    const doc = new Window().document;
    doc.write(html);
    expect(doc.querySelector('#nav a[lang="zh-CN"]')?.getAttribute("href")).toBe("/zh/blog/approved-story-zh");
    expect(doc.querySelector('.public-blog-body a')?.getAttribute("href")).toBe("#blog-instructions");
    expect(doc.getElementById("blog-instructions")?.textContent).toBe("Instructions");
    const md = semanticMarkdown(html, meta, "test", "https://nyxid.ai");
    const tree = unified().use(remarkParse).parse(md.replace(/^---\n[\s\S]*?\n---\n/, ""));
    expect(tree.children.filter((node) => node.type === "code")).toEqual([expect.objectContaining({ lang: "markdown", value: "```js\nconst greeting = 'hello';\n```" })]);
    expect(md).toContain("| Tool | Status |");
    const single = await renderPage("/blog/approved-story", noDocs, createBlogCatalog(snapshot([en])));
    const singleDoc = new Window().document;
    singleDoc.write(single.html);
    expect(singleDoc.querySelector('#nav a[lang="zh-CN"]')).toBeNull();
    expect(singleDoc.querySelector('#foot a[lang="zh-CN"]')).toBeNull();
  });
  it("uses the approved catalog for details, SEO and unknown/withdrawn paths", async () => {
    const catalog = createBlogCatalog(snapshot([article()]));
    expect((await loadPublicPage("/blog", noDocs, catalog)).meta.indexable).toBe(true);
    expect((await loadPublicPage("/zh/blog", noDocs, catalog)).meta.indexable).toBe(false);
    const detail = await loadPublicPage("/blog/approved-story", noDocs, catalog);
    expect(detail.meta.kind).toBe("article");
    expect(metadataHead(detail.meta)).toContain('"@type":"BlogPosting"');
    expect(metadataHead(detail.meta)).not.toContain('hreflang="zh-Hans"');
    const missing = await loadPublicPage("/zh/blog/approved-story", noDocs, catalog);
    expect(missing.meta.indexable).toBe(false);
    expect(missing.meta.kind).not.toBe("article");
    const withdrawn = await loadPublicPage("/blog/approved-story", noDocs, createBlogCatalog(snapshot([])));
    expect(withdrawn.meta.indexable).toBe(false);
    expect(withdrawn.meta.kind).not.toBe("article");
  });
});

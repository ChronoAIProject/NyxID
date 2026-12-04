import snapshot from "@cms-blog-snapshot";
import type { BlogArticle, BlogLocale, BlogSnapshot, PublicAlternate } from "./blog-types";

function invalid(message: string): never {
  throw new Error(`[public-blog] Invalid publication snapshot: ${message}`);
}
function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) invalid("expected object");
  return value as Record<string, unknown>;
}
function required(value: unknown): asserts value is string {
  if (typeof value !== "string" || !value.trim()) invalid("missing required text");
}
function digest(value: unknown) {
  if (typeof value !== "string" || !/^[a-f0-9]{64}$/.test(value)) invalid("digest");
}
export function blogMediaPath(value: string, websiteId: string): string | undefined {
  if (!websiteId || /[\s\\]/.test(value) || !(/^https?:\/\//.test(value) || /^\/(?!\/)/.test(value))) return;
  try {
    const url = new URL(value, "https://public.invalid");
    const match = url.pathname.match(/^\/api\/public\/websites\/([^/]+)\/media\/([a-f0-9]{64}\.(?:png|jpg|gif|webp))$/);
    if (url.username || url.password || url.search || url.hash || !match || decodeURIComponent(match[1]!) !== websiteId) return;
    if (url.protocol !== "https:" && !(url.protocol === "http:" && ["127.0.0.1", "localhost", "[::1]"].includes(url.hostname))) return;
    return `/cms-media/${match[2]}`;
  } catch { return; }
}
/** Structural defense only: the build-time sync verifies the canonical revision and publication authority. */
export function parseBlogSnapshot(value: unknown): BlogSnapshot {
  const data = record(value);
  if (data.schemaVersion !== 1 || typeof data.websiteId !== "string" || !Array.isArray(data.articles)) invalid("schema");
  digest(data.revision);
  if (!data.websiteId && data.articles.length) invalid("articles need a configured website");
  for (const item of data.articles) {
    const article = record(item);
    for (const key of ["id", "slug", "title", "description", "bodyMarkdown", "publishedAt", "updatedAt"]) required(article[key]);
    if (!/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(article.slug as string)) invalid("article slug");
    if (!["en", "zh"].includes(article.locale as string)) invalid("article locale");
    if (article.translationGroupId !== null) required(article.translationGroupId);
    for (const key of ["publishedAt", "updatedAt"]) {
      if (!/^\d{4}-\d\d-\d\dT/.test(article[key] as string) || !Number.isFinite(Date.parse(article[key] as string))) invalid("article date");
    }
    required(record(article.author).name);
    const source = record(article.source);
    for (const key of ["releaseId", "revisionId", "approvalId"]) required(source[key]);
    digest(source.contentDigest);
    if (article.heroImage !== undefined) {
      const hero = record(article.heroImage);
      required(hero.url);
      if (typeof hero.alt !== "string" || !blogMediaPath(hero.url, data.websiteId)) invalid("hero image");
    }
  }
  return value as BlogSnapshot;
}
export function blogPath(article: Pick<BlogArticle, "slug" | "locale">): string {
  return `${article.locale === "zh" ? "/zh" : ""}/blog/${article.slug}`;
}
export function createBlogCatalog(value: unknown) {
  const snapshot = parseBlogSnapshot(value);
  const byPath = new Map<string, BlogArticle>();
  const groups = new Map<string, Map<BlogLocale, BlogArticle>>();
  const lists: Record<BlogLocale, BlogArticle[]> = { en: [], zh: [] };
  for (const article of snapshot.articles) {
    const path = blogPath(article);
    if (byPath.has(path)) invalid("duplicate article path");
    byPath.set(path, article);
    lists[article.locale].push(article);
    if (article.translationGroupId !== null) {
      const group = groups.get(article.translationGroupId) ?? new Map<BlogLocale, BlogArticle>();
      if (group.has(article.locale)) invalid("duplicate translation locale");
      group.set(article.locale, article);
      groups.set(article.translationGroupId, group);
    }
  }
  for (const list of Object.values(lists)) list.sort((a, b) => Date.parse(b.publishedAt) - Date.parse(a.publishedAt) || a.slug.localeCompare(b.slug));
  return {
    snapshot,
    list: (locale: BlogLocale): readonly BlogArticle[] => lists[locale],
    find: (route: string, locale: BlogLocale) => byPath.get(`${locale === "zh" ? "/zh" : ""}${route}`),
    alternates(article: BlogArticle): PublicAlternate[] {
      const group = article.translationGroupId === null ? undefined : groups.get(article.translationGroupId);
      return (["en", "zh"] as const).flatMap((locale) => {
        const translation = group?.get(locale) ?? (article.locale === locale ? article : undefined);
        return translation ? [{ locale, path: blogPath(translation) }] : [];
      });
    },
  };
}
export type BlogCatalog = ReturnType<typeof createBlogCatalog>;
export const blogCatalog = createBlogCatalog(snapshot);

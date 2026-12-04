import published from "../../../content/published.json";
import { blogCatalog, type BlogCatalog } from "./blog-catalog";
export type Locale = "en" | "zh";
export interface PublishedPage { id: string; route: string; locales: readonly Locale[]; indexable: boolean; kind?: "article" }
export function publicationPages(catalog: BlogCatalog): PublishedPage[] {
  const pages = new Map<string, PublishedPage>(published.map((p) => [p.route, { ...p, locales: p.locales as Locale[] }]));
  for (const article of catalog.snapshot.articles) {
    const route = `/blog/${article.slug}`;
    const page = pages.get(route);
    pages.set(route, { id: `cms:${article.id}`, route, locales: [...(page?.locales ?? []), article.locale], indexable: true, kind: "article" });
  }
  return [...pages.values()];
}
export const publishedPages = publicationPages(blogCatalog);
const pagesByRoute = new Map(publishedPages.map((page) => [page.route, page]));
export function publishedRoute(route: string) {
  return pagesByRoute.get(route);
}
export function publicationPath(route: string, locale: Locale) {
  return locale === "zh" ? `/zh${route === "/" ? "" : route}` : route;
}
export function parsePublicPath(pathname: string) {
  const path = pathname.replace(/\/$/, "") || "/";
  const locale: Locale =
    path === "/zh" || path.startsWith("/zh/") ? "zh" : "en";
  return { route: locale === "zh" ? path.slice(3) || "/" : path, locale };
}

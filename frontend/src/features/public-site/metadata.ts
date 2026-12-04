import { publicationPath, type Locale } from "./publication";
import { DEFAULT_PUBLIC_ORIGIN } from "../../../scripts/public-origin.mjs";
import type { PublicAlternate } from "./blog-types";
export const PUBLIC_ORIGIN = typeof __NYXID_PUBLIC_ORIGIN__ === "string"
  ? __NYXID_PUBLIC_ORIGIN__
  : DEFAULT_PUBLIC_ORIGIN;
export interface PublicMetadata {
  path: string;
  route: string;
  locale: Locale;
  title: string;
  description: string;
  translated: boolean;
  indexable: boolean;
  kind?: "article" | "blog-index";
  alternates?: readonly PublicAlternate[];
  article?: { publishedAt: string; updatedAt: string; author: string; image?: string };
}
export function escapeHtml(value: string) {
  return value.replace(
    /[&<>"']/g,
    (c) =>
      ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[
        c
      ]!,
  );
}
export function markdownPath(path: string, locale: Locale) {
  const route = locale === "zh" ? path.slice(3) || "/" : path;
  return `/read/${locale}/${route === "/" ? "home" : route.slice(1)}.md`;
}
export function metadataAlternates(meta: PublicMetadata): readonly PublicAlternate[] {
  return meta.alternates ?? (meta.translated ? (["en", "zh"] as const).map((locale) => ({ locale, path: publicationPath(meta.route, locale) })) : []);
}
export function metadataHead(meta: PublicMetadata, origin = PUBLIC_ORIGIN) {
  const e = escapeHtml,
    canonical = PUBLIC_ORIGIN + meta.path;
  const title = `${meta.title} · NyxID`;
  const available = metadataAlternates(meta);
  const alternates = available.length
    ? available
        .map(
          ({ locale, path }) =>
            `<link data-public-head rel="alternate" hreflang="${locale === "zh" ? "zh-Hans" : "en"}" href="${e(PUBLIC_ORIGIN + path)}">`,
        )
        .join("") +
      `<link data-public-head rel="alternate" hreflang="x-default" href="${e(PUBLIC_ORIGIN + (available.find((p) => p.locale === "en") ?? available[0]!).path)}">`
    : "";
  const image = meta.article?.image ? new URL(meta.article.image, PUBLIC_ORIGIN).href : `${PUBLIC_ORIGIN}/nyxid-coloured-logo.svg`;
  const schema = {
    "@context": "https://schema.org", "@type": meta.kind === "article" ? "BlogPosting" : "WebPage",
    name: meta.title, description: meta.description, url: canonical,
    inLanguage: meta.locale === "zh" ? "zh-CN" : "en",
    ...(meta.article ? { headline: meta.title, datePublished: meta.article.publishedAt, dateModified: meta.article.updatedAt,
      author: { "@type": "Person", name: meta.article.author }, image, mainEntityOfPage: canonical } : {}),
  };
  return `<title data-public-head>${e(title)}</title>
<meta data-public-head name="description" content="${e(meta.description)}">
<meta data-public-head name="robots" content="${meta.indexable && origin === PUBLIC_ORIGIN ? "index,follow" : "noindex,follow"}">
<link data-public-head rel="canonical" href="${e(canonical)}">${alternates}
<link data-public-head rel="alternate" type="text/markdown" href="${e(PUBLIC_ORIGIN + markdownPath(meta.path, meta.locale))}">
<meta data-public-head property="og:type" content="${meta.kind === "article" ? "article" : "website"}">
<meta data-public-head property="og:title" content="${e(title)}">
<meta data-public-head property="og:description" content="${e(meta.description)}">
<meta data-public-head property="og:url" content="${e(canonical)}">
<meta data-public-head property="og:locale" content="${meta.locale === "zh" ? "zh_CN" : "en_US"}">
<meta data-public-head property="og:image" content="${e(image)}">
${meta.article ? `<meta data-public-head property="article:published_time" content="${e(meta.article.publishedAt)}"><meta data-public-head property="article:modified_time" content="${e(meta.article.updatedAt)}">` : ""}
<meta data-public-head name="twitter:card" content="${meta.article?.image ? "summary_large_image" : "summary"}">
<meta data-public-head name="twitter:title" content="${e(title)}">
<meta data-public-head name="twitter:description" content="${e(meta.description)}">
<meta data-public-head name="twitter:image" content="${e(image)}">
<script data-public-head type="application/ld+json">${JSON.stringify(schema).replace(/</g, "\\u003c")}</script>`;
}
export function applyMetadata(meta: PublicMetadata) {
  document.head
    .querySelectorAll(
      '[data-public-head],title,meta[name="description"],meta[name="robots"],link[rel="canonical"],link[hreflang],meta[property^="og:"],meta[name^="twitter:"]',
    )
    .forEach((el) => el.remove());
  const template = document.createElement("template");
  template.innerHTML = metadataHead(meta, window.location.origin);
  document.head.append(template.content);
  document.documentElement.lang = meta.locale === "zh" ? "zh-CN" : "en";
}

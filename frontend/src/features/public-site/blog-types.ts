export type BlogLocale = "en" | "zh";
export interface BlogArticle {
  id: string;
  slug: string;
  locale: BlogLocale;
  translationGroupId: string | null;
  title: string;
  description: string;
  bodyMarkdown: string;
  publishedAt: string;
  updatedAt: string;
  author: { name: string };
  heroImage?: { url: string; alt: string };
  source: { releaseId: string; revisionId: string; contentDigest: string; approvalId: string };
}
export interface BlogSnapshot {
  schemaVersion: 1;
  websiteId: string;
  revision: string;
  articles: readonly BlogArticle[];
}
export interface PublicAlternate {
  locale: BlogLocale;
  path: string;
}

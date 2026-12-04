import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import rehypeSanitize from "rehype-sanitize";
import rehypeSlug from "rehype-slug";
import { NewsletterSignup } from "../website-a/optional-features";
import { blogPath, blogMediaPath, blogCatalog } from "./blog-catalog";
import { blogCopy } from "./blog-copy";
import footerDirectory from "./public-footer-links.json";
import type { BlogArticle, BlogLocale } from "./blog-types";
import "./blog.css";

const communityHref = footerDirectory.flatMap((group) => group.links)
  .find(([, label]) => label === "Discord")?.[0];

function articleDate(value: string, locale: BlogLocale) {
  return new Intl.DateTimeFormat(locale === "zh" ? "zh-CN" : "en", {
    year: "numeric", month: "long", day: "numeric", timeZone: "UTC",
  }).format(new Date(value));
}
/** Shared fallback for navigation from the authenticated application's router. */
export function PublicBlogRoute({ route, locale }: { route: string; locale: BlogLocale }) {
  if (route === "/blog") return <PublicBlogIndex articles={blogCatalog.list(locale)} locale={locale} />;
  const article = blogCatalog.find(route, locale);
  return article ? <PublicBlogArticle article={article} /> : null;
}
export function PublicBlogIndex({ articles, locale, websiteId = blogCatalog.snapshot.websiteId }: { articles: readonly BlogArticle[]; locale: BlogLocale; websiteId?: string }) {
  const copy = blogCopy[locale];
  return <section className="public-blog public-wrap">
    <p className="public-blog-eyebrow">{copy.label}</p>
    <h1 className="h1">{copy.title}</h1>
    <p className="lead public-blog-lead">{copy.description}</p>
    {articles.length ? <div className="public-blog-grid">{articles.map((article) => <article className="public-blog-card" key={`${article.locale}:${article.slug}`}>
      {article.heroImage && <img src={blogMediaPath(article.heroImage.url, websiteId)} alt={article.heroImage.alt} loading="lazy" />}
      <div><p className="public-blog-meta"><time dateTime={article.publishedAt}>{articleDate(article.publishedAt, locale)}</time> · {article.author.name}</p>
        <h2><a href={blogPath(article)}>{article.title}</a></h2>
        <p>{article.description}</p>
      </div>
    </article>)}</div> : <p className="public-blog-empty">{copy.empty}</p>}
    <div className="public-blog-community">
      <NewsletterSignup />
      {communityHref && <a className="btn" href={communityHref} target="_blank" rel="noopener noreferrer">{copy.community}</a>}
    </div>
  </section>;
}
export function PublicBlogArticle({ article, websiteId = blogCatalog.snapshot.websiteId }: { article: BlogArticle; websiteId?: string }) {
  const zh = article.locale === "zh";
  return <article className="public-blog public-blog-article public-wrap">
    <a className="public-blog-back" href={zh ? "/zh/blog" : "/blog"}>{blogCopy[article.locale].allArticles}</a>
    <header>
      <h1 className="h1">{article.title}</h1>
      <p className="lead public-blog-lead">{article.description}</p>
      <p className="public-blog-meta">{article.author.name} · <time dateTime={article.publishedAt}>{articleDate(article.publishedAt, article.locale)}</time></p>
      {article.heroImage && <img className="public-blog-hero" src={blogMediaPath(article.heroImage.url, websiteId)} alt={article.heroImage.alt} />}
    </header>
    <div className="public-blog-body"><ReactMarkdown remarkPlugins={[remarkGfm]} rehypePlugins={[rehypeSanitize, [rehypeSlug, { prefix: "blog-" }]]} skipHtml components={{
      h1: ({ children, id }) => <h2 id={id}>{children}</h2>,
      img: ({ src, alt }) => {
        const local = typeof src === "string" ? blogMediaPath(src, websiteId) : undefined;
        return local ? <img src={local} alt={alt ?? ""} loading="lazy" /> : null;
      },
      a: ({ href, children }) => <a href={href?.startsWith("#") && href.length > 1 ? `#blog-${href.slice(1)}` : href} rel={href?.startsWith("https:") ? "noopener noreferrer" : undefined}>{children}</a>,
      table: ({ children }) => <div className="public-blog-table"><table>{children}</table></div>,
    }}>{article.bodyMarkdown}</ReactMarkdown></div>
  </article>;
}

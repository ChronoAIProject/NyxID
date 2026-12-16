import { useRef } from "react";
import { useDocumentNavigation } from "./document-navigation";
import { DocMarkdown } from "../docs/docs-markdown";
import { DocsLayout } from "../docs/docs-layout-view";
import { DocsIndexPage } from "../docs/docs-index-page";
import { DocArticleHeader, DocArticlePager } from "../docs/docs-article-chrome";
export function parseDoc(markdown: string) {
  const front = markdown.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n*/);
  return {
    title: front?.[1]?.match(/^title:\s*"?(.+?)"?\s*$/m)?.[1] ?? "NyxID Docs",
    description:
      front?.[1]?.match(/^description:\s*"?(.+?)"?\s*$/m)?.[1] ??
      "NyxID documentation",
    body: markdown.slice(front?.[0].length ?? 0).replace(/^#\s+.+\n+/, ""),
  };
}
export function PublicDocument({
  slug,
  markdown,
}: {
  slug: string;
  markdown?: string;
}) {
  const content = useRef<HTMLElement>(null);
  const navigation = useDocumentNavigation(slug, content);
  if (!slug) return <DocsIndexPage />;
  if (markdown === undefined)
    throw new Error("Missing approved documentation body");
  const doc = parseDoc(markdown);
  return (
    <DocsLayout {...navigation} currentSlug={slug}>
      <article ref={content} id="website-main" className="max-w-3xl">
        <DocArticleHeader slug={slug} title={doc.title} description={doc.description} />
        <DocMarkdown
          markdown={doc.body}
          baseHref={`/docs/${slug.split("/").slice(0, -1).join("/")}/`}
        />
        <DocArticlePager slug={slug} />
      </article>
    </DocsLayout>
  );
}

import { translateUi, useUiTranslation } from "@/i18n/use-ui-translation";
import { Link } from "@tanstack/react-router";
import { ArrowLeft, ArrowRight } from "lucide-react";
import { DOCS_SHARED, DOCS_TABS, docTabForSlug, type DocPageRef } from "./manifest";

// The frame around every docs article, shared by the app route and the pre-rendered public docs:
// a header (where the page sits, its title and its one-line summary) and previous/next links at the end.

/** The pages that read in order with `slug`: its surface's groups, or the shared concepts. */
function readingOrder(slug: string): { pages: DocPageRef[]; section: string; group: string } {
  const tabId = docTabForSlug(slug);
  const groups = tabId === "shared" ? DOCS_SHARED : DOCS_TABS.find((tab) => tab.id === tabId)?.groups ?? [];
  const section = tabId === "shared" ? "Concepts" : DOCS_TABS.find((tab) => tab.id === tabId)?.label ?? "";
  const group = groups.find((g) => g.pages.some((page) => page.slug === slug))?.group ?? "";
  return { pages: groups.flatMap((g) => g.pages), section, group };
}

// Pages without front matter fall back to this generic line, which says nothing about the page.
const GENERIC_DESCRIPTION = "NyxID documentation";

export function DocArticleHeader({ slug, title, description }: { slug: string; title: string; description?: string }) {
  useUiTranslation();
  const { section, group } = readingOrder(slug);
  const lead = description && description !== GENERIC_DESCRIPTION ? description : "";
  return (
    <header className="docs-article-head">
      <p className="docs-article-crumb">
        <span>{translateUi(section)}</span>
        {group && group !== section && (
          <>
            <span aria-hidden="true">/</span>
            <span>{translateUi(group)}</span>
          </>
        )}
      </p>
      <h1>{title}</h1>
      {lead && <p className="docs-article-lead">{lead}</p>}
    </header>
  );
}

export function DocArticlePager({ slug }: { slug: string }) {
  useUiTranslation();
  const { pages } = readingOrder(slug);
  const index = pages.findIndex((page) => page.slug === slug);
  if (index < 0) return null;
  const previous = pages[index - 1];
  const next = pages[index + 1];
  if (!previous && !next) return null;
  return (
    <div className="docs-pager">
      {previous ? (
        <Link to="/docs/$" params={{ _splat: previous.slug }} className="docs-pager-link is-previous">
          <span className="docs-pager-label"><ArrowLeft aria-hidden="true" />{translateUi("Previous")}</span>
          <span className="docs-pager-title">{translateUi(previous.title)}</span>
        </Link>
      ) : (
        <span aria-hidden="true" />
      )}
      {next && (
        <Link to="/docs/$" params={{ _splat: next.slug }} className="docs-pager-link is-next">
          <span className="docs-pager-label">{translateUi("Next")}<ArrowRight aria-hidden="true" /></span>
          <span className="docs-pager-title">{translateUi(next.title)}</span>
        </Link>
      )}
    </div>
  );
}

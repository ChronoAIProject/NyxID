import { useUiTranslation } from "@/i18n/use-ui-translation";
import { translateUi } from "@/i18n/use-ui-translation";
import type { CSSProperties } from "react";
import { Link } from "@tanstack/react-router";
import { ArrowRight } from "lucide-react";
import { DocsLayout, SURFACE_ICONS } from "./docs-layout-view";
import { DOCS_TABS, DOCS_SHARED } from "./manifest";

// Each line of the page rises in turn; the CSS reads --i for its delay.
const order = (index: number) => ({ "--i": index }) as CSSProperties;
const number = (index: number) => String(index + 1).padStart(2, "0");

// The docs landing page: a big headline on the public site's violet glow, then the ways to use
// NyxID and the shared concepts as numbered indexes. Each path row links straight to its first page.
export function DocsIndexPage() {
  useUiTranslation();

  return (
    <DocsLayout activeTab="ai" hideNav>
      <div className="docs-landing">
        <section className="docs-landing-hero">
          <div className="docs-landing-glow" aria-hidden />
          <div className="docs-landing-wrap">
            <p className="docs-landing-label docs-landing-rise" style={order(0)}>{translateUi("Docs")}</p>
            <h1 className="docs-landing-rise" style={order(1)}>{translateUi("Set up NyxID the way you work")}</h1>
            <p className="docs-landing-lead docs-landing-rise" style={order(2)}>{translateUi("NyxID holds your API keys, OAuth tokens, and SSH credentials and proxies requests so your agents and apps never touch the raw secret. Pick how you use it.")}</p>
          </div>
        </section>

        <div className="docs-landing-wrap">
          <ol className="docs-landing-paths">
            {DOCS_TABS.map((tab, index) => {
              const Icon = SURFACE_ICONS[tab.id];
              const first = tab.groups[0]?.pages[0];
              if (!first) return null;
              return (
                <li key={tab.id} className="docs-landing-rise" style={order(index + 3)}>
                  <Link to="/docs/$" params={{ _splat: first.slug }} className="docs-landing-path">
                    <span className="docs-landing-num">{number(index)}</span>
                    <span className="docs-landing-path-name"><Icon aria-hidden />{translateUi(tab.label)}</span>
                    <span className="docs-landing-path-text">{translateUi(tab.blurb)}</span>
                    <span className="docs-landing-path-first">{translateUi(first.title)}<ArrowRight aria-hidden /></span>
                  </Link>
                </li>
              );
            })}
          </ol>
        </div>

        <section className="docs-landing-wrap docs-landing-concepts" aria-labelledby="docs-landing-concepts">
          <p className="docs-landing-label" id="docs-landing-concepts">{translateUi("Concepts")}</p>
          <ol className="docs-landing-concept-list">
            {DOCS_SHARED[0]?.pages.map((page, index) => (
              <li key={page.slug}>
                <Link to="/docs/$" params={{ _splat: page.slug }} className="docs-landing-concept">
                  <span className="docs-landing-num">{number(index)}</span>
                  {translateUi(page.title)}
                </Link>
              </li>
            ))}
          </ol>
        </section>
      </div>
    </DocsLayout>
  );
}

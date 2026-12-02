import packages from "../../../../../shared/nyxbot-skill-templates.json";
import { useWebsite } from "../website-context";
import { homeText } from "./home-copy";

const templates = [
  ["research-paper-writing-rigor", "Strengthen a research paper"],
  ["research-claim-fidelity-reviewer", "Audit research claims"],
  ["source-grounded-research-announcement", "Announce a research result"],
  ["public-copy-release-guard", "Review copy before publishing"],
  ["weekly-budget-variance-digest", "Explain weekly budget changes"],
  ["saas-license-utilization-review", "Review software license usage"],
  ["release-readiness-review", "Assess release readiness"],
] as const satisfies readonly (readonly [keyof typeof packages, Parameters<typeof homeText>[0]])[];

/** The destination checks its own session; no account state crosses origins. */
function templatePreviewHref(slug: keyof typeof packages, search: string) {
  const url = new URL("/testing/welcome", "https://staging.nyxid.ai");
  url.searchParams.set("skill", slug);
  const code = new URLSearchParams(search).get("code");
  if (code && code.length <= 64) url.searchParams.set("code", code);
  return url.href;
}

export function HomeTemplates() {
  const s = useWebsite();
  const t = (english: Parameters<typeof homeText>[0]) => homeText(english, s.language);
  return (
    <section className="templates wrap" id="templates" aria-labelledby="templates-title">
      <div className="templates-head">
        <h2 id="templates-title">{t("Try a NyxBot template.")}</h2>
        <p className="lede">{t("Choose a task. Sign in to start it with NyxBot.")}</p>
      </div>
      <ul className="templates-grid">
        {templates.map(([slug, title]) => (
          <li key={slug}>
            <a href={templatePreviewHref(slug, new URL(s.siteHref("/testing"), "https://nyxid.ai").search)} data-template={slug}>
              <h3>{t(title)}</h3>
              <span>{t("Try this")} <span aria-hidden="true">→</span></span>
            </a>
          </li>
        ))}
      </ul>
    </section>
  );
}

import { useEffect, useState } from "react";
import { fetchPublicSkillTemplates } from "@/lib/public-skill-templates";
import { localizeSkillTemplate } from "@/lib/assistant/skill-templates";
import type { PublicSkillTemplate } from "@/schemas/skill-template-catalog";
import { useWebsite } from "../website-context";
import { websiteRelease } from "../release-config";
import { homeText } from "./home-copy";

/** Only the selected UI slug and bounded invitation cross the app boundary. */
function templatePreviewHref(appOrigin: string, slug: string, search: string) {
  const url = new URL("/testing/welcome", appOrigin);
  url.searchParams.set("skill", slug);
  const code = new URLSearchParams(search).get("code");
  if (code && code.length <= 64) url.searchParams.set("code", code);
  return url.href;
}

export function HomeTemplates() {
  const s = useWebsite();
  const t = (english: Parameters<typeof homeText>[0]) =>
    homeText(english, s.language);
  const config = websiteRelease.templates;
  const [cards, setCards] = useState<PublicSkillTemplate[]>([]);
  useEffect(() => {
    if (!config) return;
    const controller = new AbortController();
    void fetchPublicSkillTemplates(
      new URL("/api/v1/public/skill-templates", config.apiOrigin).href,
      controller.signal,
    )
      .then((cards) => {
        if (!controller.signal.aborted) setCards(cards);
      })
      .catch(() => {
        if (!controller.signal.aborted) setCards([]);
      });
    return () => controller.abort();
  }, [config]);
  // The prerender has no catalog cards, and errors/empty results hide the section.
  if (!config || cards.length === 0) return <div id="templates" />;
  const templates = cards.map((card) =>
    localizeSkillTemplate(card, s.language === "zh" ? "zh-CN" : "en"),
  );
  return (
    <section
      className="templates wrap"
      id="templates"
      aria-labelledby="templates-title"
    >
      <div className="templates-head">
        <h2 id="templates-title">{t("Try a NyxBot template.")}</h2>
        <p className="lede">
          {t("Choose a task. Sign in to start it with NyxBot.")}
        </p>
      </div>
      <ul className="templates-grid">
        {templates.map((template) => (
          <li key={template.slug}>
            <a
              href={templatePreviewHref(
                config.appOrigin,
                template.slug,
                new URL(s.siteHref("/testing"), config.appOrigin).search,
              )}
              data-template={template.slug}
            >
              <h3>{template.title()}</h3>
              <p className="line-clamp-3">{template.description()}</p>
              <span>
                {t("Try this")} <span aria-hidden="true">→</span>
              </span>
            </a>
          </li>
        ))}
      </ul>
    </section>
  );
}

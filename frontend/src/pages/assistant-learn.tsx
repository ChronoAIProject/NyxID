import { useLayoutEffect, useRef, type MouseEvent } from "react";
import { Link, useRouter, useRouterState } from "@tanstack/react-router";
import { ArrowDown, ArrowRight, BookOpen, Compass, RefreshCw } from "lucide-react";
import { EmptyNote, Section } from "@/components/assistant/plugin-grid";
import { PLUGIN_ICON_TILE } from "@/components/assistant/plugin-side-panel";
import { AssistantButton } from "@/components/assistant/ui/button";
import { ASSISTANT_BOX, ASSISTANT_PAGE_WIDTH, ASSISTANT_ROW_PRESS, ASSISTANT_SOLID_BOX } from "@/components/assistant/ui/surfaces";
import { useFeature } from "@/hooks/use-feature-flag";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { type SkillTemplate } from "@/lib/assistant/skill-templates";
import { useSkillTemplates } from "@/hooks/use-skill-templates";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { cn } from "@/lib/utils";
import { useAuthStore } from "@/stores/auth-store";

declare module "@tanstack/react-router" {
  interface HistoryState {
    learnReturn?: { cardId: string; scrollTop: number };
    learnOriginHash?: string;
  }
}

const categories = ["research", "communications", "operations", "engineering"] as const;

const RESOURCE = cn(ASSISTANT_BOX, ASSISTANT_ROW_PRESS, "flex min-w-0 items-center gap-3 rounded-2xl p-4 text-left hover:shadow-lift");

function TemplateDetails({ template }: { readonly template: SkillTemplate }) {
  const { t } = useUiTranslation();
  return (
    <dl className="grid content-start gap-2.5 type-body">
      <div>
        <dt className="type-secondary-strong text-foreground">{t("What to supply")}</dt>
        <dd className="text-muted-foreground">{template.inputs().map(([label]) => label).join(" · ")}</dd>
      </div>
      <div>
        <dt className="type-secondary-strong text-foreground">{t("What you’ll get")}</dt>
        <dd className="text-muted-foreground">{template.output()}</dd>
      </div>
    </dl>
  );
}

export function AssistantLearnPage() {
  const { t } = useUiTranslation();
  const owner = useAuthStore((state) => state.user?.id);
  const nyxagentEnabled = useFeature(FEATURE_FLAG.NYXAGENT_ENGINE);
  const catalog = useSkillTemplates(nyxagentEnabled);
  const templates = nyxagentEnabled ? catalog.data ?? [] : [];
  const featured = templates.find((template) => template.featured);
  const groups = categories.map((category) => ({ category, templates: templates.filter((template) => template.category === category) })).filter((group) => group.templates.length > 0);
  const router = useRouter();
  const hash = useRouterState({ select: (state) => state.location.hash });
  const root = useRef<HTMLDivElement>(null);
  const ready = templates.length > 0;
  useLayoutEffect(() => {
    if (!ready) return;
    const saved = router.history.location.state.learnReturn;
    const opener = saved && document.getElementById(saved.cardId);
    const viewport = root.current?.closest<HTMLElement>(".shell-page-content");
    if (saved && opener && root.current?.contains(opener) && viewport) {
      viewport.scrollTop = saved.scrollTop;
      opener.focus({ preventScroll: true });
    } else if (categories.some((category) => hash === `learn-${category}`)) {
      document.getElementById(hash)?.scrollIntoView({ block: "start" });
    }
  }, [hash, owner, ready, router]);

  function rememberCard(event: MouseEvent<HTMLAnchorElement>) {
    if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    const viewport = root.current?.closest<HTMLElement>(".shell-page-content");
    const { href, state } = router.history.location;
    router.history.replace(href, {
      ...state, __hashScrollIntoViewOptions: false,
      learnReturn: { cardId: event.currentTarget.id, scrollTop: viewport?.scrollTop ?? 0 },
    });
    router.history.flush();
  }

  const labels = {
    research: t("Research"),
    communications: t("Communications"),
    operations: t("Operations"),
    engineering: t("Engineering"),
  };

  return (
    <div key={owner} ref={root} className={cn(ASSISTANT_PAGE_WIDTH, "pt-2.5 pb-4 text-foreground")}>
      <header className="mb-8">
        <p className="mb-3 flex items-center gap-2.5 type-assistant-eyebrow text-faint after:h-px after:w-7 after:bg-line-strong">
          {t("Workspace · Learn")}
        </p>
        <h1 className="type-assistant-headline text-foreground">
          {t("See what NyxBot")} <em>{t("can do")}</em>.
        </h1>
        <p className="mt-3 max-w-[58ch] type-assistant-intro text-muted-foreground">
          {t("Start from a ready-made task, or follow a guide to set up NyxBot and your services.")}
        </p>
      </header>
      <div className="flex flex-col gap-8">
        {featured && (
          <Section title={t("Featured template")}>
            <div className={cn(ASSISTANT_SOLID_BOX, "grid gap-5 rounded-2xl p-5 sm:grid-cols-2 sm:gap-8")}>
              <div className="flex flex-col items-start gap-2.5">
                <h3 className="type-card-title">{featured.title()}</h3>
                <p className="line-clamp-3 type-body text-muted-foreground">{featured.description()}</p>
                <AssistantButton asChild className="mt-auto">
                  <Link id={`learn-featured-${featured.slug}`} to="/assistant" search={{ skill: featured.slug, from: "learn" }} state={{ learnOriginHash: hash }} onClick={rememberCard}>{t("Try this")} <ArrowRight aria-hidden="true" /></Link>
                </AssistantButton>
              </div>
              <TemplateDetails template={featured} />
            </div>
          </Section>
        )}

        <Section title={t("Getting started")}>
          <div className="grid gap-3 sm:grid-cols-2">
            {nyxagentEnabled && (
              <Link to="/assistant" search={{ tour: true }} className={RESOURCE}>
                <span className={PLUGIN_ICON_TILE}><Compass aria-hidden="true" className="size-5" /></span>
                <span className="min-w-0 flex-1">
                  <span className="block type-card-title">{t("Workspace tour")}</span>
                  <span className="mt-0.5 block type-body text-muted-foreground">{t("Explore the NyxBot composer, agents and workspace tools.")}</span>
                </span>
                <ArrowRight aria-hidden="true" className="size-4 shrink-0 text-faint" />
              </Link>
            )}
            <Link to="/docs" className={RESOURCE}>
              <span className={PLUGIN_ICON_TILE}><BookOpen aria-hidden="true" className="size-5" /></span>
              <span className="min-w-0 flex-1">
                <span className="block type-card-title">{t("Usage guides")}</span>
                <span className="mt-0.5 block type-body text-muted-foreground">{t("Find help setting up NyxBot and connecting services.")}</span>
              </span>
              <ArrowRight aria-hidden="true" className="size-4 shrink-0 text-faint" />
            </Link>
          </div>
        </Section>

        <Section title={t("Browse by task")}>
          {!nyxagentEnabled ? <div role="status"><EmptyNote>{t("Enable NyxBot to use this template.")}</EmptyNote></div>
            : catalog.isPending ? <div role="status"><EmptyNote>{t("Loading templates…")}</EmptyNote></div>
            : catalog.isError ? (
              <div role="alert" className="flex flex-wrap items-center gap-3 rounded-2xl border border-dashed border-line-strong px-4 py-3">
                <p className="min-w-0 flex-1 type-body text-muted-foreground">{t("Templates are unavailable right now")}</p>
                <AssistantButton variant="quiet" onClick={() => void catalog.refetch()}><RefreshCw aria-hidden="true" />{t("Retry")}</AssistantButton>
              </div>
            )
            : !templates.length ? <div role="status"><EmptyNote>{t("No templates are available yet")}</EmptyNote></div> : null}
          {groups.length > 0 && (
            <nav aria-label={t("Browse by task")} className="flex flex-wrap gap-2">
              {groups.map(({ category }) => (
                <AssistantButton key={category} asChild variant="quiet">
                  <Link to="/assistant/learn" hash={`learn-${category}`}>
                    {labels[category]} <ArrowDown aria-hidden="true" />
                  </Link>
                </AssistantButton>
              ))}
            </nav>
          )}
          {groups.map(({ category, templates }) => (
            <section key={category} aria-labelledby={`learn-${category}`} className="mt-6">
              <h3 id={`learn-${category}`} tabIndex={-1} className="mb-2.5 w-fit scroll-mt-4 rounded type-card-title focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-violet-deep">
                {labels[category]}
              </h3>
              <ul className="grid gap-3 sm:grid-cols-2">
                {templates.map((template) => (
                  <li key={template.slug} className={cn(ASSISTANT_SOLID_BOX, "flex min-w-0 flex-col items-start gap-2.5 rounded-2xl p-4")}>
                    <h4 className="type-card-title">{template.title()}</h4>
                    <p className="line-clamp-3 type-body text-muted-foreground">{template.description()}</p>
                    {template.freshness === "stale" && <span className="type-secondary text-faint">{t("Source verification is older than 24 hours")}</span>}
                    <TemplateDetails template={template} />
                    <AssistantButton asChild variant="quiet" className="mt-auto">
                      <Link id={`learn-card-${template.slug}`} to="/assistant" search={{ skill: template.slug, from: "learn" }} state={{ learnOriginHash: hash }} onClick={rememberCard}>{t("Try this")} <ArrowRight aria-hidden="true" /></Link>
                    </AssistantButton>
                  </li>
                ))}
              </ul>
            </section>
          ))}
        </Section>
      </div>
    </div>
  );
}

import { useLayoutEffect, useRef, type MouseEvent } from "react";
import { Link, useRouter, useRouterState } from "@tanstack/react-router";
import { ArrowDown, ArrowRight, BookOpen, Compass } from "lucide-react";
import { Button } from "@/components/ui/button";
import { useFeature } from "@/hooks/use-feature-flag";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { type SkillTemplate } from "@/lib/assistant/skill-templates";
import { useSkillTemplates } from "@/hooks/use-skill-templates";
import { FEATURE_FLAG } from "@/lib/feature-flags";
import { useAuthStore } from "@/stores/auth-store";

declare module "@tanstack/react-router" {
  interface HistoryState {
    learnReturn?: { cardId: string; scrollTop: number };
    learnOriginHash?: string;
  }
}

const categories = ["research", "communications", "operations", "engineering"] as const;

const focusClass = "focus-visible:outline-solid focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-input-focus";
const resourceClass = `flex min-w-0 items-center gap-4 rounded-xl border border-hairline bg-card p-4 text-left transition-colors hover:border-hairline-strong ${focusClass}`;

function TemplateDetails({ template }: { readonly template: SkillTemplate }) {
  const { t } = useUiTranslation();
  return (
    <dl className="grid content-start gap-3 type-body">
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
    <div key={owner} ref={root} className="mx-auto w-full max-w-5xl space-y-8 text-foreground">
      <h1 className="type-compact-page-title sm:type-page-title">{t("Learn")}</h1>
      {!nyxagentEnabled ? <p role="status" className="type-body text-muted-foreground">{t("Enable NyxBot to use this template.")}</p>
        : catalog.isPending ? <p role="status">{t("Loading templates…")}</p>
        : catalog.isError ? <div role="alert" className="space-y-3"><p>{t("Templates are unavailable right now")}</p><Button onClick={() => void catalog.refetch()}>{t("Retry")}</Button></div>
        : !templates.length ? <p role="status">{t("No templates are available yet")}</p> : null}
      {featured && (
        <section aria-labelledby="learn-featured" className="grid gap-5 rounded-2xl border border-hairline bg-card p-5 shadow-sm sm:grid-cols-2 sm:items-center sm:gap-8 sm:p-8">
          <div className="space-y-3">
            <h2 id="learn-featured" className="type-group-heading text-text-tertiary">{t("Featured template")}</h2>
            <h3 className="type-section-heading">{featured.title()}</h3>
            <p className="line-clamp-3 type-body text-muted-foreground">{featured.description()}</p>
            <Button asChild variant="primary"><Link id={`learn-featured-${featured.slug}`} to="/assistant" search={{ skill: featured.slug, from: "learn" }} state={{ learnOriginHash: hash }} onClick={rememberCard}>{t("Try this")} <ArrowRight aria-hidden="true" /></Link></Button>
          </div>
          <div className="rounded-xl bg-overlay p-4">
            <TemplateDetails template={featured} />
          </div>
        </section>
      )}

      <section aria-labelledby="learn-getting-started" className="space-y-3">
        <h2 id="learn-getting-started" className="type-section-heading">{t("Getting started")}</h2>
        <div className="grid gap-3 sm:grid-cols-2">
          {nyxagentEnabled && (
            <Link to="/assistant" search={{ tour: true }} className={resourceClass}>
              <Compass aria-hidden="true" className="size-5 shrink-0 text-text-tertiary" />
              <span className="min-w-0 flex-1">
                <span className="block type-card-title">{t("Workspace tour")}</span>
                <span className="mt-1 block type-body text-muted-foreground">{t("Explore the NyxBot composer, agents and workspace tools.")}</span>
              </span>
              <ArrowRight aria-hidden="true" className="size-4 shrink-0 text-text-tertiary" />
            </Link>
          )}
          <Link to="/docs" className={resourceClass}>
            <BookOpen aria-hidden="true" className="size-5 shrink-0 text-text-tertiary" />
            <span className="min-w-0 flex-1">
              <span className="block type-card-title">{t("Usage guides")}</span>
              <span className="mt-1 block type-body text-muted-foreground">{t("Find help setting up NyxBot and connecting services.")}</span>
            </span>
            <ArrowRight aria-hidden="true" className="size-4 shrink-0 text-text-tertiary" />
          </Link>
        </div>
      </section>

      <section aria-labelledby="learn-browse" className="space-y-6">
        <div className="space-y-3">
          <h2 id="learn-browse" className="type-section-heading">{t("Browse by task")}</h2>
          <nav aria-labelledby="learn-browse" className="flex flex-wrap gap-2">
            {groups.map(({ category }) => (
              <Link key={category} to="/assistant/learn" hash={`learn-${category}`} className={`inline-flex min-h-control items-center gap-1.5 rounded-lg border border-hairline px-3 py-1.5 type-button hover:bg-overlay ${focusClass}`}>
                {labels[category]} <ArrowDown aria-hidden="true" className="size-3" />
              </Link>
            ))}
          </nav>
        </div>
        {groups.map(({ category, templates }) => (
          <section key={category} aria-labelledby={`learn-${category}`} className="space-y-3">
            <h3 id={`learn-${category}`} tabIndex={-1} className={`w-fit scroll-mt-4 rounded type-card-title ${focusClass}`}>
              {labels[category]}
            </h3>
            <ul className="grid gap-3 sm:grid-cols-2">
              {templates.map((template) => (
                <li key={template.slug} className="flex min-w-0 flex-col items-start gap-4 rounded-xl border border-hairline bg-card p-5">
                  <h4 className="type-card-title">{template.title()}</h4>
                  <p className="line-clamp-3 type-body text-muted-foreground">{template.description()}</p>
                  {template.freshness === "stale" && <span className="type-secondary text-text-tertiary">{t("Source verification is older than 24 hours")}</span>}
                  <TemplateDetails template={template} />
                  <div className="mt-auto"><Button asChild variant="outline"><Link id={`learn-card-${template.slug}`} to="/assistant" search={{ skill: template.slug, from: "learn" }} state={{ learnOriginHash: hash }} onClick={rememberCard}>{t("Try this")} <ArrowRight aria-hidden="true" /></Link></Button></div>
                </li>
              ))}
            </ul>
          </section>
        ))}
      </section>
    </div>
  );
}

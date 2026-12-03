import { useEffect } from "react";
import { Link, Outlet, useRouter, useRouterState, useSearch } from "@tanstack/react-router";
import { ArrowRight, BookOpenCheck, ClipboardCheck, Megaphone, PieChart } from "lucide-react";
import { NyxidLogo } from "@/components/brand/nyxid-logo";
import { Button } from "@/components/ui/button";
import { LanguageSwitcher } from "@/features/landing/components/language-switcher";
import { useApplyTheme } from "@/hooks/use-theme";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { usePublicSkillTemplates } from "@/hooks/use-skill-templates";
import { findSkillTemplate } from "@/lib/assistant/skill-templates";

export function TestingPage() {
  const { t } = useUiTranslation();
  useApplyTheme();
  const { skill, code } = useSearch({ from: "/testing" });
  const catalog = usePublicSkillTemplates();
  const router = useRouter();
  const showingPreview = useRouterState({ select: (state) => state.location.pathname === "/testing/welcome" });
  const returnFocus = useRouterState({ select: (state) => state.location.state.skillTemplateReturnFocus });
  useEffect(() => {
    const target = findSkillTemplate(catalog.data, returnFocus);
    if (!showingPreview && target) document.querySelector<HTMLElement>(`[data-try-template="${target.slug}"]`)?.focus();
  }, [catalog.data, returnFocus, showingPreview]);
  const selected = findSkillTemplate(catalog.data, skill);
  const templates = selected
    ? [selected, ...(catalog.data ?? []).filter((template) => template !== selected)]
    : catalog.data ?? [];
  const categories = {
    research: { label: t("Research"), icon: BookOpenCheck },
    communications: { label: t("Communications"), icon: Megaphone },
    operations: { label: t("Operations"), icon: PieChart },
    engineering: { label: t("Engineering"), icon: ClipboardCheck },
  };

  if (showingPreview) return <Outlet />;

  return (
    <div className="min-h-dvh bg-background text-foreground">
      <header className="border-b border-hairline">
        <div className="mx-auto flex max-w-6xl items-center justify-between gap-4 px-5 py-4 sm:px-8">
          <Link to="/" className="rounded focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-primary">
            <NyxidLogo />
          </Link>
          <LanguageSwitcher />
        </div>
      </header>
      <main className="mx-auto max-w-6xl px-5 pb-16 sm:px-8">
        <div className="border-b border-hairline py-10 sm:py-14">
          <h1 className="type-compact-page-title sm:type-page-title">{t("NyxBot skill templates")}</h1>
          <p className="mt-3 max-w-xl text-16 text-muted-foreground">
            {t("Pick a task to start its skill in a private NyxBot chat.")}
          </p>
        </div>
        {catalog.isPending ? <p role="status" className="mt-6">{t("Loading templates…")}</p>
          : catalog.isError ? <div role="alert" className="mt-6 space-y-3"><p>{t("Templates are unavailable right now")}</p><Button onClick={() => void catalog.refetch()}>{t("Retry")}</Button></div>
          : !templates.length ? <p role="status" className="mt-6">{t("No templates are available yet")}</p> : null}
        <ul className="mt-6 grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-3">
          {templates.map((template, index) => {
            const { label, icon: Icon } = categories[template.category];
            const title = template.title();
            const search = { skill: template.slug };
            const actionName = t("Try this · {{title}}", { title });
            return (
              <li key={template.slug} className={index === 0 ? "sm:col-span-full" : undefined}>
                <article className="flex h-full flex-col items-start gap-4 rounded-xl border border-hairline bg-card p-5 sm:p-6">
                  <div className="flex items-center gap-2 type-secondary-strong text-muted-foreground">
                    <span className="grid size-8 place-items-center rounded-lg bg-overlay text-primary-text"><Icon aria-hidden="true" className="size-4" /></span>
                    {label}
                  </div>
                  <div className="flex-1">
                    <h2 className="type-card-title text-foreground">
                      <Link to="/testing" search={{ ...search, code }} aria-current={skill === template.slug ? "true" : undefined} className="rounded underline-offset-4 hover:underline focus-visible:outline-2 focus-visible:outline-offset-4 focus-visible:outline-primary">
                        {title}
                      </Link>
                    </h2>
                    <p className="mt-2 line-clamp-3 max-w-xl text-15 text-muted-foreground">{template.description()}</p>
                  </div>
                  <Button asChild variant={index === 0 ? "primary" : "default"}>
                    <Link to="/testing/welcome" search={{ ...search, code }} state={{ skillTemplateGalleryOrigin: true }} data-try-template={template.slug} aria-label={actionName}
                      onClick={() => {
                        router.history.replace(router.state.location.href, { ...router.state.location.state, skillTemplateReturnFocus: template.slug });
                        // Persist the opener on this entry before Link pushes the preview.
                        router.history.flush();
                      }}>
                      {t("Try this")} <ArrowRight aria-hidden="true" />
                    </Link>
                  </Button>
                </article>
              </li>
            );
          })}
        </ul>
      </main>
      <Outlet />
    </div>
  );
}

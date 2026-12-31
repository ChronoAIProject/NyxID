import { useRef, type ReactNode } from "react";
import { Link, useNavigate, useRouter } from "@tanstack/react-router";
import { ArrowUp, BookOpen, MessageSquare, PanelLeft } from "lucide-react";
import { NyxidLogo } from "@/components/brand/nyxid-logo";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { useApplyTheme } from "@/hooks/use-theme";
import { ComposerSurface } from "./composer-surface";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { usePublicSkillTemplates } from "@/hooks/use-skill-templates";
import { clearPendingSkillSetup } from "@/lib/assistant/skill-template-handoff";
import { findSkillTemplate, isSkillsetTemplate, type SkillTemplate } from "@/lib/assistant/skill-templates";

declare module "@tanstack/react-router" {
  interface HistoryState {
    skillTemplateGalleryOrigin?: true;
    skillTemplateReturnFocus?: string;
  }
}

/** Public presentation only: no owner, skill reads, conversations or turns. */
export function SkillTemplatePreview({ template }: { readonly template?: SkillTemplate }) {
  const { t } = useUiTranslation();
  useApplyTheme("assistant");
  const catalog = usePublicSkillTemplates();
  return (
    <div className="flex min-h-dvh bg-background text-foreground" data-template-preview={template?.slug ?? ""}>
      <aside className="hidden w-60 shrink-0 space-y-8 border-r border-hairline bg-card p-5 md:block">
        <NyxidLogo />
        <div className="flex items-center gap-3 type-row-title"><MessageSquare className="size-4" aria-hidden="true" />{t("NyxBot")}</div>
        <div className="flex items-center gap-3 type-row-title text-muted-foreground"><BookOpen className="size-4" aria-hidden="true" />{t("Skill templates")}</div>
      </aside>
      <div className="flex min-w-0 flex-1 flex-col">
        <header className="flex items-center gap-3 border-b border-hairline px-5 py-4">
          <PanelLeft className="size-4 text-muted-foreground md:hidden" aria-hidden="true" />
          <span className="type-row-title">{t("NyxBot")}</span>
        </header>
        <main className="mx-auto flex w-full max-w-3xl flex-1 flex-col justify-center gap-6 px-5 py-10 sm:px-8">
          <h1 className="type-page-title">{t("NyxBot")}</h1>
          <p className="type-body text-muted-foreground">{isSkillsetTemplate(template) ? t("Sign in to review this workflow in a private NyxBot chat. Nothing is added until you start it.") : t("Pick a task to start its skill in a private NyxBot chat.")}</p>
          <section aria-label={t("Skill templates")} className="grid gap-3 sm:grid-cols-2">
            {catalog.data?.map((entry) => (
              <div key={entry.slug} className={`rounded-xl border bg-card p-4 ${entry.slug === template?.slug ? "border-primary" : "border-hairline"}`}>
                <h2 className="type-row-title">{entry.title()}</h2>
                <p className="mt-2 line-clamp-3 type-secondary text-muted-foreground">{entry.description()}</p>
              </div>
            ))}
          </section>
          <ComposerSurface className="flex items-center gap-3">
            <textarea disabled rows={1} aria-label={t("Message NyxBot")} placeholder={t("Message NyxBot")} className="min-w-0 flex-1 resize-none bg-transparent type-body" />
            <Button disabled size="icon" aria-label={t("Send")}><ArrowUp aria-hidden="true" /></Button>
          </ComposerSurface>
        </main>
      </div>
    </div>
  );
}

/** The real login/register/MFA routes share a public NyxBot background. */
export function SkillTemplateAuthLayout({ slug, template: provided, children }: {
  readonly slug: string;
  readonly template?: SkillTemplate;
  readonly children: ReactNode;
}) {
  const { t } = useUiTranslation();
  const catalog = usePublicSkillTemplates();
  const template = provided ?? findSkillTemplate(catalog.data, slug);
  const navigate = useNavigate();
  const router = useRouter();
  const fromGallery = useRef(router.state.location.state.skillTemplateGalleryOrigin === true);
  const code = new URLSearchParams(window.location.search).get("code") ?? undefined;

  function close() {
    clearPendingSkillSetup();
    if (fromGallery.current) {
      router.history.back();
      return;
    }
    void navigate({ to: "/testing", search: { skill: slug, code }, state: { skillTemplateReturnFocus: slug }, replace: true });
  }

  return (
    <>
      <SkillTemplatePreview template={template} />
      <Dialog open onOpenChange={(open) => { if (!open) close(); }}>
        <DialogContent className="inset-auto left-1/2 top-1/2 w-[calc(100%-2rem)] max-h-[calc(100dvh-2rem)] -translate-x-1/2 -translate-y-1/2 overflow-y-auto rounded-xl border border-border p-5 md:w-[calc(100%-2rem)] md:max-w-md [&>div]:min-h-0 [&>div]:px-0 [&>div]:pt-0" onCloseAutoFocus={(event) => {
          event.preventDefault();
        }}>
          <DialogHeader className="pr-8">
            <DialogTitle>{t("Log in or create an account")}</DialogTitle>
            <DialogDescription>{!template ? t("Sign in to continue with this template.") : isSkillsetTemplate(template) ? t("Sign in to review this workflow in a private NyxBot chat. Nothing is added until you start it.") : t("Continuing adds this skill to your personal NyxBot and starts it in a private chat.")}</DialogDescription>
          </DialogHeader>
          <section aria-label={t("Selected template")} className="rounded-lg border border-hairline bg-overlay p-3">
            <h2 className="type-row-title">{template?.title() ?? (catalog.isPending ? t("Loading templates…") : t("No templates are available yet"))}</h2>
            {catalog.isError && <p role="alert" className="type-body">{t("Templates are unavailable right now")}</p>}
          </section>
          {children}
          <p className="text-center type-secondary text-muted-foreground">
            <Link to="/terms">{t("Terms of Service")}</Link>{" · "}<Link to="/privacy">{t("Privacy Policy")}</Link>
          </p>
        </DialogContent>
      </Dialog>
    </>
  );
}

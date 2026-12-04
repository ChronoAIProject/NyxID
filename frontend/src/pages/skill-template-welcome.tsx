import { useEffect, useRef } from "react";
import { Link, useNavigate, useRouter, useSearch } from "@tanstack/react-router";
import { Button } from "@/components/ui/button";
import { SkillTemplatePreview } from "@/components/assistant/skill-template-preview";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { createSkillSetup } from "@/lib/assistant/skill-template-handoff";
import { usePublicSkillTemplates } from "@/hooks/use-skill-templates";
import { findSkillTemplate } from "@/lib/assistant/skill-templates";
import { useAuthStore } from "@/stores/auth-store";

export function SkillTemplateWelcomePage() {
  const { t } = useUiTranslation();
  const navigate = useNavigate();
  const router = useRouter();
  const { skill, code } = useSearch({ from: "/testing/welcome" });
  const catalog = usePublicSkillTemplates();
  const template = findSkillTemplate(catalog.data, skill);
  const loading = useAuthStore((state) => state.isLoading);
  const unavailable = useAuthStore((state) => state.sessionVerificationUnavailable);
  const started = useRef(false);

  useEffect(() => {
    if (!template || loading || unavailable || started.current) return;
    started.current = true;
    const auth = useAuthStore.getState();
    const owner = auth.isAuthenticated ? auth.user?.id : undefined;
    const search = createSkillSetup(template.slug, owner);
    if (owner) {
      void navigate({ to: "/assistant", search, replace: true });
    } else {
      const returnTo = new URL("/assistant", window.location.origin);
      returnTo.search = new URLSearchParams({ ...search }).toString();
      void navigate({ to: "/login", search: { return_to: returnTo.href, code }, state: { skillTemplateGalleryOrigin: router.state.location.state.skillTemplateGalleryOrigin }, replace: true });
    }
  }, [template, loading, unavailable, code, navigate, router]);

  return (
    <>
      <SkillTemplatePreview template={template} />
      {((!catalog.isPending && !template) || unavailable) && (
        <div className="fixed inset-x-0 bottom-6 mx-auto max-w-md space-y-3 rounded-xl border border-hairline bg-card p-5 text-foreground">
          <p role="alert" className="type-body">{unavailable ? t("Your session cannot be verified right now.") : catalog.isError ? t("Templates are unavailable right now") : t("No templates are available yet")}</p>
          {catalog.isError && <Button onClick={() => void catalog.refetch()}>{t("Retry")}</Button>}
          {unavailable && <Button onClick={() => void useAuthStore.getState().checkAuth()}>{t("Try again")}</Button>}
          <Button asChild><Link to="/testing" search={{ skill, code }}>{t("Back to templates")}</Link></Button>
        </div>
      )}
    </>
  );
}

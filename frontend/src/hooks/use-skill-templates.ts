import { useMemo } from "react";
import { useQuery } from "@tanstack/react-query";
import { apiUrl } from "@/lib/api-client";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { localizeSkillTemplate } from "@/lib/assistant/skill-templates";
import { fetchPublicSkillTemplates } from "@/lib/public-skill-templates";
import { skillTemplatesSchema } from "@/schemas/skill-template-catalog";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { useAuthStore } from "@/stores/auth-store";

export function usePublicSkillTemplates(enabled = true) {
  const { i18n } = useUiTranslation();
  const query = useQuery({
    queryKey: ["public-skill-templates"],
    queryFn: ({ signal }) =>
      fetchPublicSkillTemplates(apiUrl("/public/skill-templates"), signal),
    staleTime: 60_000,
    retry: false,
    enabled,
  });
  const data = useMemo(
    () =>
      query.data?.map((card) =>
        localizeSkillTemplate(card, i18n.resolvedLanguage),
      ),
    [query.data, i18n.resolvedLanguage],
  );
  return { ...query, data: query.isError ? undefined : data };
}

export function useSkillTemplates(enabled = true) {
  const owner = useAuthStore((state) => state.user?.id);
  const { i18n } = useUiTranslation();
  const query = useQuery({
    queryKey: ["skill-templates", owner],
    queryFn: async ({ signal }) => {
      const revision = getAssistantIdentityRevision();
      const authorityGuard = () => {
        if (
          !owner ||
          useAuthStore.getState().user?.id !== owner ||
          revision !== getAssistantIdentityRevision()
        )
          throw new DOMException("Template owner changed", "AbortError");
      };
      return skillTemplatesSchema.parse(
        await assistantJson("/assistant/nyxagent/skill-templates", {
          signal,
          authorityGuard,
        }),
      );
    },
    enabled: enabled && Boolean(owner),
    staleTime: 30_000,
    retry: false,
  });
  const data = useMemo(
    () =>
      query.data?.map((card) =>
        localizeSkillTemplate(card, i18n.resolvedLanguage),
      ),
    [query.data, i18n.resolvedLanguage],
  );
  return { ...query, data: query.isError ? undefined : data };
}

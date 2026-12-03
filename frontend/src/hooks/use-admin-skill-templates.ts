import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { useAuthStore } from "@/stores/auth-store";
import {
  adminSkillTemplateSchema,
  adminSkillTemplatesSchema,
  catalogSourcePreviewSchema,
} from "@/schemas/skill-template-catalog";
const path = "/admin/assistant/skill-templates";

function guard(owner: string | undefined, revision: number) {
  return () => {
    if (
      !owner ||
      useAuthStore.getState().user?.id !== owner ||
      getAssistantIdentityRevision() !== revision
    )
      throw new DOMException("Catalog curator changed", "AbortError");
  };
}
export function useAdminSkillTemplates() {
  const owner = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: ["admin-skill-templates", owner],
    enabled: Boolean(owner),
    retry: false,
    queryFn: async ({ signal }) =>
      adminSkillTemplatesSchema.parse(
        await assistantJson(path, {
          signal,
          authorityGuard: guard(owner, getAssistantIdentityRevision()),
        }),
      ),
  });
}
export function useCatalogSourcePreview() {
  const owner = useAuthStore((state) => state.user?.id);
  return useMutation({
    mutationFn: async ({
      slug,
      kind,
      id,
      version,
    }: {
      slug: string;
      kind: string;
      id: string;
      version: string;
    }) => {
      const query = new URLSearchParams({ kind, id, version });
      return catalogSourcePreviewSchema.parse(
        await assistantJson(
          `${path}/${encodeURIComponent(slug)}/source-preview?${query}`,
          { authorityGuard: guard(owner, getAssistantIdentityRevision()) },
        ),
      );
    },
  });
}
export function useCatalogWrite() {
  const owner = useAuthStore((state) => state.user?.id);
  const client = useQueryClient();
  return useMutation({
    mutationFn: async ({
      slug,
      action,
      body,
    }: {
      slug?: string;
      action: "set" | "publish" | "reconcile";
      body: unknown;
    }) => {
      const value = await assistantJson(
        action === "reconcile"
          ? `${path}/reconcile`
          : `${path}/${encodeURIComponent(slug!)}${action === "publish" ? "/publish" : ""}`,
        {
          method: action === "set" ? "PUT" : "POST",
          body,
          authorityGuard: guard(owner, getAssistantIdentityRevision()),
        },
      );
      return action === "reconcile"
        ? adminSkillTemplatesSchema.parse(value)
        : adminSkillTemplateSchema.parse(value);
    },
    onSuccess: () =>
      Promise.all([
        client.invalidateQueries({
          queryKey: ["admin-skill-templates", owner],
        }),
        client.invalidateQueries({ queryKey: ["skill-templates", owner] }),
        client.invalidateQueries({ queryKey: ["public-skill-templates"] }),
      ]),
  });
}

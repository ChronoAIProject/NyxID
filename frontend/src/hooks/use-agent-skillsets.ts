import { useMutation, useQueryClient } from "@tanstack/react-query";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { agentSkillsSchema } from "@/schemas/agent-skills";
import type { SkillsetReference } from "@/schemas/skillset-templates";
import { useAuthStore } from "@/stores/auth-store";

export function useRemoveAgentSkillset(agentId: string) {
  const client = useQueryClient();
  const owner = useAuthStore((s) => s.user?.id);
  return useMutation({
    mutationFn: async (selection: { expected_revision: number; skillsets: SkillsetReference[] }) => {
      const revision = getAssistantIdentityRevision();
      const guard = () => { if (!owner || useAuthStore.getState().user?.id !== owner || revision !== getAssistantIdentityRevision()) throw new DOMException("Skillset owner changed", "AbortError"); };
      return agentSkillsSchema.parse(await assistantJson(`/assistant/nyxagent/agents/${encodeURIComponent(agentId)}/skillsets`, { method: "PUT", body: selection, authorityGuard: guard }));
    },
    onSuccess: () => Promise.all([
      client.invalidateQueries({ queryKey: ["agent-skills", owner, agentId] }),
      client.invalidateQueries({ queryKey: ["agent-skill-history", owner, agentId] }),
    ]),
  });
}

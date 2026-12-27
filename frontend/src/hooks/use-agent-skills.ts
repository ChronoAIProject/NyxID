import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { showPreloadDrops } from "@/lib/assistant/skill-preload";
import { assistantJson } from "@/lib/assistant/assistant-http";
import { useAuthStore } from "@/stores/auth-store";
import { getAuthRevision } from "@/lib/auth-revision";
import {
  agentSkillsSchema,
  skillUpdateSchema,
  skillSearchSchema,
  skillVersionsSchema,
  skillPreviewSchema,
  type AgentSkill,
  attachedSkillPreviewSchema,
  agentSkillHistorySchema,
  skillImproveSchema,
  skillInstructionsSchema,
} from "@/schemas/agent-skills";
const base = "/assistant/nyxagent";

function agentSkillsPath(id: string) {
  return `${base}/agents/${encodeURIComponent(id)}/skills`;
}

async function readAgentSkills(id: string) {
  return agentSkillsSchema.parse(
    await assistantJson(agentSkillsPath(id)),
  );
}

function writeAgentSkills(
  id: string,
  selection: { expected_revision: number; skills: AgentSkill[] },
) {
  return assistantJson(agentSkillsPath(id), { method: "PUT", body: selection });
}

export function useAgentSkills(id: string) {
  const owner = useAuthStore((s) => s.user?.id);
  return useQuery({
    queryKey: ["agent-skills", owner, id],
    queryFn: () => readAgentSkills(id),
    enabled: Boolean(owner && id),
    retry: false,
  });
}
export function useSetAgentSkills(id: string) {
  const client = useQueryClient();
  const owner = useAuthStore((s) => s.user?.id);
  return useMutation({
    mutationFn: (selection: { expected_revision: number; skills: AgentSkill[] }) =>
      writeAgentSkills(id, selection),
    onSuccess: (result) => {
      const update = skillUpdateSchema.safeParse(result);
      if (update.success && update.data.preload_drops && useAuthStore.getState().user?.id === owner) {
        showPreloadDrops(update.data);
      }
      return Promise.all([
        client.invalidateQueries({ queryKey: ["agent-skills", owner, id] }),
        client.invalidateQueries({
          queryKey: ["agent-skill-history", owner, id],
        }),
      ]);
    },
  });
}

export function useSetSkillPreload(agentId: string, skillId: string) {
  const client = useQueryClient();
  const owner = useAuthStore((s) => s.user?.id);
  return useMutation({
    mutationFn: (selection: { expected_revision: number; paths: string[] }) =>
      assistantJson(
        `${base}/agents/${encodeURIComponent(agentId)}/skills/${encodeURIComponent(skillId)}/preload`,
        {
          method: "PUT",
          body: selection,
        },
      ),
    onSuccess: () =>
      Promise.all([
        client.invalidateQueries({
          queryKey: ["agent-skills", owner, agentId],
        }),
        client.invalidateQueries({
          queryKey: ["agent-skill-history", owner, agentId],
        }),
      ]),
  });
}
async function skillPage(query: string, page: number, signal: AbortSignal) {
  return skillSearchSchema.parse(
    await assistantJson(
      `${base}/skills/catalog?q=${encodeURIComponent(query)}&page=${page}`,
      { signal },
    ),
  );
}

export function useSkillPages(query: string) {
  const owner = useAuthStore((s) => s.user?.id);
  return useInfiniteQuery({
    queryKey: ["ornn-skills", owner, query, "pages"],
    initialPageParam: 1,
    queryFn: ({ pageParam, signal }) => skillPage(query, pageParam, signal),
    getNextPageParam: (page) => page.page < page.total_pages ? page.page + 1 : undefined,
    enabled: Boolean(owner),
    retry: false,
  });
}

export function useSkillSearch(query: string | null, page: number) {
  const owner = useAuthStore((s) => s.user?.id);
  return useQuery({
    queryKey: ["ornn-skills", owner, query, page],
    queryFn: ({ signal }) => skillPage(query ?? "", page, signal),
    enabled: Boolean(owner) && query !== null,
    retry: false,
  });
}
function skillVersionsQuery(
  owner: string | undefined,
  id: string | undefined,
  page: number,
) {
  return {
    queryKey: ["ornn-versions", owner, id, page],
    queryFn: async () =>
      skillVersionsSchema.parse(
        await assistantJson(
          `${base}/skills/catalog?skill=${encodeURIComponent(id!)}&page=${page}`,
        ),
      ),
    retry: false,
  } as const;
}
function skillPreviewQuery(
  owner: string | undefined,
  id: string | undefined,
  version: string,
) {
  return {
    queryKey: ["ornn-preview", owner, id, version],
    queryFn: async () => skillPreviewSchema.parse(await assistantJson(
      `${base}/skills/catalog?skill=${encodeURIComponent(id!)}&version=${encodeURIComponent(version)}`,
    )),
    retry: false,
  } as const;
}
export function useSkillVersions(id: string | undefined, page = 1) {
  const owner = useAuthStore((s) => s.user?.id);
  return useQuery({
    ...skillVersionsQuery(owner, id, page),
    enabled: Boolean(owner && id),
  });
}
export function useSkillPreview(id: string | undefined, version: string) {
  const owner = useAuthStore((s) => s.user?.id);
  return useQuery({
    ...skillPreviewQuery(owner, id, version),
    enabled: Boolean(owner && id && version),
  });
}

/**
 * Attaches a catalog skill at its newest non-deprecated version, pinned
 * exactly: the version and sha256 come from the verified package preview,
 * never a floating "latest".
 */
export function useAttachLatestSkill(agentId: string) {
  const client = useQueryClient();
  const owner = useAuthStore((s) => s.user?.id);
  const write = useSetAgentSkills(agentId);
  return useMutation({
    mutationFn: async ({
      skillId,
      current,
    }: {
      skillId: string;
      current: { readonly revision: number; readonly skills: AgentSkill[] };
    }) => {
      const versions = await client.fetchQuery(
        skillVersionsQuery(owner, skillId, 1),
      );
      const version = versions.items.find((item) => !item.deprecated);
      if (!version) {
        throw new Error(
          "This skill has no supported version to attach. Choose another skill.",
        );
      }
      const preview = await client.fetchQuery(
        skillPreviewQuery(owner, skillId, version.version),
      );
      if (preview.reference.sha256 !== version.sha256) {
        throw new Error(
          "Ornn returned different content for this version. Try again.",
        );
      }
      return write.mutateAsync({
        expected_revision: current.revision,
        skills: [
          ...current.skills.filter((pin) => pin.skill_id !== skillId),
          preview.reference,
        ],
      });
    },
  });
}
/** Reads a pinned package as the signed-in owner without verifying agent runtime access. */
export function useAttachedSkillPreview(agentId: string, skillId: string) {
  const owner = useAuthStore((s) => s.user?.id);
  return useQuery({
    queryKey: ["attached-skill-preview", owner, agentId, skillId],
    queryFn: async () =>
      attachedSkillPreviewSchema.parse(
        await assistantJson(
          `${base}/agents/${encodeURIComponent(agentId)}/skills/${encodeURIComponent(skillId)}/preview`,
        ),
      ),
    enabled: Boolean(owner && agentId && skillId),
    retry: false,
  });
}

/** Fetch instructions only while the exact pin's read-only viewer is open. */
export function useSkillInstructions(agentId: string, pin: AgentSkill) {
  const owner = useAuthStore((s) => s.user?.id);
  return useQuery({
    queryKey: ["skill-instructions", owner, agentId, pin],
    queryFn: async ({ signal }) => {
      const authRevision = getAuthRevision();
      const data = skillInstructionsSchema.parse(await assistantJson(
        `${agentSkillsPath(agentId)}/${encodeURIComponent(pin.skill_id)}/files`,
        { signal, authorityGuard: () => {
          if (signal.aborted || !owner || useAuthStore.getState().user?.id !== owner || getAuthRevision() !== authRevision) {
            throw new DOMException("Your session changed. Reopen the instructions to try again.", "AbortError");
          }
        } },
      ));
      if (data.reference.skill_id !== pin.skill_id || data.reference.version !== pin.version || data.reference.sha256 !== pin.sha256) {
        throw new Error("The attached skill changed. Close this view and reload the skills.");
      }
      return data;
    },
    enabled: Boolean(owner && agentId),
    // Instructions must not inherit the app's one-minute freshness window.
    staleTime: 0,
    gcTime: 0,
    retry: false,
  });
}
export function useAgentSkillHistory(agentId: string) {
  const owner = useAuthStore((s) => s.user?.id);
  return useQuery({
    queryKey: ["agent-skill-history", owner, agentId],
    queryFn: async () =>
      agentSkillHistorySchema.parse(
        await assistantJson(
          `${base}/agents/${encodeURIComponent(agentId)}/skills/history`,
        ),
      ),
    enabled: Boolean(owner && agentId),
    retry: false,
  });
}

/**
 * Starts an authored improve draft of an attached skill. The server raises
 * its owner review card; the draft then appears in the learning proposals.
 */
export function useImproveAgentSkill(agentId: string) {
  const client = useQueryClient();
  const owner = useAuthStore((s) => s.user?.id);
  return useMutation({
    mutationFn: async (skillId: string) =>
      skillImproveSchema.parse(
        await assistantJson(
          `${base}/agents/${encodeURIComponent(agentId)}/skills/${encodeURIComponent(skillId)}/improve`,
          { method: "POST", body: {} },
        ),
      ),
    onSuccess: (result) => {
      if (result.preload_drops && useAuthStore.getState().user?.id === owner) showPreloadDrops(result);
      return client.invalidateQueries({
        queryKey: ["agent-learning-proposals", owner, agentId],
      });
    },
  });
}

export function useToggleSystemSkill(agentId: string) {
  const client = useQueryClient();
  const owner = useAuthStore((s) => s.user?.id);
  return useMutation({
    mutationFn: ({
      skillId,
      enabled,
    }: {
      skillId: string;
      enabled: boolean | null;
    }) =>
      assistantJson(
        `${base}/agents/${encodeURIComponent(agentId)}/system-skills/${encodeURIComponent(skillId)}`,
        {
          method: "PUT",
          body: { enabled },
        },
      ),
    onSuccess: () =>
      Promise.all([
        client.invalidateQueries({
          queryKey: ["agent-skills", owner],
        }),
        client.invalidateQueries({
          queryKey: ["agent-skill-history", owner, agentId],
        }),
        client.invalidateQueries({
          queryKey: ["attached-skill-preview", owner],
        }),
      ]),
  });
}

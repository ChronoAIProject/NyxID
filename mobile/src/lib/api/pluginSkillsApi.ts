import { localizedError } from "../../i18n/localizedError";
import { z } from "zod";
import { requestJson } from "./http";
import {
  agentSkillsSchema,
  attachedSkillPreviewSchema,
  skillHistorySchema,
  skillPreviewSchema,
  skillSearchSchema,
  skillVersionsSchema,
  type AgentSkill,
} from "../../features/plugins/pluginSkillsTypes";
import { authoredSkillPreviewSchema } from "../../features/plugins/authoredSkillReviewState";
import {
  sameDraftBase,
  skillLearningAuthoritySchema,
  skillProposalSchema,
  skillProposalsSchema,
  type DraftBasePin,
  type SkillDraftBody,
} from "../../features/plugins/skillDraft";

const ROOT = "/assistant/nyxagent";
const agentPath = (id: string) => `${ROOT}/agents/${encodeURIComponent(id)}`;
const skillsPath = (id: string) => `${agentPath(id)}/skills`;
const learningPath = (id: string) => `${agentPath(id)}/learning`;
const proposalPath = (id: string, proposalId: string) =>
  `${learningPath(id)}/proposals/${encodeURIComponent(proposalId)}`;

async function requirePersonalDraftAccess(
  agentId: string,
  authorityGuard: () => void,
) {
  const status = skillLearningAuthoritySchema.parse(
    await requestJson(learningPath(agentId), { authorityGuard }),
  );
  if (!status.available || !status.can_maintain || status.org_owned)
    throw localizedError("This personal skill draft is unavailable.");
}

export const pluginSkillsApi = {
  async startDraft(
    agentId: string,
    pin: DraftBasePin,
    authorityGuard: () => void,
  ) {
    await requirePersonalDraftAccess(agentId, authorityGuard);
    const current = await pluginSkillsApi.current(agentId);
    if (
      !current.skills.some(
        (skill) => !skill.disabled && sameDraftBase(pin, skill),
      )
    )
      throw localizedError(
        "The attached skill version changed. Reload before editing.",
      );
    const result = await requestJson(
      `${skillsPath(agentId)}/${encodeURIComponent(pin.skill_id)}/draft`,
      {
        method: "POST",
        body: {
          expected_revision: current.revision,
          version: pin.version,
          sha256: pin.sha256,
        },
        authorityGuard,
        retryOnAuthFailure: false,
      },
    );
    return z.object({ proposal_id: z.uuid() }).parse(result);
  },
  async draft(agentId: string, proposalId: string, authorityGuard: () => void) {
    await requirePersonalDraftAccess(agentId, authorityGuard);
    // The list carries the editable body for learned and authored proposals.
    // An authored card's GET carries the rendered publication package instead.
    const { proposals } = skillProposalsSchema.parse(
      await requestJson(`${learningPath(agentId)}/proposals`, {
        authorityGuard,
      }),
    );
    const proposal = proposals.find(
      (item) =>
        typeof item === "object" &&
        item !== null &&
        "id" in item &&
        item.id === proposalId &&
        "agent_id" in item &&
        item.agent_id === agentId,
    );
    if (!proposal)
      throw localizedError("This personal skill draft is unavailable.");
    return skillProposalSchema.parse(proposal);
  },
  async validateDraft(
    agentId: string,
    proposalId: string,
    draft: SkillDraftBody,
    authorityGuard: () => void,
  ) {
    await requirePersonalDraftAccess(agentId, authorityGuard);
    const result = z.object({ valid: z.literal(true) }).parse(
      await requestJson(`${proposalPath(agentId, proposalId)}/validate`, {
        method: "POST",
        body: { draft },
        authorityGuard,
        retryOnAuthFailure: false,
      }),
    );
    return result;
  },
  async saveDraft(
    agentId: string,
    proposalId: string,
    revision: number,
    draft: SkillDraftBody,
    authorityGuard: () => void,
  ) {
    const result = await requestJson(`${proposalPath(agentId, proposalId)}/draft`, {
      method: "PUT",
      body: { revision, draft },
      authorityGuard,
      retryOnAuthFailure: false,
    });
    z.object({ status: z.literal("updated") }).parse(result);
  },
  async authoredReview(
    agentId: string,
    proposalId: string,
    acknowledgementId: string,
    signal?: AbortSignal,
  ) {
    const result = authoredSkillPreviewSchema.parse(
      await requestJson(
        `${proposalPath(agentId, proposalId)}?acknowledgement_id=${encodeURIComponent(acknowledgementId)}`,
        { signal },
      ),
    );
    if (result.id !== proposalId || result.agent_id !== agentId)
      throw localizedError(
        "The server returned a different skill draft. Reload the confirmation.",
      );
    return result;
  },
  async authoredAction(
    agentId: string,
    proposalId: string,
    action: "approve" | "reject" | "reprepare",
    body: Record<string, unknown>,
  ) {
    const result = await requestJson<unknown>(
      `${proposalPath(agentId, proposalId)}/${action}`,
      { method: "POST", body },
    );
    return z
      .object({ card_pending: z.boolean().optional() })
      .nullish()
      .parse(result);
  },
  async current(agentId: string, signal?: AbortSignal) {
    const result = agentSkillsSchema.parse(
      await requestJson(skillsPath(agentId), { signal }),
    );
    if (result.agent_id && result.agent_id !== agentId)
      throw localizedError(
        "The server returned another agent's skills. Reload to continue.",
      );
    return result;
  },
  async write(
    agentId: string,
    body: { expected_revision: number; skills: AgentSkill[] },
    authorityGuard: () => void,
  ) {
    await requestJson(skillsPath(agentId), {
      method: "PUT",
      body,
      authorityGuard,
      retryOnAuthFailure: false,
    });
  },
  async preload(
    agentId: string,
    skillId: string,
    body: { expected_revision: number; paths: string[] },
    authorityGuard: () => void,
  ) {
    await requestJson(
      `${skillsPath(agentId)}/${encodeURIComponent(skillId)}/preload`,
      {
        method: "PUT",
        body,
        authorityGuard,
        retryOnAuthFailure: false,
      },
    );
  },
  async search(query: string, page: number, signal?: AbortSignal) {
    return skillSearchSchema.parse(
      await requestJson(
        `${ROOT}/skills/catalog?q=${encodeURIComponent(query)}&page=${page}`,
        { signal },
      ),
    );
  },
  async versions(skillId: string, page: number, signal?: AbortSignal) {
    return skillVersionsSchema.parse(
      await requestJson(
        `${ROOT}/skills/catalog?skill=${encodeURIComponent(skillId)}&page=${page}`,
        { signal },
      ),
    );
  },
  async preview(skillId: string, version: string, signal?: AbortSignal) {
    return skillPreviewSchema.parse(
      await requestJson(
        `${ROOT}/skills/catalog?skill=${encodeURIComponent(skillId)}&version=${encodeURIComponent(version)}`,
        { signal },
      ),
    );
  },
  async test(agentId: string, skillId: string, signal?: AbortSignal) {
    return attachedSkillPreviewSchema.parse(
      await requestJson(
        `${skillsPath(agentId)}/${encodeURIComponent(skillId)}/preview`,
        { signal },
      ),
    );
  },
  async history(agentId: string, signal?: AbortSignal) {
    return skillHistorySchema.parse(
      await requestJson(`${skillsPath(agentId)}/history`, { signal }),
    );
  },
};

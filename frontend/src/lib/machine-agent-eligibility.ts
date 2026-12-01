import type { AssistantAgent } from "@/schemas/assistant-nyxagent";

/** Match the existing maintenance and machine-owner boundaries in every picker. */
export function isEligibleMachineSpecialist(agent: AssistantAgent, orgId?: string | null, actorId?: string) {
  if (agent.kind === "nyxbot" || agent.status === "destroyed" || agent.share_role || agent.can_maintain === false) return false;
  return agent.owner_kind === "org"
    ? Boolean(orgId) && agent.owner_id === orgId
    : !actorId || !agent.owner_id || agent.owner_id === actorId;
}

import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Agent } from "@/schemas/assistant_workspaces";
import type { Candidate } from "@/schemas/workspace-contracts";

// Isolate interpolated labels and remove embedded direction controls from display text only.
export function isolate(value: string) {
  return "\u2068" + value.replace(/\p{Bidi_Control}/gu, "") + "\u2069";
}

export function candidateName(person: Candidate) {
  return person.owner ? t("{{agent}}, owned by {{owner}}", { agent: isolate(person.name), owner: isolate(person.owner) }) : person.name;
}

// Use text only. A member's chosen name never determines whose agent this is.
function displayName(raw?: string) {
  return Array.from(raw ?? "").filter(c => !/[\p{Cc}\p{Bidi_Control}\u2028\u2029]/u.test(c))
    .slice(0, 80).join("").trim();
}

export function organizationAgentLabel(name: string, organization?: string) {
  return t("{{agent}} of {{owner}}", { agent: name, owner: displayName(organization) || t("the workspace") });
}

export function offMessage(agent: Agent) {
  switch (agent.switched_off?.reason) {
    case "owner": return agent.owner.type === "workspace" ? t("An admin can turn this agent back on.") : t("Its owner switched this agent off.");
    case "admin": return t("An admin switched this agent off.");
    case "new_owner": return t("The new workspace owner must turn this agent on and pay for its runs.");
    default: return t("This agent is switched off.");
  }
}

export function appointment(agent?: Agent) {
  const hint = agent?.leadership;
  if (hint?.status === "saving") return { blocked: true, saving: true, text: t("Saving…") };
  if (!agent || !agent.enabled || agent.state !== "active" || hint?.status === "unavailable")
    return { blocked: true, text: t("This agent can’t take this role right now. Check its sharing settings.") };
  if (hint?.status === "owner")
    return { blocked: false, text: t("This agent can’t create work for others yet. Its owner can allow that under Agents.") };
  if (hint?.status === "administrator")
    return { blocked: false, text: t("This agent can’t create work for others yet. An organization administrator can allow that under Agents.") };
  if (hint?.status === "grant")
    return { blocked: false, grant: hint.review, restricted: hint.restricted_chat,
      text: t("This agent will be able to create work for others in this workspace.") };
  return { blocked: false };
}

export function workspaceLabels(
  agents: Pick<Agent, "id" | "owner" | "name">[],
  members: { id: string; display_name: string }[],
  me?: string | null,
  organization?: string,
) {
  const people = new Map(members.map(m => [m.id, displayName(m.display_name)]));
  const counts = new Map<string, number>();
  for (const agent of agents) counts.set(agent.name, (counts.get(agent.name) ?? 0) + 1);
  const names = new Map<string, string>();
  const lines = new Map<string, string>();
  for (const agent of agents) {
    const { id, owner, name } = agent;
    const mine = owner.type === "member" && !!me && owner.id === me;
    const person = owner.type === "workspace" ? displayName(organization) || t("the workspace")
      : mine ? t("You") : people.get(owner.id ?? "");
    const duplicate = (counts.get(name) ?? 0) > 1;
    if (person && (!mine || duplicate)) lines.set(id, person);
    names.set(id, owner.type === "workspace" ? organizationAgentLabel(name, organization) : !person || (mine && !duplicate) ? name
      : mine ? t("{{agent}} (you)", { agent: name }) : t("{{agent}} of {{owner}}", { agent: name, owner: person }));
  }
  return { names, lines, people };
}

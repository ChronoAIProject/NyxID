import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Proposal, PlanAgent, ResolvedAgent } from "@/schemas/workspace-setup";

export function kindName(kind: PlanAgent["kind"]) {
  switch (kind) {
    case "specialist": return t("Specialist");
    case "nyxbot": return t("NyxBot");
    case "new_specialist": return t("New specialist");
    case "connected": return t("Connected agent");
    case "cma": return t("New CMA agent");
  }
}

export function reasonText(reason: ResolvedAgent["reason"]) {
  switch (reason) {
    case "An agent key has no verified workspace worker.": return t("This connection has no verified workspace worker.");
    case "CMA cannot take workspace assignments yet.": return t("CMA cannot take workspace assignments yet.");
    case "Workspace agents are unavailable for this account.": return t("Workspace agents are unavailable for this account.");
    case "This agent already has a workspace connection.": return t("This agent already has a workspace connection.");
    case "The specialist limit would be exceeded.": return t("The specialist limit would be exceeded.");
    case "Choose a machine access mode first.": return t("Choose a machine access mode first.");
    case "The current model is unavailable.": return t("The current model is unavailable.");
    default: return reason || t("Choose another agent to continue.");
  }
}

export function payerName(card: Proposal, owner: string, id: string) {
  if (id === owner) return t("You · Personal credits");
  return id === card.plan.organization_id ? card.audience.name : t("Unknown");
}

export function draft(version: number) {
  return t("Draft {{version}}", { version });
}

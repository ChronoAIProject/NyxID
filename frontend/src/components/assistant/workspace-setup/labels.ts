import { PlanIssue, type Change } from "@/hooks/use-workspace-setup";
import { dailyStarts, startsRange } from "@/hooks/use-workspace-starts";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Proposal, PlanAgent, ResolvedAgent, RoleSkill } from "@/schemas/workspace-setup";

export function canAddSkill(existing: ResolvedAgent["existing"]["skills"], skill: Pick<RoleSkill, "name" | "id">) {
  return !existing.some(s => s.id === skill.id || s.name === skill.name);
}

export function skillLabel(skill: Pick<RoleSkill, "name" | "version" | "publisher">) {
  const publisher = skill.publisher;
  const kind = publisher && {
    platform: t("Platform"), service_account: t("Platform"), organization: t("Organization"),
    person: t("Person"), unknown: t("Unknown publisher"),
  }[publisher.kind];
  return [skill.name, skill.version, publisher?.label ?? kind].filter(Boolean).join(" · ");
}

export function kindName(kind: PlanAgent["kind"]) {
  switch (kind) {
    case "specialist": return t("Specialist");
    case "workspace_agent": return t("Workspace agent");
    case "nyxbot": return t("NyxBot");
    case "new_specialist": return t("New specialist");
    case "connected": return t("Connected agent");
    case "cma": return t("CMA agent");
  }
}

export function reasonText(reason: ResolvedAgent["reason"]) {
  switch (reason) {
    case "An organization administrator must approve this change.": return t("An organization administrator must approve this change.");
    case "Choose a live personal agent key or ask NyxBot to request one.": return t("Choose a live personal agent key or ask NyxBot to request one.");
    case "An agent key has no verified workspace worker.": return t("This connection has no verified workspace worker.");
    case "CMA cannot take workspace assignments yet.": return t("CMA cannot take workspace assignments yet.");
    case "Workspace agents are unavailable for this account.": return t("Workspace agents are unavailable for this account.");
    case "Sharing this agent with another workspace is temporarily unavailable. Try again later.":
      return t("Sharing this agent with another workspace is temporarily unavailable. Try again later.");
    case "This agent already has a workspace connection.": return t("This agent already has a workspace connection.");
    case "The specialist limit would be exceeded.": return t("The specialist limit would be exceeded.");
    case "Choose a machine access mode first.": return t("Choose a machine access mode first.");
    case "The current model is unavailable.": return t("The current model is unavailable.");
    default: return t("Choose another agent to continue.");
  }
}

export function payerName(card: Proposal, owner: string, agent: Pick<ResolvedAgent, "kind" | "payer" | "owner">) {
  // A connected agent runs in the person's own program, outside NyxID's credits.
  if (agent.kind === "connected") return t("Own AI plan");
  if (agent.kind === "workspace_agent") {
    if (agent.owner?.type === "workspace") return t("Workspace owner");
    return agent.payer === owner ? t("You") : t("Its owner");
  }
  const id = agent.payer;
  if (id === owner) return t("You · Personal credits");
  return id === card.plan.organization_id ? card.audience.name : t("Unknown");
}

export function draft(version: number) {
  return t("Draft {{version}}", { version });
}

export function reviewRetry(error: Error | null, change?: Change) {
  if (error?.message !== "400" || !change) return;
  if ("stop" in change) return t("We couldn’t decline this plan. Try again in a moment.");
  if ("refresh_only" in change && (!(error instanceof PlanIssue) ||
      error.reason === "unknown_field" || (error.path === "goal" && error.reason === "invalid_value"))) {
    return t("We couldn’t refresh this plan. Try again in a moment.");
  }
}

export function failure(error: Error) {
  if (error instanceof PlanIssue) {
    switch (error.reason) {
      case "draft_limit": return t("This chat already has eight open drafts. Edit one of them.");
      case "version_limit": return t("This draft has 32 versions. Ask NyxBot for a new proposal.");
      case "template_limit": return t("You already have 100 templates. Delete one first.");
      case "computer_unavailable": return t("Computer setup is unavailable. Try again later.");
      case "computer_access": return t("Choose who can assign work on this computer. Department access is unavailable during setup.");
      case "invalid_selection": return t("Choose each available item only once.");
      case "missing_field": return t("Fill in this field.");
      case "unknown_field": case "unexpected_field": return t("Remove the unsupported field.");
      case "person_only": return t("Only you can choose this mode.");
      case "too_large": return t("Shorten the plan or remove some agents.");
      case "unknown_service": return t("This service is not connected. Connect it or remove it from the plan.");
      case "unknown_machine": return t("Choose a machine you can still use.");
      case "unknown_skill": return t("Choose an available skill.");
      case "unknown_model": return t("Choose an available model.");
      case "unknown_agent": case "agent_kind": return t("Choose an agent you can still use.");
      case "name_taken": return t("Another agent already uses this name.");
      case "unknown_organization": return t("Choose an organization where you can create a workspace.");
      case "invalid_prefix": return t("Use 2–10 uppercase letters or digits, starting with a letter.");
      case "cycle": return t("Leads cannot report to each other in a loop.");
      case "is_coordinator": return t("The coordinator works outside departments.");
      case "duplicate_ref": return t("Choose this agent only once here.");
      case "unknown_ref": case "invalid_ref": return t("Choose an agent from this plan.");
      case "unsupported_settings": return t("This agent cannot accept these settings.");
      case "unknown_operation": case "invalid_operation": return t("Choose an available operation.");
      case "unmatched_operation": case "unsupported_operation": return t("This operation can't be limited. Uncheck it or choose another operation.");
      case "operation_limit": return t("Choose up to 256 operations per service.");
      case "scopes_disabled": return t("Operation selection is unavailable for this account.");
      case "already_coordinator": return t("This agent already coordinates this workspace.");
      case "already_granted": return t("The agent already has this access. Remove the addition.");
      case "invalid_goal": return t("Enter a goal of up to 2,000 characters.");
      case "invalid_job": return t("Enter a one-line job of up to 2,000 characters.");
      case "invalid_name": return t("Enter a valid, unique name.");
      case "invalid_count": return error.path === "daily_starts" ? startsRange(dailyStarts) : t("Select fewer items.");
      default: return t("Check this field and try again.");
    }
  }
  switch (error.message) {
    case "412": return t("The draft or its permissions changed. Reload and review the latest version, or ask NyxBot to revise it.");
    case "410": return t("This draft expired. Ask NyxBot for a new proposal.");
    case "403": return t("You no longer have access to this proposal.");
    case "404": return t("This proposal is no longer available.");
    case "409": return t("Approval is blocked. Check the agents and their access.");
    case "400": return t("Check the names, agents and permissions in this draft.");
    default: return t("Workspace proposals are temporarily unavailable.");
  }
}

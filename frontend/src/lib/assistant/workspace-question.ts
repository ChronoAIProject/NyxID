import { translateUi } from "@/i18n/use-ui-translation";

// Only link within the app. A question belongs to a specific work item.
export const workspaceQuestionPath = /^\/assistant\/workspaces(?:\?workspace=wsp_[0-7][0-9a-hjkmnp-tv-z]{25}(?:&item=wrk_[0-7][0-9a-hjkmnp-tv-z]{25}&ask=ask_[0-7][0-9a-hjkmnp-tv-z]{25})?)?$/;

export function passReason(code?: string | null, t = translateUi) {
  if (code == null) return undefined;
  switch (code) {
    case "no_credit": return t("Not enough credits");
    case "agent_stopped": return t("The agent is unavailable.");
    case "no_model": return t("No model is available.");
    case "limit_reached": return t("Limit reached");
    case "took_too_long": return t("The agent ran out of time.");
    case "cannot_judge": return t("The agent could not decide from the available information.");
    case "needs_person": return t("A person needs to decide.");
    case "no_answer_in_time": return t("No answer arrived in time.");
    case "gone": return t("The agent or person is no longer available.");
    case "no_access": return t("The agent did not have access.");
    case "disconnected": return t("The agent was offline or had no working workspace connection.");
    case "not_independent": return t("Someone who did not work on the result must review it.");
    case "not_coordinator": return t("The agent is no longer the coordinator.");
    case "other": return t("The agent could not answer.");
    default: return t("The question moved.");
  }
}

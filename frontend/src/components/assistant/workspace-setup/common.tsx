import { AlertCircle } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { reasonText } from "./labels";
import type { ResolvedAgent } from "@/schemas/workspace-setup";
import { AssistantButton as Button } from "../ui/button";

function failure(error: Error) {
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

export function Problem({ error, retry }: { error: Error; retry?: () => void }) {
  return <div role="alert" className="flex flex-wrap items-center gap-2 p-3 type-secondary text-ask">
    <AlertCircle className="size-4" /><span className="min-w-40 flex-1">{failure(error)}</span>
    {retry && !["410", "403", "404"].includes(error.message) &&
      <Button variant="quiet" onClick={retry}>{t("Reload")}</Button>}
  </div>;
}

export function Blocked({ agent }: { agent: ResolvedAgent }) {
  return <div className="flex min-w-0 flex-1 items-center gap-2 type-secondary text-ask">
    <AlertCircle className="size-4 shrink-0" />
    <div><p className="type-secondary-strong">{agent.name} · {t("Cannot take work yet")}</p>{reasonText(agent.reason)}</div>
  </div>;
}

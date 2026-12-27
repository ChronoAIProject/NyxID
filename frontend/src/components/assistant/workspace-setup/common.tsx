import { AlertCircle } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { failure, reasonText } from "./labels";
import type { ResolvedAgent } from "@/schemas/workspace-setup";
import { AssistantButton as Button } from "../ui/button";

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

import { PauseCircle } from "lucide-react";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { workspace } from "@/schemas/assistant_workspaces";

export function WorkspaceStop({ stopped }: Pick<ReturnType<typeof workspace.parse>, "stopped">) {
  if (!stopped) return null;
  return <div role="status" className="flex items-start gap-2 rounded-xl bg-quiet px-4 py-3 type-secondary text-text-secondary [overflow-wrap:anywhere]">
    <PauseCircle className="mt-0.5 size-4 shrink-0" aria-hidden />
    <p className="min-w-0">
      <span className="type-secondary-emphasis text-foreground">{t("This workspace is stopped by a platform administrator.")}</span>{" "}
      {t("Nothing is lost.")}
      {stopped.reason.trim() && <>{" "}<bdi>{stopped.reason}</bdi></>}
    </p>
  </div>;
}

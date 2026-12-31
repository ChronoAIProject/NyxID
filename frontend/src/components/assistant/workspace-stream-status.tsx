import type { LiveState } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";

export function WorkspaceStreamStatus({ live }: { live: Exclude<LiveState, "refused"> }) {
  return <span role="status" className="flex items-center gap-2 type-secondary text-text-tertiary">
    <span className={`size-1.5 shrink-0 rounded-full ${live === "live" ? "bg-success" : "bg-warning"}`} />
    {live === "limited" ? t("Live update limit reached. Retrying automatically.") :
      live === "live" ? t("Live") : live === "connecting" ? t("Connecting…") : t("Reconnecting")}
  </span>;
}

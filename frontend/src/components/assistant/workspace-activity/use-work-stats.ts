import { useWorkspaceSnapshot, type Board } from "@/hooks/use-assistant-workspaces";
import { translateUi as t } from "@/i18n/use-ui-translation";
import { workStats, type StatsGroup, type WorkStats } from "@/schemas/workspace-activity";

type Filters = { by: StatsGroup; from?: string; to?: string; all?: string; limit?: string };

export function useWorkStats(board: Board, filters: Filters, enabled: boolean) {
  const query = useWorkspaceSnapshot({ ...board, view: "work_stats", filters }, workStats(filters.by), enabled);
  if (!query.isSuccess) return { ...query, rows: undefined, message: undefined };
  const rows: WorkStats[] = [];
  for (const page of query.data.pages) {
    if (page.status !== "ok") {
      const message = page.status === "range_too_large"
        ? t("Too many tasks. Choose a shorter period.") : t("This report isn’t available yet.");
      return { ...query, rows: undefined, message };
    }
    rows.push(...page.items);
  }
  return { ...query, rows, message: undefined };
}

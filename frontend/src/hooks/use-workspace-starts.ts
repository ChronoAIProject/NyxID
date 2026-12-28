import { translateUi } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { useWorkspaceRead, type Session } from "@/hooks/use-assistant-workspaces";
import type { workspace } from "@/schemas/assistant_workspaces";
import { period } from "@/schemas/workspace-activity";

type Workspace = ReturnType<typeof workspace.parse>;
const day = 86_400;
// Guild's default runs_per_day before a workspace exists.
export const dailyStarts = 5_000;

export function startsRange(maximum: number) {
  return translateUi("Enter a whole number from 1 to {{maximum}}.", { maximum: maximum.toLocaleString(getFormattingLocale()) });
}

export function useStartsMaximum(session: Session, place: Workspace | undefined, open: boolean) {
  const usage = useWorkspaceRead({ ...session, workspace: place?.id, view: "period_use" }, period,
    { enabled: open && place?.limits?.max_runs_per_period != null });
  const daily = usage.data?.limits.find(m => m.metric === "runs" && m.daily)?.limit;
  const seconds = place?.limits?.period_seconds ?? day;
  // Guild scales the deployment cap only for windows longer than a day.
  return Math.min(100_000, Math.floor(Number(daily ?? dailyStarts) * Math.max(seconds, day) / day));
}

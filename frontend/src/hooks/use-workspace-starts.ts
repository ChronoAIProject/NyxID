import { translateUi } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { useWorkspaceRead, type Session } from "@/hooks/use-assistant-workspaces";
import type { workspace } from "@/schemas/assistant_workspaces";
import { spendMaximum } from "@/lib/assistant/workspace-spend";
import { period } from "@/schemas/workspace-activity";

type Workspace = ReturnType<typeof workspace.parse>;
const day = 86_400;
// The most that a person can enter.
export const dailyStarts = 100_000;
// The highest number that Guild takes. No workspace can use it up, so it means no limit.
export const unlimitedStarts = 4_294_967_295;

export function startsRange(maximum: number) {
  return translateUi("Enter a whole number from 1 to {{maximum}}.", { maximum: maximum.toLocaleString(getFormattingLocale()) });
}

export function useStartsMaximum(session: Session, place: Workspace | undefined, open: boolean) {
  const usage = useWorkspaceRead({ ...session, workspace: place?.id, view: "period_use" }, period,
    { enabled: open && place?.limits?.max_runs_per_period != null });
  const spend = usage.data?.limits.find(m => m.metric === "spend" && m.daily && !m.department)?.limit;
  const daily = usage.data?.limits.find(m => m.metric === "runs" && m.daily)?.limit;
  const seconds = place?.limits?.period_seconds ?? day;
  // Guild scales the deployment cap only for windows longer than a day.
  const cap = Math.floor(Number(daily ?? unlimitedStarts) * Math.max(seconds, day) / day);
  return { spending: spend == null ? undefined : spendMaximum(spend, seconds), maximum: Math.min(dailyStarts, cap), unlimited: cap >= unlimitedStarts };
}

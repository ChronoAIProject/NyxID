import type { Actor, Item } from "@/schemas/assistant_workspaces";
import { ApiError } from "@/lib/api-error";
import { getFormattingLocale } from "@/lib/formatting-locale";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Usage, WorkStats } from "@/schemas/workspace-activity";

export function number(value: string) {
  return BigInt(value).toLocaleString(getFormattingLocale());
}

// Split at the decimal point before formatting so even one millionth is visible.
export function spend(raw: string, unit?: string | null) {
  const padded = raw.padStart(7, "0");
  const fraction = padded.slice(-6).replace(/0+$/, "");
  const digits = number(padded.slice(0, -6)) + (fraction ? "." + fraction : "");
  if (unit === "credit") return t("{{value}} credits", { value: digits });
  return digits + " " + (unit || t("units"));
}

export function creditHelp() {
  return t("Agents that run on their own AI plan use no credits. A charge that NyxID still has to count appears here a little later.");
}

export function creditNote(runs?: string, source?: Usage["credit_source"], tokens?: string) {
  if (!runs || runs === "0") return;
  const total = number(runs);
  if (source === "pending") {
    return runs === "1" ? t("1 run not charged yet") : t("{{total}} runs not charged yet", { total });
  }
  if (source !== "own_plan") {
    return runs === "1" ? t("1 run used no NyxID credits") : t("{{total}} runs used no NyxID credits", { total });
  }
  if (!tokens || tokens === "0") {
    return runs === "1" ? t("Own AI plan · 1 run") : t("Own AI plan · {{total}} runs", { total });
  }
  const count = BigInt(tokens).toLocaleString(getFormattingLocale(), { notation: "compact", maximumFractionDigits: 1 });
  return runs === "1" ? t("Own AI plan · 1 run · {{tokens}} tokens", { tokens: count })
    : t("Own AI plan · {{total}} runs · {{tokens}} tokens", { total, tokens: count });
}

export function reported(row: Usage, unit?: string | null) {
  if (row.spend_micros == null) return t("Not visible to you");
  if (row.runs_of_unknown_cost !== "0" && row.spend_micros === "0") return t("Unknown");
  return spend(row.spend_micros, unit);
}

export function localTime(value: string) {
  return new Date(value).toLocaleString(getFormattingLocale(), { dateStyle: "medium", timeStyle: "short" });
}

export function duration(totalSeconds: number) {
  const days = Math.floor(totalSeconds / 86400);
  const hours = Math.floor(totalSeconds / 3600) % 24;
  const minutes = Math.floor(totalSeconds / 60) % 60;
  const seconds = totalSeconds % 60;
  return [
    days && t("{{days}} d", { days }),
    hours && t("{{hours}} h", { hours }),
    minutes && t("{{minutes}} min", { minutes }),
    (seconds || totalSeconds === 0) && t("{{seconds}} s", { seconds }),
  ].filter(Boolean).join(" ");
}

export function taskTimes(row: WorkStats) {
  return {
    timed: row.timed > 0 && row.timed < row.completed ? t("{{total}} timed", { total: row.timed }) : undefined,
    label: row.timed === 1 ? t("Time taken") : t("Average time"),
    time: row.mean_ms == null ? undefined : duration(Math.floor(row.mean_ms / 1000)),
    median: row.timed > 1 && row.median_ms != null ? duration(Math.floor(row.median_ms / 1000)) : undefined,
  };
}

export function statsProblem(error: unknown, problem: (error: unknown) => string) {
  if (error instanceof ApiError) {
    if (error.status === 422) return t("Too many tasks. Choose a shorter period.");
    if ([400, 404, 503].includes(error.status)) return t("This report isn’t available yet.");
  }
  return problem(error);
}

export function dateRange(preset: string, now: Date) {
  const last = new Date(now);
  if (preset === "previous") last.setUTCDate(0);
  const first = new Date(last);
  first.setUTCDate(preset === "previous" || preset === "month" ? 1 : last.getUTCDate() - Number(preset) + 1);
  return { from: first.toISOString().slice(0, 10), to: last.toISOString().slice(0, 10) };
}

export function windowLength(seconds: number) {
  if (seconds % 86400 === 0) return t("Rolling {{days}}d", { days: seconds / 86400 });
  if (seconds % 3600 === 0) return t("Rolling {{hours}}h", { hours: seconds / 3600 });
  if (seconds % 60 === 0) return t("Rolling {{minutes}}m", { minutes: seconds / 60 });
  return t("Rolling {{seconds}}s", { seconds });
}

export function limitSummary(held: NonNullable<Item["used_up_limit"]>, who: (actor: Actor) => string) {
  const { reason, agent_id, department_id, work_item_id } = held;
  const daily = reason === "runs_per_day" || reason === "spend_per_day";
  const starts = reason === "runs_per_period" || reason === "runs_per_day";
  const money = reason === "spend_per_day" || reason === "spend_per_period" || reason === "spend_per_root";
  const known = starts || money;
  const title = starts ? t("Start limit") : reason === "spend_per_root" ? t("Spend limit for the whole goal")
    : money ? t("Spend limit") : t("Limit reached");
  const owner = !known ? null : daily ? t("Daily cap")
    : agent_id ? who({ type: "agent", id: agent_id })
    : department_id ? who({ type: "department", id: department_id })
    : work_item_id ? null : t("Workspace");
  const when = held.resets_at ? t("Room again {{time}}", { time: localTime(held.resets_at) })
    : known && t("Waiting won’t free up room.");
  return { title, owner, starts, money, known, when };
}

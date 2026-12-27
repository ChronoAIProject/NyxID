import { getFormattingLocale } from "@/lib/formatting-locale";
import { translateUi as t } from "@/i18n/use-ui-translation";
import type { Usage } from "@/schemas/workspace-activity";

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

export function reported(row: Usage, unit?: string | null) {
  if (row.spend_micros == null) return t("Not visible to you");
  if (row.runs_of_unknown_cost !== "0" && row.spend_micros === "0") return t("Unknown");
  return spend(row.spend_micros, unit);
}

export function localTime(value: string) {
  return new Date(value).toLocaleString(getFormattingLocale(), { dateStyle: "medium", timeStyle: "short" });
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

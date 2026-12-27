import { translateUi as t } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";

export type Frequency = "minutes" | "hourly" | "daily" | "weekdays" | "weekly" | "advanced";
export type Timing = { frequency: Frequency; minutes: string; time: string; weekday: string; cron: string };

// A minute step starts over every hour. Only offer exact intervals.
export const intervals = ["5", "6", "10", "12", "15", "20", "30"];
const pad = (value: string) => value.padStart(2, "0");
export function timing(cron?: string): Timing {
  const base: Timing = { frequency: "daily", minutes: "15", time: "09:00", weekday: "1", cron: cron ?? "" };
  if (!cron) return base;
  const [minute, hour, date, month, day, extra] = cron.trim().split(/\s+/);
  const advanced: Timing = { ...base, frequency: "advanced" };
  if (date !== "*" || month !== "*" || extra !== undefined || !minute || !hour || !day) return advanced;
  if (minute.startsWith("*/") && hour === "*" && day === "*" && intervals.includes(minute.slice(2))) {
    return { ...base, frequency: "minutes", minutes: minute.slice(2) };
  }
  if (!/^\d{1,2}$/.test(minute) || Number(minute) > 59) return advanced;
  if (hour === "*" && day === "*") return { ...base, frequency: "hourly", time: "00:" + pad(minute) };
  if (!/^\d{1,2}$/.test(hour) || Number(hour) > 23) return advanced;
  const time = pad(hour) + ":" + pad(minute);
  if (/^[0-7]$/.test(day)) return { ...base, frequency: "weekly", time, weekday: day === "7" ? "0" : day };
  if (day === "*" || day === "1-5") return { ...base, frequency: day === "*" ? "daily" : "weekdays", time };
  return advanced;
}

export function expression(input: Timing) {
  if (input.frequency === "advanced") return input.cron.trim();
  if (input.frequency === "minutes") return "*/" + input.minutes + " * * * *";
  const [hour, minute] = input.time.split(":").map(Number);
  const day = input.frequency === "weekly" ? input.weekday : input.frequency === "weekdays" ? "1-5" : "*";
  return [minute, input.frequency === "hourly" ? "*" : hour, "*", "*", day].join(" ");
}

export function dayName(day: string) {
  return new Intl.DateTimeFormat(getFormattingLocale(), { weekday: "long", timeZone: "UTC" })
    .format(Date.UTC(2023, 0, 1 + Number(day)));
}

export function frequencyLabel(value: Frequency) {
  switch (value) {
    case "minutes": return t("Every few minutes");
    case "hourly": return t("Hourly");
    case "daily": return t("Daily");
    case "weekdays": return t("Weekdays");
    case "weekly": return t("Weekly");
    case "advanced": return t("Advanced");
  }
}

export function describeSchedule(cron: string) {
  const { frequency, time, minutes, weekday } = timing(cron);
  switch (frequency) {
    case "minutes": return t("Every {{minutes}} minutes", { minutes });
    case "hourly": return t("Every hour at :{{minute}}", { minute: time.slice(-2) });
    case "daily": return t("Every day at {{time}}", { time });
    case "weekdays": return t("Weekdays at {{time}}", { time });
    case "weekly": return t("Every {{day}} at {{time}}", { day: dayName(weekday), time });
    case "advanced": return t("Custom schedule ({{cron}})", { cron });
  }
}

// Convert the service instant, never recalculate clock changes on the client.
export function localStart(instant: string, timeZone?: string) {
  return new Intl.DateTimeFormat(getFormattingLocale(), {
    timeZone, year: "numeric", month: "short", day: "numeric", hour: "numeric", minute: "2-digit", timeZoneName: "short",
  }).format(new Date(instant));
}

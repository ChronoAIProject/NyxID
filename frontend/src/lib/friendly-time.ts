import { translateUi } from "@/i18n/use-ui-translation";
import { getFormattingLocale } from "@/lib/formatting-locale";

const DAY_MS = 86_400_000;

/** The calendar day of an instant in a time zone, as a UTC midnight timestamp. */
function calendarDay(date: Date, timeZone?: string): number {
  const parts = new Intl.DateTimeFormat("en-CA", {
    timeZone,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  }).formatToParts(date);
  const part = (type: string) => Number(parts.find((p) => p.type === type)?.value);
  return Date.UTC(part("year"), part("month") - 1, part("day"));
}

/**
 * A time in plain words, as the assistant pages show it: "Today, 8:00 AM",
 * "Yesterday, 6:12 PM", "Wed, 8:00 AM" within a week, then "25 Nov, 8:00 AM"
 * and, in another year, "25 Nov 2025, 8:00 AM". Returns null for a value that
 * is not a date, so callers can show their own "Not reported".
 */
export function friendlyTime(
  value: string | number | Date,
  timeZone?: string,
  now: Date = new Date(),
): string | null {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return null;
  const locale = getFormattingLocale();
  let zone = timeZone;
  try {
    new Intl.DateTimeFormat(locale, { timeZone: zone });
  } catch {
    // An unknown zone name falls back to the browser's own zone.
    zone = undefined;
  }
  const days = Math.round((calendarDay(date, zone) - calendarDay(now, zone)) / DAY_MS);
  const time = new Intl.DateTimeFormat(locale, { timeZone: zone, timeStyle: "short" }).format(date);
  const day =
    days === 0
      ? translateUi("Today")
      : days === -1
        ? translateUi("Yesterday")
        : days === 1
          ? translateUi("Tomorrow")
          : Math.abs(days) < 7
            ? new Intl.DateTimeFormat(locale, { timeZone: zone, weekday: "short" }).format(date)
            : new Intl.DateTimeFormat(locale, {
                timeZone: zone,
                day: "numeric",
                month: "short",
                ...(calendarYear(date, zone) === calendarYear(now, zone) ? {} : { year: "numeric" }),
              }).format(date);
  return translateUi("{{day}}, {{time}}", { day, time });
}

function calendarYear(date: Date, timeZone?: string): number {
  return new Date(calendarDay(date, timeZone)).getUTCFullYear();
}

/** The full date and time, for a tooltip beside a friendly time. */
export function fullTime(value: string | number | Date, timeZone?: string): string {
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  try {
    return new Intl.DateTimeFormat(getFormattingLocale(), {
      timeZone,
      dateStyle: "full",
      timeStyle: "short",
    }).format(date);
  } catch {
    return date.toLocaleString(getFormattingLocale());
  }
}

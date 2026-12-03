import { getFormattingLocale } from "@/lib/formatting-locale";

/** Formats server-rounded integer cents without projecting money into Number. */
export function formatSgdCents(cents: string, locale = getFormattingLocale()): string {
  const exact = BigInt(cents);
  const whole = exact / 100n;
  const magnitude = exact < 0n ? -exact : exact;
  const fraction = new Intl.NumberFormat(locale, {
    useGrouping: false,
    minimumIntegerDigits: 2,
    maximumFractionDigits: 0,
  }).format(magnitude % 100n);
  const currency = new Intl.NumberFormat(locale, {
    style: "currency",
    currency: "SGD",
    currencyDisplay: "code",
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
  // BigInt has no negative zero; Intl's exact -0 supplies its localized sign.
  return currency.formatToParts(exact < 0n && whole === 0n ? -0 : whole)
    .map(part => part.type === "fraction" ? fraction : part.value)
    .join("");
}

/** Move the decimal point before grouping. No part of the rate passes through a float. */
export function perMillionTokens(raw: string, locale: string): string | null {
  if (!/^\d+(?:\.\d{1,12})?$/.test(raw)) return null;
  const [whole, fraction = ""] = raw.split(".");
  const integer = BigInt(whole + fraction.slice(0, 6).padEnd(6, "0"));
  const remainder = fraction.slice(6).replace(/0+$/, "");
  const grouped = new Intl.NumberFormat(locale).format(integer);
  if (!remainder) return grouped;
  return grouped + "." + (integer < 100n ? remainder.padEnd(2, "0") : remainder);
}
